//! hyper-dl: native extractors + a segmented HTTP Range downloader. yt-dlp is only a backup for links
//! that the native extractors are refused.

pub mod cookies;
pub mod download;
pub mod engine;
pub mod error;
pub mod extractors;
pub mod http;
pub mod language;
pub mod manifest;
pub mod mux;
pub mod pipeline;
pub mod subtitles;
pub mod tools;
pub mod util;
pub mod ytdlp;

pub use download::{Control, DownloadOptions, Limiter, NoProgress, Progress};
pub use engine::Engine;
pub use error::{Error, Result};
pub use extractors::Extractor;
pub use http::{build_client, HttpContext};
pub use manifest::{Entry, MediaManifest, Meta, Resolved, Selection, Stream, StreamKind, Subtitle};
pub use pipeline::{fetch, fetch_entry, place, prepare, Extras, FetchOptions, Place, Reporter, Want};
