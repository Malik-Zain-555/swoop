//! Any other page: a quick look at what it contains, so that files it links to directly need no yt-dlp,
//! and pages without a video are recognised at once.

use crate::{
    http::HttpContext,
    manifest::{MediaManifest, Stream, StreamKind},
    util::sanitize_filename,
};
use regex::Regex;
use std::sync::LazyLock;
use url::Url;

/// Enough for the head and the player of nearly every page.
const READ: usize = 2 << 20;

#[derive(Debug, Clone)]
pub enum Sniff {
    /// The file itself, or a page with a plain link to it.
    Media(Box<MediaManifest>),
    /// A player of another site inside the page.
    Embed(String),
    /// There is a video, but finding its address takes more work.
    Likely,
    Nothing,
}

static TAG: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?is)<(video|source|iframe|audio)\b([^>]*)>").unwrap());
static SRC: LazyLock<Regex> = LazyLock::new(|| Regex::new(r#"(?i)\b(?:data-)?src\s*=\s*["']?([^"'\s>]+)"#).unwrap());
static META: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?is)<meta\b[^>]*>").unwrap());
static KEY: LazyLock<Regex> = LazyLock::new(|| Regex::new(r#"(?i)\b(?:property|name)\s*=\s*["']([^"']+)"#).unwrap());
static VALUE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r#"(?i)\bcontent\s*=\s*(?:"([^"]*)"|'([^']*)')"#).unwrap());
static TITLE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?is)<title[^>]*>(.*?)</title>").unwrap());
static HINT: LazyLock<Regex> = LazyLock::new(|| Regex::new(r#"(?i)"@type"\s*:\s*"VideoObject"|\.m3u8\b|\.mpd\b"#).unwrap());
static EMBED: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)^https://(?:www\.youtube(?:-nocookie)?\.com/embed/[\w-]{11}|player\.vimeo\.com/video/\d+|(?:www\.|geo\.)?dailymotion\.com/(?:embed|player)|streamable\.com/[eo]/|player\.twitch\.tv/|www\.tiktok\.com/embed)").unwrap()
});

/// Extension and kind of a media file, going by its address.
fn file_kind(u: &Url) -> Option<(StreamKind, &'static str)> {
    let ext = u.path().rsplit_once('.')?.1.to_ascii_lowercase();
    Some(match ext.as_str() {
        "mp4" | "m4v" => (StreamKind::Muxed, "mp4"),
        "webm" => (StreamKind::Muxed, "webm"),
        "mov" => (StreamKind::Muxed, "mov"),
        "mkv" => (StreamKind::Muxed, "mkv"),
        "mp3" => (StreamKind::Audio, "mp3"),
        "m4a" => (StreamKind::Audio, "m4a"),
        _ => return None,
    })
}

pub fn is_file(url: &str) -> bool {
    Url::parse(url).is_ok_and(|u| file_kind(&u).is_some())
}

fn unescape(s: &str) -> String {
    s.replace("&amp;", "&").replace("&quot;", "\"").replace("&#39;", "'").replace("&#x27;", "'").replace("&lt;", "<").replace("&gt;", ">")
}

fn file(u: &Url, kind: (StreamKind, &'static str), page: &Url) -> MediaManifest {
    let name = u.path_segments().and_then(|mut s| s.next_back()).unwrap_or("video");
    let name = name.rsplit_once('.').map_or(name, |(n, _)| n);
    let name = percent(name);
    // The address keeps files with the same name apart.
    let id = format!("{:08x}", u.as_str().bytes().fold(0x811c_9dc5u32, |h, b| (h ^ b as u32).wrapping_mul(0x0100_0193)));
    let mut m = MediaManifest::new("web", id, sanitize_filename(&name));
    let mut s = Stream::new(u.as_str(), kind.0, kind.1);
    s.headers = vec![("Referer".into(), page.as_str().into())];
    m.streams.push(s);
    m.uploader = page.host_str().map(|h| h.trim_start_matches("www.").to_string());
    m.meta.page = Some(page.to_string());
    m
}

fn percent(s: &str) -> String {
    url::form_urlencoded::parse(format!("x={}", s.replace('+', "%2B")).as_bytes()).next().map_or_else(|| s.into(), |(_, v)| v.into_owned())
}

pub async fn sniff(http: &HttpContext, url: &str) -> Sniff {
    let get = http.client.get(url).header("Accept", "text/html,*/*").header("Accept-Language", "en-US,en;q=0.8");
    let Ok(Ok(mut resp)) = tokio::time::timeout(std::time::Duration::from_secs(6), get.send()).await else { return Sniff::Nothing };
    // Many sites turn unknown programs away. yt-dlp knows some of them better.
    if !resp.status().is_success() {
        return Sniff::Nothing;
    }
    let page = resp.url().clone();
    let kind = resp.headers().get("content-type").and_then(|v| v.to_str().ok()).unwrap_or("").to_ascii_lowercase();
    let by_type = match kind.split(';').next().unwrap_or("").trim() {
        "video/mp4" => Some((StreamKind::Muxed, "mp4")),
        "video/webm" => Some((StreamKind::Muxed, "webm")),
        "video/quicktime" => Some((StreamKind::Muxed, "mov")),
        "audio/mpeg" => Some((StreamKind::Audio, "mp3")),
        "audio/mp4" => Some((StreamKind::Audio, "m4a")),
        "application/octet-stream" => file_kind(&page),
        _ => None,
    };
    if let Some(k) = by_type {
        let mut m = file(&page, k, &page);
        m.streams[0].filesize = resp.content_length();
        return Sniff::Media(Box::new(m));
    }
    if kind.contains("mpegurl") || kind.contains("dash+xml") {
        return Sniff::Likely;
    }
    if !kind.contains("html") {
        return Sniff::Nothing;
    }
    let mut body = Vec::new();
    while let Ok(Some(c)) = resp.chunk().await {
        body.extend_from_slice(&c);
        if body.len() > READ {
            break;
        }
    }
    read(&String::from_utf8_lossy(&body), &page)
}

fn read(html: &str, page: &Url) -> Sniff {
    let mut metas = Vec::new();
    for m in META.find_iter(html) {
        let (Some(k), Some(v)) = (KEY.captures(m.as_str()), VALUE.captures(m.as_str())) else { continue };
        let v = v.get(1).or(v.get(2)).map_or("", |v| v.as_str());
        metas.push((k[1].to_ascii_lowercase(), unescape(v)));
    }
    let meta = |k: &str| metas.iter().find(|(n, v)| n == k && !v.is_empty()).map(|(_, v)| v.clone());

    let mut files: Vec<(Url, (StreamKind, &'static str))> = Vec::new();
    let (mut embed, mut player) = (None, false);
    for t in TAG.captures_iter(html) {
        let tag = t[1].to_ascii_lowercase();
        let src = SRC.captures(&t[2]).and_then(|s| page.join(&unescape(&s[1])).ok());
        match (tag.as_str(), src) {
            ("iframe", Some(u)) if embed.is_none() && EMBED.is_match(u.as_str()) => embed = Some(u.to_string()),
            ("iframe", _) => {}
            (tag, src) => {
                player |= tag == "video";
                if let Some((u, k)) = src.filter(|u| u.scheme().starts_with("http")).and_then(|u| file_kind(&u).map(|k| (u, k))) {
                    files.push((u, k));
                }
            }
        }
    }
    // Silent loops in the background of a page are many; a page with one video means that one.
    files.dedup_by(|a, b| a.0 == b.0);
    let first = files.iter().find(|(_, k)| k.0 == StreamKind::Muxed).or(files.first()).cloned();
    if let Some((u, k)) = first {
        let mut m = file(&u, k, page);
        let title = meta("og:title").or_else(|| TITLE.captures(html).map(|t| unescape(t[1].trim())));
        if let Some(t) = title.filter(|t| !t.is_empty()) {
            m.title = t;
        }
        m.covers = meta("og:image").and_then(|i| page.join(&i).ok()).map(String::from).into_iter().collect();
        m.meta.description = meta("og:description");
        return Sniff::Media(Box::new(m));
    }
    if let Some(e) = embed {
        return Sniff::Embed(e);
    }
    let video = player
        || metas.iter().any(|(k, v)| (k.starts_with("og:video") || k == "twitter:player:stream") && !v.is_empty())
        || meta("og:type").is_some_and(|t| t.starts_with("video"))
        || HINT.is_match(html);
    if video { Sniff::Likely } else { Sniff::Nothing }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn look(html: &str) -> Sniff {
        read(html, &Url::parse("https://www.a.com/dir/page").unwrap())
    }

    #[test]
    fn plain_video_files_are_found() {
        let html = r#"<title>A &amp; B</title><meta content="/c.jpg" property="og:image"><video poster=x><source type="video/mp4" src="../v/my%20clip.mp4?a=1&amp;b=2"></video>"#;
        let Sniff::Media(m) = look(html) else { panic!() };
        assert_eq!((m.title.as_str(), m.streams[0].url.as_str()), ("A & B", "https://www.a.com/v/my%20clip.mp4?a=1&b=2"));
        assert_eq!((m.covers[0].as_str(), m.uploader.as_deref()), ("https://www.a.com/c.jpg", Some("a.com")));
    }

    #[test]
    fn other_signs_of_a_video() {
        assert!(matches!(look(r#"<iframe src="https://www.youtube.com/embed/jNQXAC9IVRw?x=1">"#), Sniff::Embed(_)));
        assert!(matches!(look(r#"<video src="blob:https://a/1">"#), Sniff::Likely));
        assert!(matches!(look(r#"<meta property="og:video:url" content="https://a/player">"#), Sniff::Likely));
        assert!(matches!(look(r#"<script>{"@type": "VideoObject"}</script>"#), Sniff::Likely));
    }

    #[test]
    fn ordinary_pages_have_nothing() {
        assert!(matches!(look(r#"<meta property="og:type" content="article"><iframe src="https://ads.com/x"></iframe><p>video"#), Sniff::Nothing));
    }
}
