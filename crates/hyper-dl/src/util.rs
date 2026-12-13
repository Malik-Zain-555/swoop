use std::path::{Path, PathBuf};
use url::Url;

/// True when the URL's host is `domain` or a subdomain of it, for any of `domains`.
pub fn host_matches(url: &str, domains: &[&str]) -> bool {
    let Ok(u) = Url::parse(url) else { return false };
    let Some(h) = u.host_str() else { return false };
    let h = h.to_ascii_lowercase();
    domains.iter().any(|d| h == *d || h.ends_with(&format!(".{d}")))
}

/// `<Downloads>` for the OS user, never the current directory (which may be System32).
pub fn default_download_dir() -> PathBuf {
    dirs::download_dir()
        .or_else(|| dirs::home_dir().map(|h| h.join("Downloads")))
        .unwrap_or_else(std::env::temp_dir)
}

pub fn sanitize_filename(s: &str) -> String {
    let cleaned: String = s
        .chars()
        .map(|c| if c.is_control() || "<>:\"/\\|?*".contains(c) { '_' } else { c })
        .collect();
    let t = cleaned.trim().trim_matches('.').trim();
    let out: String = t.chars().take(120).collect();
    let out = out.trim_end().to_string();
    if out.is_empty() { "download".into() } else { out }
}

pub fn suffixed(p: &Path, suffix: &str) -> PathBuf {
    let mut s = p.as_os_str().to_owned();
    s.push(suffix);
    PathBuf::from(s)
}

pub fn part_path(dest: &Path) -> PathBuf {
    suffixed(dest, ".part")
}

pub fn unique_path(dir: &Path, stem: &str, ext: &str) -> PathBuf {
    let mut p = dir.join(format!("{stem}.{ext}"));
    let mut n = 1;
    while p.exists() || part_path(&p).exists() {
        p = dir.join(format!("{stem} ({n}).{ext}"));
        n += 1;
    }
    p
}

pub fn truncate_chars(s: &str, n: usize) -> String {
    let t: String = s.chars().take(n).collect();
    if s.chars().count() > n { format!("{t}…") } else { t }
}

/// Parse the JSON inside `<script id="ID" ...>…</script>`.
pub fn script_json(html: &str, id: &str) -> Option<serde_json::Value> {
    let at = html.find(&format!("id=\"{id}\""))?;
    let start = html[at..].find('>')? + at + 1;
    let end = html[start..].find("</script>")? + start;
    serde_json::from_str(&html[start..end]).ok()
}

/// Where a helper program is: the `env` variable, next to our own executable (works from launchers with a
/// bare PATH), in PATH, where winget puts programs, which a running program's PATH does not know yet, or where
/// `tools` downloads them to.
pub fn find_tool(name: &str, env: &str) -> Option<PathBuf> {
    if let Some(p) = std::env::var_os(env) {
        return Some(p.into());
    }
    let file = format!("{name}{}", std::env::consts::EXE_SUFFIX);
    if let Some(only) = std::env::var_os("HYPERDL_TOOLS") {
        return Some(PathBuf::from(only).join(file)).filter(|p| p.is_file());
    }
    let beside = std::env::current_exe().ok().and_then(|e| Some(e.parent()?.to_path_buf()));
    let path = std::env::var_os("PATH").unwrap_or_default();
    let mut dirs: Vec<PathBuf> = beside.into_iter().chain(std::env::split_paths(&path)).collect();
    if cfg!(windows) {
        let winget = dirs::data_local_dir().unwrap_or_default().join("Microsoft/WinGet");
        dirs.push(winget.join("Links"));
        let inside = |d: PathBuf| std::fs::read_dir(d).into_iter().flatten().flatten().map(|e| e.path());
        for p in inside(winget.join("Packages")) {
            if p.file_name().is_some_and(|n| ["yt-dlp.", "Gyan.FFmpeg"].iter().any(|s| n.to_string_lossy().starts_with(s))) {
                dirs.extend(inside(p.clone()).map(|v| v.join("bin")));
                dirs.push(p);
            }
        }
    } else {
        // Programs started from the desktop do not get these.
        dirs.extend(["/opt/homebrew/bin", "/usr/local/bin"].map(PathBuf::from));
    }
    dirs.extend(crate::tools::folder());
    dirs.into_iter().map(|d| d.join(&file)).find(|p| p.is_file())
}

pub(crate) fn tool_path(name: &str, env: &str) -> PathBuf {
    find_tool(name, env).unwrap_or_else(|| name.into())
}

/// "1:02:03" to seconds.
pub fn parse_clock(s: &str) -> Option<f64> {
    s.trim().split(':').try_fold(0.0, |t, p| p.parse::<u32>().ok().map(|p| t * 60.0 + p as f64))
}

/// Unix seconds to `YYYY-MM-DD` (UTC).
pub fn day(unix: i64) -> String {
    // Civil-from-days, Howard Hinnant.
    let z = unix.div_euclid(86_400) + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let (d, m) = (doy - (153 * mp + 2) / 5 + 1, if mp < 10 { mp + 3 } else { mp - 9 });
    format!("{:04}-{m:02}-{d:02}", yoe + era * 400 + i64::from(m <= 2))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clock_and_day() {
        assert_eq!(parse_clock("1:02:03"), Some(3723.0));
        assert_eq!(parse_clock("LIVE"), None);
        assert_eq!((day(0), day(1_661_529_231), day(951_782_400)), ("1970-01-01".into(), "2022-08-26".into(), "2000-02-29".into()));
    }
}
