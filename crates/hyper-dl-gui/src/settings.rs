//! User settings, kept as JSON in the OS configuration folder.

use crate::win;
use hyper_dl::{util::default_download_dir, DownloadOptions, Extras, FetchOptions, Want};
use serde::{Deserialize, Serialize};
use std::path::PathBuf;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum Quality {
    Best,
    Height(u32),
    M4a,
    Mp3,
    Cover,
    Subtitles,
}

impl Quality {
    pub const DEFAULTS: [Quality; 8] =
        [Quality::Best, Quality::Height(1080), Quality::Height(720), Quality::Height(480), Quality::M4a, Quality::Mp3, Quality::Cover, Quality::Subtitles];

    pub fn label(self) -> String {
        match self {
            Quality::Best => "Best".into(),
            Quality::Height(2160) => "4K".into(),
            Quality::Height(4320) => "8K".into(),
            Quality::Height(h) => format!("{h}p"),
            Quality::M4a => "M4A".into(),
            Quality::Mp3 => "MP3".into(),
            Quality::Cover => "Cover".into(),
            Quality::Subtitles => "Subtitles".into(),
        }
    }

    /// Audio only, and the resolution limit: what the library asks for.
    pub fn parts(self) -> (bool, Option<u32>) {
        match self {
            Quality::Height(h) => (false, Some(h)),
            Quality::M4a | Quality::Mp3 => (true, None),
            _ => (false, None),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Hotkey {
    pub ctrl: bool,
    pub alt: bool,
    pub shift: bool,
    /// Windows virtual key code.
    pub key: u32,
    pub name: String,
}

impl Hotkey {
    pub fn label(&self) -> String {
        let mut s = String::new();
        for (on, name) in [(self.ctrl, "Ctrl+"), (self.alt, "Alt+"), (self.shift, "Shift+")] {
            if on {
                s += name;
            }
        }
        s + &self.name
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    pub folder: PathBuf,
    pub quality: Quality,
    pub hotkey: Hotkey,
    /// Write title, artist, date and cover into the files.
    pub tags: bool,
    /// Save the cover and all details as separate files too.
    pub details: bool,
    /// Playlist items downloaded at the same time.
    pub at_once: usize,
    pub cookies: Option<PathBuf>,
    pub start_with_windows: bool,
    /// Subtitles to put into videos, like "en,ur" or "all". Empty for none.
    pub subtitle_languages: String,
    /// Other languages of the sound to put into videos, in the same way.
    pub dub_languages: String,
    /// Take part in the anonymous count of users.
    pub be_counted: bool,
    pub count_notice_seen: bool,
    /// Days since 1970.
    pub last_counted: Option<i64>,
    /// The user does not want to be asked to install.
    pub no_install: bool,
    /// Megabytes per second for all downloads together, 0 for no limit.
    pub speed_limit: f64,
    /// Offer to download when a video link is copied.
    pub watch_clipboard: bool,
    pub light: bool,
    /// Show name, folder, languages and the rest for a video, not only its quality.
    pub more_options: bool,
}

impl Default for Settings {
    fn default() -> Self {
        Settings {
            folder: default_download_dir(),
            quality: Quality::Best,
            hotkey: Hotkey { ctrl: false, alt: true, shift: false, key: 0x51, name: "Q".into() },
            tags: true,
            details: false,
            at_once: 8,
            cookies: None,
            start_with_windows: false,
            subtitle_languages: "all".into(),
            dub_languages: win::language().unwrap_or_else(|| "en".into()),
            be_counted: true,
            count_notice_seen: false,
            last_counted: None,
            no_install: false,
            speed_limit: 0.0,
            watch_clipboard: true,
            light: false,
            more_options: false,
        }
    }
}

impl Settings {
    /// SWOOP_SETTINGS names another file, for a portable copy or for testing.
    pub fn path() -> Option<PathBuf> {
        if let Some(p) = std::env::var_os("SWOOP_SETTINGS") {
            return Some(p.into());
        }
        Some(dirs::config_dir()?.join("Swoop").join("settings.json"))
    }

    /// With settings of its own, a copy runs next to the usual one.
    #[cfg(windows)]
    pub fn is_separate() -> bool {
        std::env::var_os("SWOOP_SETTINGS").is_some()
    }

    /// Settings from when this app was called hyper-dl.
    fn old() -> Option<Self> {
        let p = dirs::config_dir()?.join("hyper-dl").join("settings.json");
        let s: Self = serde_json::from_slice(&std::fs::read(p).ok()?).ok()?;
        let _ = s.save();
        Some(s)
    }

    pub fn load() -> Self {
        match Self::path().and_then(|p| std::fs::read(p).ok()) {
            Some(b) => serde_json::from_slice(&b).unwrap_or_default(),
            None => Self::old().unwrap_or_default(),
        }
    }

    pub fn save(&self) -> std::io::Result<()> {
        let Some(p) = Self::path() else { return Ok(()) };
        std::fs::create_dir_all(p.parent().expect("has a folder"))?;
        std::fs::write(p, serde_json::to_vec_pretty(self)?)
    }

    pub fn options(&self, q: Quality) -> FetchOptions {
        FetchOptions {
            output_dir: self.folder.clone(),
            want: match q {
                Quality::Best | Quality::Height(_) => Want::Video,
                Quality::M4a => Want::Audio,
                Quality::Mp3 => Want::Mp3,
                Quality::Cover => Want::Cover,
                Quality::Subtitles => Want::Subtitles,
            },
            max_height: q.parts().1,
            embed: self.tags,
            sidecar: self.details,
            jobs: self.at_once,
            subtitles: if self.subtitle_languages.trim().is_empty() { "all".into() } else { self.subtitle_languages.clone() },
            extras: Extras { subtitles: self.subtitle_languages.clone(), dubs: self.dub_languages.clone(), ..Default::default() },
            download: DownloadOptions::default(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn old_settings_files_keep_working() {
        let s: Settings = serde_json::from_str(r#"{"quality": {"Height": 720}}"#).unwrap();
        assert_eq!((s.quality, s.at_once, s.hotkey.label().as_str()), (Quality::Height(720), 8, "Alt+Q"));
    }
}
