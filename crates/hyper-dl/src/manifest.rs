use crate::{Error, Result};
use serde::Serialize;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum StreamKind {
    /// Video and audio in one file.
    Muxed,
    /// Video only (adaptive).
    Video,
    /// Audio only (adaptive).
    Audio,
    /// A photo.
    Image,
}

#[derive(Debug, Clone, Serialize)]
pub struct Stream {
    pub url: String,
    pub kind: StreamKind,
    pub ext: String,
    pub width: Option<u32>,
    pub height: Option<u32>,
    pub fps: Option<f32>,
    pub bitrate: u64,
    pub vcodec: Option<String>,
    pub acodec: Option<String>,
    pub filesize: Option<u64>,
    /// Extra request headers needed to fetch this stream (User-Agent, Referer, ...).
    pub headers: Vec<(String, String)>,
    pub note: Option<String>,
    /// `filesize` came from the server itself, so the downloader does not have to ask again.
    #[serde(skip)]
    pub size_checked: bool,
    /// Unix time before which the link does not work yet.
    #[serde(skip)]
    pub available_at: Option<u64>,
    /// Of the sound, like "en-US".
    pub language: Option<String>,
    /// yt-dlp's name for this format.
    #[serde(skip)]
    pub format_id: Option<String>,
}

/// Resolution names people know. Anything close to one of them is called by that name.
pub const TIERS: [u32; 9] = [144, 240, 360, 480, 720, 1080, 1440, 2160, 4320];

/// "1080p" for 1920x1080, for a 1080x1920 Short and for a 1920x800 film alike.
pub fn tier(width: Option<u32>, height: Option<u32>) -> u32 {
    let (w, h) = (width.unwrap_or(0), height.unwrap_or(0));
    if w == 0 || h == 0 {
        return h;
    }
    let p = w.min(h).max((w.max(h) * 9 + 8) / 16);
    TIERS.into_iter().find(|t| t.abs_diff(p) * 10 <= *t).unwrap_or(p)
}

impl Stream {
    pub fn tier(&self) -> u32 {
        tier(self.width, self.height)
    }

    pub fn new(url: impl Into<String>, kind: StreamKind, ext: impl Into<String>) -> Self {
        Stream {
            url: url.into(),
            kind,
            ext: ext.into(),
            width: None,
            height: None,
            fps: None,
            bitrate: 0,
            vcodec: None,
            acodec: None,
            filesize: None,
            headers: Vec::new(),
            note: None,
            size_checked: false,
            available_at: None,
            language: None,
            format_id: None,
        }
    }

    /// Plays on everything, unlike VP9 and AV1.
    fn is_h264(&self) -> bool {
        self.vcodec.as_deref().is_some_and(|c| c.starts_with("avc") || c.starts_with("h264"))
    }

    pub fn is_mp4_family(&self) -> bool {
        matches!(self.ext.as_str(), "mp4" | "m4a" | "m4v")
    }
}

/// Everything known about a video besides its files.
#[derive(Debug, Clone, Default, Serialize)]
pub struct Meta {
    pub artist: Option<String>,
    pub album: Option<String>,
    pub track: Option<String>,
    pub description: Option<String>,
    /// `YYYY-MM-DD`
    pub date: Option<String>,
    /// Seconds.
    pub duration: Option<f64>,
    pub views: Option<u64>,
    pub likes: Option<u64>,
    pub category: Option<String>,
    pub tags: Vec<String>,
    pub page: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct Subtitle {
    pub language: String,
    /// Made by speech recognition.
    pub generated: bool,
    /// Of a WebVTT file.
    pub url: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct MediaManifest {
    pub site: &'static str,
    pub id: String,
    pub title: String,
    pub uploader: Option<String>,
    pub meta: Meta,
    /// Cover pictures, best first. The first ones may not exist.
    pub covers: Vec<String>,
    pub streams: Vec<Stream>,
    /// Resolutions the site has but did not give us a link for. yt-dlp can usually get these.
    pub locked: Vec<u32>,
    /// The sound in other languages, one for each.
    pub dubs: Vec<Stream>,
    pub subtitles: Vec<Subtitle>,
}

impl MediaManifest {
    pub fn new(site: &'static str, id: impl Into<String>, title: impl Into<String>) -> Self {
        MediaManifest {
            site,
            id: id.into(),
            title: title.into(),
            uploader: None,
            meta: Meta::default(),
            covers: Vec::new(),
            streams: Vec::new(),
            locked: Vec::new(),
            dubs: Vec::new(),
            subtitles: Vec::new(),
        }
    }

    pub fn is_photo(&self) -> bool {
        !self.streams.is_empty() && self.streams.iter().all(|s| s.kind == StreamKind::Image)
    }

    /// Take the sound in other languages out of `streams` and keep the best of each. `main` is the
    /// language of the original.
    pub(crate) fn split_dubs(&mut self, main: Option<&str>) {
        let Some(main) = main else { return };
        let is_dub = |s: &Stream| s.kind == StreamKind::Audio && s.language.as_deref().is_some_and(|l| l != main);
        let (mut dubs, rest): (Vec<_>, Vec<_>) = std::mem::take(&mut self.streams).into_iter().partition(is_dub);
        self.streams = rest;
        // Of equal ones the last is best, as everywhere in `streams`.
        dubs.reverse();
        dubs.sort_by(|a, b| (&a.language, b.is_mp4_family(), b.bitrate).cmp(&(&b.language, a.is_mp4_family(), a.bitrate)));
        dubs.dedup_by(|b, a| a.language == b.language);
        self.dubs = dubs;
    }

    /// Every resolution on offer, highest first.
    pub fn tiers(&self) -> Vec<u32> {
        let video = |s: &&Stream| matches!(s.kind, StreamKind::Video | StreamKind::Muxed);
        let mut t: Vec<u32> = self.streams.iter().filter(video).map(Stream::tier).chain(self.locked.iter().copied()).collect();
        t.retain(|t| *t > 0);
        t.sort_unstable_by(|a, b| b.cmp(a));
        t.dedup();
        t
    }

    /// Download size of a choice, when the site says.
    pub fn size_of(&self, audio_only: bool, max_height: Option<u32>) -> Option<u64> {
        match self.select(audio_only, max_height).ok()? {
            Selection::Single(s) => s.filesize,
            Selection::Merge { video, audio } => Some(video.filesize? + audio.filesize?),
        }
    }
}

/// One thing to download.
#[derive(Debug, Clone, Serialize)]
pub struct Entry {
    pub url: String,
    pub title: String,
    pub duration: Option<f64>,
    pub thumb: Option<String>,
    /// Already looked up. Playlist entries are looked up when their turn comes.
    pub media: Option<std::sync::Arc<MediaManifest>>,
}

impl Entry {
    pub fn ready(url: &str, m: MediaManifest) -> Self {
        Entry {
            url: url.into(),
            title: m.title.clone(),
            duration: m.meta.duration,
            thumb: m.covers.last().cloned(),
            media: Some(std::sync::Arc::new(m)),
        }
    }
}

/// What a link leads to: one video, or several.
#[derive(Debug, Clone, Serialize)]
pub struct Resolved {
    pub title: String,
    pub uploader: Option<String>,
    /// A playlist, channel or profile, which gets a folder of its own.
    pub list: bool,
    pub entries: Vec<Entry>,
}

impl Resolved {
    pub fn media(url: &str, items: Vec<MediaManifest>) -> Self {
        Resolved {
            title: items.first().map(|m| m.title.clone()).unwrap_or_default(),
            uploader: items.first().and_then(|m| m.uploader.clone()),
            list: false,
            entries: items.into_iter().map(|m| Entry::ready(url, m)).collect(),
        }
    }
}

pub enum Selection<'a> {
    Single(&'a Stream),
    Merge { video: &'a Stream, audio: &'a Stream },
}

fn best_res<'a>(it: impl Iterator<Item = &'a Stream>) -> Option<&'a Stream> {
    it.max_by_key(|s| (s.tier(), s.fps.is_some_and(|f| f > 35.0), s.is_h264(), s.is_mp4_family(), s.bitrate))
}

fn best_audio<'a>(audios: &[&'a Stream], prefer_mp4: Option<bool>) -> Option<&'a Stream> {
    audios
        .iter()
        .copied()
        .max_by_key(|s| (prefer_mp4.map_or(false, |p| s.is_mp4_family() == p), s.bitrate))
}

/// Container for a merged pair: mp4 when both sides are mp4-family, webm for VP9+Opus, else mkv.
pub fn merge_ext(video: &Stream, audio: &Stream) -> &'static str {
    if video.is_mp4_family() && audio.is_mp4_family() {
        "mp4"
    } else if video.ext == "webm" && audio.ext == "webm" {
        "webm"
    } else {
        "mkv"
    }
}

impl MediaManifest {
    /// Pick what to download. Adaptive video+audio wins only when it beats the best muxed stream
    /// on resolution; ties go to the muxed file (no ffmpeg needed).
    pub fn select(&self, audio_only: bool, max_height: Option<u32>) -> Result<Selection<'_>> {
        // With nothing small enough, the smallest there is comes closest.
        let smallest = self.streams.iter().filter(|s| !matches!(s.kind, StreamKind::Audio)).map(Stream::tier).min().unwrap_or(0);
        let within = |s: &&Stream| max_height.map_or(true, |m| s.tier() <= m.max(smallest));
        let of = |k: StreamKind| self.streams.iter().filter(move |s| s.kind == k);

        if self.is_photo() {
            return if audio_only {
                Err(Error::extract(self.site, "this is a photo, so there is no audio to save"))
            } else {
                of(StreamKind::Image).max_by_key(|s| s.width).map(Selection::Single).ok_or(Error::NoStreams(self.site))
            };
        }

        let audios: Vec<&Stream> = of(StreamKind::Audio).collect();
        let muxed = best_res(of(StreamKind::Muxed).filter(|s| within(s)));

        if audio_only {
            if let Some(a) = best_audio(&audios, Some(true)) {
                return Ok(Selection::Single(a));
            }
            return muxed.map(Selection::Single).ok_or(Error::NoStreams(self.site));
        }

        if !audios.is_empty() && audios.len() == self.streams.len() {
            return Err(Error::extract(self.site, "only the audio is available in full (use --audio-only to get it)"));
        }

        let video = best_res(of(StreamKind::Video).filter(|s| within(s)));
        let audio = best_audio(&audios, video.map(|v| v.is_mp4_family()));
        match (video, audio) {
            (Some(v), Some(a))
                if muxed.map_or(true, |m| v.tier() > m.tier()) =>
            {
                Ok(Selection::Merge { video: v, audio: a })
            }
            _ => muxed.or(video).map(Selection::Single).ok_or(Error::NoStreams(self.site)),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resolutions_get_their_usual_names() {
        let t = |w, h| tier(Some(w), Some(h));
        assert_eq!([t(1920, 1080), t(1080, 1920), t(1920, 800), t(426, 240), t(4096, 2160), t(640, 640)], [1080, 1080, 1080, 240, 2160, 640]);
        assert_eq!(tier(None, Some(333)), 333);
    }

    fn video(height: u32, codec: &str, bitrate: u64) -> Stream {
        let mut s = Stream::new(format!("{height}{codec}"), StreamKind::Muxed, "mp4");
        (s.height, s.vcodec, s.bitrate) = (Some(height), Some(codec.into()), bitrate);
        s
    }

    fn picked(m: &MediaManifest, cap: Option<u32>) -> &str {
        match m.select(false, cap).unwrap() {
            Selection::Single(s) => &s.url,
            Selection::Merge { .. } => panic!("expected one stream"),
        }
    }

    #[test]
    fn a_cap_below_everything_gives_the_smallest() {
        let mut m = MediaManifest::new("x", "i", "t");
        m.streams = vec![video(1080, "avc1", 5), video(480, "avc1", 2)];
        assert_eq!(picked(&m, Some(240)), "480avc1");
        assert_eq!(picked(&m, Some(720)), "480avc1");
        assert_eq!(picked(&m, None), "1080avc1");
    }

    #[test]
    fn other_languages_are_kept_apart() {
        let audio = |l: &str, ext: &str, bitrate| {
            let mut s = Stream::new(format!("{l}{bitrate}"), StreamKind::Audio, ext);
            (s.language, s.bitrate) = (Some(l.into()), bitrate);
            s
        };
        let mut m = MediaManifest::new("x", "i", "t");
        m.streams = vec![audio("hi", "m4a", 48), audio("ur", "m4a", 48), audio("en", "m4a", 128), audio("ur", "m4a", 128), audio("ur", "webm", 160), audio("hi", "m4a", 48)];
        m.streams[0].url = "from a worse client".into();
        m.split_dubs(Some("en"));
        assert_eq!(m.streams.iter().map(|s| s.url.as_str()).collect::<Vec<_>>(), ["en128"]);
        assert_eq!(m.dubs.iter().map(|s| s.url.as_str()).collect::<Vec<_>>(), ["hi48", "ur128"]);
    }

    #[test]
    fn h264_wins_at_the_same_resolution() {
        let mut m = MediaManifest::new("x", "i", "t");
        m.streams = vec![video(1080, "avc1", 5), video(1080, "av01", 9)];
        assert_eq!(picked(&m, None), "1080avc1");
    }
}
