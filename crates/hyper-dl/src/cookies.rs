//! Cookie import into the shared client's jar.
//!
//! * Netscape `cookies.txt` (any browser, via an export extension) is always supported.
//! * `--cookies-from-browser firefox[:profile]` reads Firefox's plaintext `cookies.sqlite`
//!   (feature `firefox-cookies`), and only for the sites hyper-dl supports.
//!
//! Chromium-family stores are encrypted (DPAPI / AES-GCM / OS keyring) and are intentionally not
//! decrypted here; export a cookies.txt from that browser instead.

use crate::{Error, Result};
use reqwest::cookie::Jar;
use std::{path::Path, time::{SystemTime, UNIX_EPOCH}};
use url::Url;

#[cfg_attr(not(feature = "firefox-cookies"), allow(dead_code))]
const SITE_DOMAINS: &[&str] = &["youtube.com", "instagram.com"];

pub fn add(jar: &Jar, domain: &str, path: &str, secure: bool, name: &str, value: &str) -> bool {
    let host = domain.trim_start_matches('.');
    let Ok(url) = Url::parse(&format!("https://{host}/")) else { return false };
    let mut c = format!("{name}={value}; Domain={host}; Path={path}");
    if secure {
        c.push_str("; Secure");
    }
    jar.add_cookie_str(&c, &url);
    true
}

pub fn load_netscape(jar: &Jar, path: &Path) -> Result<usize> {
    let text = std::fs::read_to_string(path)
        .map_err(|e| Error::Cookies(format!("cannot read {}: {e}", path.display())))?;
    let now = SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0);
    let mut n = 0;
    for line in text.lines() {
        let line = line.trim_end();
        let line = line.strip_prefix("#HttpOnly_").unwrap_or(line);
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let f: Vec<&str> = line.split('\t').collect();
        if f.len() < 7 {
            continue;
        }
        let expiry: u64 = f[4].parse().unwrap_or(0);
        if expiry != 0 && expiry < now {
            continue;
        }
        if add(jar, f[0], f[2], f[3].eq_ignore_ascii_case("TRUE"), f[5], f[6]) {
            n += 1;
        }
    }
    Ok(n)
}

/// A cookies.txt in the current folder, or next to the executable.
pub fn find_file() -> Option<std::path::PathBuf> {
    let beside = std::env::current_exe().ok().and_then(|e| Some(e.parent()?.join("cookies.txt")));
    [Some("cookies.txt".into()), beside].into_iter().flatten().find(|p: &std::path::PathBuf| p.is_file())
}

/// `spec` is `firefox` or `firefox:<profile-dir-substring>`.
pub fn load_browser(jar: &Jar, spec: &str) -> Result<usize> {
    let (browser, profile) = match spec.split_once(':') {
        Some((b, p)) => (b, Some(p)),
        None => (spec, None),
    };
    if !browser.eq_ignore_ascii_case("firefox") {
        return Err(Error::Cookies(format!(
            "'{browser}' is not supported: Chromium-family cookie stores are encrypted and not decrypted by hyper-dl. \
             Export a cookies.txt from that browser and pass --cookies <file>"
        )));
    }
    firefox(jar, profile)
}

#[cfg(not(feature = "firefox-cookies"))]
fn firefox(_: &Jar, _: Option<&str>) -> Result<usize> {
    Err(Error::Cookies("built without the `firefox-cookies` feature".into()))
}

#[cfg(feature = "firefox-cookies")]
fn firefox(jar: &Jar, profile: Option<&str>) -> Result<usize> {
    use std::path::PathBuf;

    let mut roots: Vec<PathBuf> = Vec::new();
    if let Some(h) = dirs::home_dir() {
        roots.push(h.join(".mozilla/firefox"));
        roots.push(h.join("snap/firefox/common/.mozilla/firefox"));
        roots.push(h.join(".var/app/org.mozilla.firefox/.mozilla/firefox"));
    }
    if let Some(d) = dirs::data_dir() {
        roots.push(d.join("Mozilla/Firefox/Profiles")); // Windows (Roaming) and macOS (Application Support/Mozilla…)
        roots.push(d.join("Firefox/Profiles")); // macOS
    }

    let mut best: Option<(SystemTime, PathBuf)> = None;
    for root in roots {
        let Ok(rd) = std::fs::read_dir(&root) else { continue };
        for e in rd.flatten() {
            let db = e.path().join("cookies.sqlite");
            let name = e.file_name().to_string_lossy().to_string();
            if !db.is_file() || profile.map_or(false, |p| !name.contains(p)) {
                continue;
            }
            let m = std::fs::metadata(&db).and_then(|m| m.modified()).unwrap_or(UNIX_EPOCH);
            if best.as_ref().map_or(true, |(t, _)| m > *t) {
                best = Some((m, db));
            }
        }
    }
    let (_, db) = best.ok_or_else(|| Error::Cookies("no Firefox profile with cookies.sqlite found".into()))?;

    // Firefox keeps the DB locked while running: read a private copy (plus its WAL).
    let tmp = std::env::temp_dir().join(format!("hyper-dl-cookies-{}.sqlite", std::process::id()));
    std::fs::copy(&db, &tmp)?;
    let wal = PathBuf::from(format!("{}-wal", db.display()));
    let tmp_wal = PathBuf::from(format!("{}-wal", tmp.display()));
    if wal.is_file() {
        let _ = std::fs::copy(&wal, &tmp_wal);
    }

    let res = (|| -> std::result::Result<usize, rusqlite::Error> {
        let conn = rusqlite::Connection::open(&tmp)?;
        let mut stmt = conn.prepare("SELECT host, path, isSecure, name, value FROM moz_cookies")?;
        let rows = stmt.query_map([], |r| {
            Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?, r.get::<_, i64>(2)?, r.get::<_, String>(3)?, r.get::<_, String>(4)?))
        })?;
        let mut n = 0;
        for row in rows.flatten() {
            let (host, path, secure, name, value) = row;
            let bare = host.trim_start_matches('.');
            if SITE_DOMAINS.iter().any(|d| bare == *d || bare.ends_with(&format!(".{d}"))) && add(jar, &host, &path, secure != 0, &name, &value) {
                n += 1;
            }
        }
        Ok(n)
    })();

    let _ = std::fs::remove_file(&tmp);
    let _ = std::fs::remove_file(&tmp_wal);
    res.map_err(|e| Error::Cookies(e.to_string()))
}
