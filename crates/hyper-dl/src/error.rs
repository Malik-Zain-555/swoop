use std::path::PathBuf;
use thiserror::Error;

pub type Result<T> = std::result::Result<T, Error>;

#[derive(Debug, Error)]
pub enum Error {
    #[error("no extractor supports this URL: {0}")]
    Unsupported(String),

    #[error("[{site}] {msg}")]
    Extract { site: &'static str, msg: String },

    /// The site wants an account for this one.
    #[error("[{site}] {msg}")]
    NeedsLogin { site: &'static str, msg: String },

    /// It was read fine, and there is no video in it.
    #[error("[{site}] {msg}")]
    NoMedia { site: &'static str, msg: String },

    #[error("[{0}] no downloadable streams found")]
    NoStreams(&'static str),

    #[error("HTTP {status} for {}", .url.split('?').next().unwrap_or(""))]
    Status { status: u16, url: String },

    #[error("HTTP {status} on byte range {start}-{end} of {}", .url.split('?').next().unwrap_or(""))]
    PieceStatus { status: u16, start: u64, end: u64, url: String },

    #[error("server ignored byte range {start}-{end} of {}", .url.split('?').next().unwrap_or(""))]
    WrongRange { start: u64, end: u64, url: String },

    #[error("connection closed before the requested byte range was complete")]
    Truncated,

    #[error(
        "ffmpeg not found, so the streams were kept separate:\n  video: {}\n  audio: {}\n\
         install ffmpeg (or put it next to hyper-dl / set HYPERDL_FFMPEG) and run: ffmpeg -i <video> -i <audio> -c copy out.mp4",
        .video.display(), .audio.display()
    )]
    FfmpegMissing { video: PathBuf, audio: PathBuf },

    #[error("ffmpeg is needed for this and was not found. Install it, or put ffmpeg next to hyper-dl")]
    NoFfmpeg,

    #[error("yt-dlp: {0}")]
    YtDlp(String),

    #[error("{ours}\n      backup: {theirs}")]
    Both { ours: String, theirs: String },

    #[error("ffmpeg failed: {0}")]
    Mux(String),

    #[error("{0}")]
    Tool(String),

    #[error("cookies: {0}")]
    Cookies(String),

    #[error(transparent)]
    Http(#[from] reqwest::Error),

    #[error(transparent)]
    Io(#[from] std::io::Error),

    #[error(transparent)]
    Json(#[from] serde_json::Error),

    #[error(transparent)]
    Join(#[from] tokio::task::JoinError),
}

impl Error {
    pub fn extract(site: &'static str, msg: impl Into<String>) -> Self {
        Error::Extract { site, msg: msg.into() }
    }
}
