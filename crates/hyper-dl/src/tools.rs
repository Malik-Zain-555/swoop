//! Gets the programs that do part of the work: ffmpeg joins picture and sound, yt-dlp opens the sites without an
//! extractor of their own. Copies that are on the computer already are used first (see `find_tool`).

use crate::{
    download::{download, RemoveOnDrop},
    util::find_tool,
    DownloadOptions, Error, NoProgress, Progress, Result, Stream, StreamKind,
};
use reqwest::Client;
use sha2::{Digest, Sha256};
use std::{
    io::Write,
    path::{Path, PathBuf},
    sync::Arc,
};

const ALL: [(&str, &str); 2] = [("ffmpeg", "HYPERDL_FFMPEG"), ("yt-dlp", "HYPERDL_YTDLP")];

/// This one never changes, so what it has to look like is known here.
const FFMPEG: &str = "https://github.com/eugeneware/ffmpeg-static/releases/download/b6.1.1";
/// This one has to keep up with the sites. Its releases come with a list of hashes.
const YTDLP: &str = "https://github.com/yt-dlp/yt-dlp/releases/latest/download";

/// Where they go. HYPERDL_TOOLS names another folder, and then nothing outside of it is used.
pub fn folder() -> Option<PathBuf> {
    match std::env::var_os("HYPERDL_TOOLS") {
        Some(p) => Some(p.into()),
        None => Some(dirs::data_local_dir()?.join("Swoop").join("tools")),
    }
}

fn place(name: &str) -> Result<PathBuf> {
    let folder = folder().ok_or_else(|| Error::Tool("there is no folder for programs".into()))?;
    Ok(folder.join(format!("{name}{}", std::env::consts::EXE_SUFFIX)))
}

pub fn missing() -> Vec<&'static str> {
    ALL.into_iter().filter(|(name, env)| find_tool(name, env).is_none()).map(|(name, _)| name).collect()
}

/// File and SHA-256 of the ffmpeg for a system. Windows on ARM runs the usual one.
fn ffmpeg_for(os: &str, arch: &str) -> Option<(&'static str, &'static str)> {
    Some(match (os, arch) {
        ("windows", _) => ("ffmpeg-win32-x64.gz", "8883a3dffbd0a16cf4ef95206ea05283f78908dbfb118f73c83f4951dcc06d77"),
        ("macos", "aarch64") => ("ffmpeg-darwin-arm64.gz", "8923876afa8db5585022d7860ec7e589af192f441c56793971276d450ed3bbfa"),
        ("macos", _) => ("ffmpeg-darwin-x64.gz", "929b375c1182d956c51f7ac25e0b2b0411fb01f6f407aa15c9758efeb4242106"),
        ("linux", "x86_64") => ("ffmpeg-linux-x64.gz", "bfe8a8fc511530457b528c48d77b5737527b504a3797a9bc4866aeca69c2dffa"),
        ("linux", "aarch64") => ("ffmpeg-linux-arm64.gz", "754a678672298bc68156adff58aa7385a592c2b30b1d0ae8750c45c915c4bac0"),
        _ => return None,
    })
}

fn ytdlp_for(os: &str, arch: &str) -> Option<&'static str> {
    Some(match (os, arch) {
        ("windows", _) => "yt-dlp.exe",
        ("macos", _) => "yt-dlp_macos",
        ("linux", "x86_64") => "yt-dlp_linux",
        ("linux", "aarch64") => "yt-dlp_linux_aarch64",
        _ => return None,
    })
}

/// The hash of a file in a list as `sha256sum` writes it.
fn hash_in(list: &str, file: &str) -> Option<String> {
    list.lines().find_map(|l| {
        let (hash, name) = l.split_once(char::is_whitespace)?;
        (name.trim_start_matches([' ', '*']) == file && hash.len() == 64).then(|| hash.to_ascii_lowercase())
    })
}

fn hash(bytes: &[u8]) -> String {
    Sha256::digest(bytes).iter().map(|b| format!("{b:02x}")).collect()
}

async fn ytdlp_wanted(client: &Client) -> Result<(String, String)> {
    let (os, arch) = (std::env::consts::OS, std::env::consts::ARCH);
    let file = ytdlp_for(os, arch).ok_or_else(|| Error::Tool(format!("no yt-dlp for {os} on {arch}")))?;
    let list = client.get(format!("{YTDLP}/SHA2-256SUMS")).send().await?.error_for_status()?.text().await?;
    let hash = hash_in(&list, file).ok_or_else(|| Error::Tool("the list of yt-dlp files can't be read".into()))?;
    Ok((format!("{YTDLP}/{file}"), hash))
}

/// Download one of the programs. GitHub is slow for a single connection in some countries, so this takes many.
pub async fn get(client: &Client, name: &str, progress: Arc<dyn Progress>) -> Result<()> {
    let (url, want) = if name == "ffmpeg" {
        let (os, arch) = (std::env::consts::OS, std::env::consts::ARCH);
        let (file, hash) = ffmpeg_for(os, arch).ok_or_else(|| Error::Tool(format!("no ffmpeg for {os} on {arch}")))?;
        (format!("{FFMPEG}/{file}"), hash.to_string())
    } else {
        ytdlp_wanted(client).await?
    };
    let to = place(name)?;
    tokio::fs::create_dir_all(to.parent().expect("has a folder")).await?;
    let raw = RemoveOnDrop(to.with_extension(format!("{}.download", std::process::id())));
    // The address leads to another one. Asking for that once is enough for all parts.
    let real = client.head(&url).send().await?.error_for_status()?.url().to_string();
    // HTTP/2 would put all parts into one connection.
    let many = crate::build_client(true)?.client;
    download(&many, &Stream::new(real, StreamKind::Muxed, "bin"), &raw.0, &DownloadOptions::default(), progress).await?;
    let packed = url.ends_with(".gz");
    tokio::task::spawn_blocking(move || put(&std::fs::read(&raw.0)?, &want, packed, &to)).await?
}

/// Check what was downloaded and make a program of it. The file appears only once it is complete.
fn put(bytes: &[u8], want: &str, packed: bool, to: &Path) -> Result<()> {
    if hash(bytes) != want {
        return Err(Error::Tool("the download arrived damaged".into()));
    }
    std::fs::create_dir_all(to.parent().expect("has a folder"))?;
    let part = to.with_extension(format!("{}.part", std::process::id()));
    let write = || -> std::io::Result<()> {
        let mut f = std::fs::File::create(&part)?;
        if packed {
            std::io::copy(&mut flate2::read::GzDecoder::new(bytes), &mut f)?;
        } else {
            f.write_all(bytes)?;
        }
        f.sync_all()?;
        drop(f);
        #[cfg(unix)]
        std::fs::set_permissions(&part, std::os::unix::fs::PermissionsExt::from_mode(0o755))?;
        std::fs::rename(&part, to)
    };
    write().map_err(|e| {
        let _ = std::fs::remove_file(&part);
        e.into()
    })
}

/// Replace our own yt-dlp if there is a newer one. A copy from elsewhere is not ours to touch.
pub async fn update(client: &Client) -> Result<bool> {
    let ours = place("yt-dlp")?;
    if find_tool("yt-dlp", "HYPERDL_YTDLP").as_ref() != Some(&ours) {
        return Ok(false);
    }
    let (_, want) = ytdlp_wanted(client).await?;
    if hash(&tokio::fs::read(&ours).await?) == want {
        return Ok(false);
    }
    get(client, "yt-dlp", Arc::new(NoProgress)).await.map(|_| true)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_system_has_its_files() {
        for (os, arch) in [("windows", "x86_64"), ("windows", "aarch64"), ("macos", "x86_64"), ("macos", "aarch64"), ("linux", "x86_64"), ("linux", "aarch64")] {
            assert_eq!(ffmpeg_for(os, arch).unwrap().1.len(), 64);
            assert!(ytdlp_for(os, arch).is_some());
        }
    }

    #[test]
    fn the_right_line_of_the_list_is_used() {
        let (a, b) = ("a".repeat(64), "b".repeat(64));
        let list = format!("{a}  yt-dlp_linux_aarch64\n{b}  yt-dlp_linux\n");
        assert_eq!(hash_in(&list, "yt-dlp_linux"), Some(b));
        assert_eq!(hash_in(&list, "yt-dlp"), None);
    }

    #[test]
    fn only_what_was_expected_is_kept() {
        let dir = std::env::temp_dir().join(format!("swoop-tools-{}", std::process::id()));
        let to = dir.join("tool");
        let mut z = flate2::write::GzEncoder::new(Vec::new(), Default::default());
        z.write_all(b"program").unwrap();
        let packed = z.finish().unwrap();
        assert!(put(&packed, &"0".repeat(64), true, &to).is_err());
        assert!(!to.exists());
        put(&packed, &hash(&packed), true, &to).unwrap();
        assert_eq!(std::fs::read(&to).unwrap(), b"program");
        assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 1);
        std::fs::remove_dir_all(dir).unwrap();
    }
}
