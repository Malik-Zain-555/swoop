//! YouTube via InnerTube. `/player` is asked as several app clients at the same moment, because each of
//! them is refused some videos and none of them needs the JavaScript player. `/browse` lists playlists
//! and channels.

use super::Extractor;
use crate::{
    http::{HttpContext, DESKTOP_UA},
    manifest::{tier, Entry, MediaManifest, Meta, Resolved, Stream, StreamKind, Subtitle},
    util::{host_matches, parse_clock},
    Error, Result,
};
use async_trait::async_trait;
use futures::{stream::FuturesUnordered, StreamExt};
use regex::Regex;
use reqwest::Client;
use serde_json::{json, Value};
use std::{
    collections::HashSet,
    sync::{LazyLock, Mutex},
    time::{Duration, Instant},
};
use url::Url;

const SITE: &str = "youtube";
const VISION: &str = "VISIONOS";
const LISTER: &str = "ANDROID";
const WEB: &str = "WEB";
const WEB_VERSION: &str = "2.20260708.00.00";
/// Once one client has answered with links, the others get at most this much longer. Most of the time
/// the answers that matter are there long before.
const GRACE: Duration = Duration::from_millis(2500);
static ID_RE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^[A-Za-z0-9_-]{11}$").unwrap());

pub struct YouTube;

struct Profile {
    name: &'static str,
    id: u32,
    version: &'static str,
    ua: &'static str,
    client: Value,
}

/// Best first. YouTube cuts off or refuses streams for most app clients unless they send a "PO token",
/// so the ones that need neither that nor the JavaScript player come first. When these rot, compare with
/// `INNERTUBE_CLIENTS` in yt-dlp's `extractor/youtube/_base.py`.
fn profiles() -> Vec<Profile> {
    const SAFARI: &str = "Mozilla/5.0 (Macintosh; Intel Mac OS X 15_7_3) AppleWebKit/605.1.15 (KHTML, like Gecko) Version/26.0 Safari/605.1.15";
    const PRODUCER: &str = "com.google.ios.youtubeproducer/0.147.945 (iPhone16,2; U; CPU iOS 18_3_2 like Mac OS X;)";
    vec![
        // Every resolution, but refuses "made for kids" videos.
        Profile {
            name: VISION,
            id: 101,
            version: "1.02",
            ua: SAFARI,
            client: json!({
                "clientName": "VISIONOS", "clientVersion": "1.02", "userAgent": SAFARI,
                "deviceMake": "Apple", "deviceModel": "RealityDevice17,1",
                "osName": "visionOS", "osVersion": "26.5.23O471", "hl": "en", "gl": "US"
            }),
        },
        // Has the "made for kids" videos, in H.264 + AAC only.
        Profile {
            name: "IOS_PRODUCER",
            id: 92,
            version: "0.147.945",
            ua: PRODUCER,
            client: json!({
                "clientName": "IOS_PRODUCER", "clientVersion": "0.147.945", "userAgent": PRODUCER,
                "deviceMake": "Apple", "deviceModel": "iPhone16,2",
                "osName": "iPhone", "osVersion": "18.3.2.22D82", "hl": "en", "gl": "US"
            }),
        },
        // Last resort: only short videos are served in full.
        Profile {
            name: "IOS",
            id: 5,
            version: "20.11.6",
            ua: "com.google.ios.youtube/20.11.6 (iPhone16,2; U; CPU iOS 18_3_2 like Mac OS X;)",
            client: json!({
                "clientName": "IOS", "clientVersion": "20.11.6",
                "deviceMake": "Apple", "deviceModel": "iPhone16,2",
                "osName": "iPhone", "osVersion": "18.3.2.22D82", "hl": "en", "gl": "US"
            }),
        },
        // Gives no links, but lists every resolution there is.
        Profile {
            name: LISTER,
            id: 3,
            version: "21.26.364",
            ua: "com.google.android.youtube/21.26.364 (Linux; U; Android 11) gzip",
            client: json!({
                "clientName": "ANDROID", "clientVersion": "21.26.364", "androidSdkVersion": 30,
                "osName": "Android", "osVersion": "11", "hl": "en", "gl": "US"
            }),
        },
        // Gives no links either, but knows the upload date, category and likes.
        Profile { name: WEB, id: 1, version: WEB_VERSION, ua: DESKTOP_UA, client: web_client() },
    ]
}

fn web_client() -> Value {
    json!({ "clientName": "WEB", "clientVersion": WEB_VERSION, "hl": "en", "gl": "US" })
}

fn video_id(url: &str) -> Option<String> {
    let u = Url::parse(url).ok()?;
    let host = u.host_str()?.to_string();
    let segs: Vec<&str> = u.path_segments()?.filter(|s| !s.is_empty()).collect();
    let cand = if host.ends_with("youtu.be") {
        segs.first().map(|s| s.to_string())
    } else if let Some((_, v)) = u.query_pairs().find(|(k, _)| k == "v") {
        Some(v.into_owned())
    } else if matches!(segs.first().copied(), Some("shorts" | "embed" | "live" | "v")) {
        segs.get(1).map(|s| s.to_string())
    } else {
        None
    };
    cand.filter(|c| ID_RE.is_match(c))
}

/// The playlist a link names, even when it also names a video.
pub fn list_id(url: &str) -> Option<String> {
    let u = Url::parse(url).ok()?;
    let (_, id) = u.query_pairs().find(|(k, _)| k == "list")?;
    let fine = id.len() > 1 && id.chars().all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_');
    (fine && host_matches(url, &["youtube.com", "youtu.be"])).then(|| id.into_owned())
}

/// An anonymous visitor id. One is good for hours, so it is asked for once.
async fn visitor_data(client: &Client) -> Option<String> {
    static CACHE: Mutex<Option<(Instant, String)>> = Mutex::new(None);
    if let Some((at, v)) = &*CACHE.lock().unwrap() {
        if at.elapsed() < Duration::from_secs(4 * 3600) {
            return Some(v.clone());
        }
    }
    let v = fetch_visitor_data(client, &profiles()[0]).await?;
    *CACHE.lock().unwrap() = Some((Instant::now(), v.clone()));
    Some(v)
}

/// Open the connection and get a visitor id ahead of the first link.
pub async fn warm_up(client: &Client) {
    visitor_data(client).await;
    // With the id remembered, nothing was sent.
    let _ = client.get("https://www.youtube.com/generate_204").send().await;
}

async fn fetch_visitor_data(client: &Client, p: &Profile) -> Option<String> {
    let resp = client
        .post("https://www.youtube.com/youtubei/v1/visitor_id?prettyPrint=false")
        .header("User-Agent", p.ua)
        .header("X-YouTube-Client-Name", p.id.to_string())
        .header("X-YouTube-Client-Version", p.version)
        .json(&json!({ "context": { "client": p.client } }))
        .send()
        .await
        .ok()?;
    let v: Value = resp.json().await.ok()?;
    v["responseContext"]["visitorData"].as_str().map(String::from)
}

async fn player(client: &Client, id: &str, p: &Profile, visitor: Option<&str>) -> Result<Value> {
    let mut client_ctx = p.client.clone();
    if let Some(vd) = visitor {
        client_ctx["visitorData"] = json!(vd);
    }
    let body = json!({
        "context": { "client": client_ctx },
        "videoId": id,
        "contentCheckOk": true,
        "racyCheckOk": true,
    });
    let mut req = client
        .post("https://www.youtube.com/youtubei/v1/player?prettyPrint=false")
        .header("User-Agent", p.ua)
        .header("X-YouTube-Client-Name", p.id.to_string())
        .header("X-YouTube-Client-Version", p.version);
    if let Some(vd) = visitor {
        req = req.header("X-Goog-Visitor-Id", vd);
    }
    let resp = req.json(&body).send().await?.error_for_status()?;
    Ok(resp.json().await?)
}

fn parse_mime(m: &str) -> (String, String, Vec<String>) {
    let (main, rest) = m.split_once(';').unwrap_or((m, ""));
    let main = main.trim();
    let (ty, sub) = main.split_once('/').unwrap_or((main, ""));
    let codecs = rest
        .split_once("codecs=")
        .map(|(_, c)| c.trim().trim_matches('"').split(',').map(|x| x.trim().to_string()).collect())
        .unwrap_or_default();
    (ty.into(), sub.into(), codecs)
}

/// Streams with a link go to `out`. Of those without one, the resolution goes to `seen`.
fn collect(v: &Value, ua: &str, out: &mut Vec<Stream>, seen: &mut Vec<u32>) {
    for key in ["formats", "adaptiveFormats"] {
        for f in v["streamingData"][key].as_array().into_iter().flatten() {
            let side = |k: &str| f[k].as_u64().map(|x| x as u32);
            let Some(url) = f["url"].as_str() else {
                seen.extend(Some(tier(side("width"), side("height"))).filter(|t| *t > 0));
                continue;
            };
            // "Stable volume" copies (DRC) can outrank the original on bitrate.
            if f["isDrc"].as_bool() == Some(true) {
                continue;
            }
            let (ty, sub, codecs) = parse_mime(f["mimeType"].as_str().unwrap_or(""));
            let kind = if key == "formats" {
                StreamKind::Muxed
            } else if ty == "audio" {
                StreamKind::Audio
            } else {
                StreamKind::Video
            };
            let ext = match (ty.as_str(), sub.as_str()) {
                ("audio", "mp4") => "m4a".to_string(),
                (_, s) if !s.is_empty() => s.to_string(),
                _ => "mp4".to_string(),
            };
            let mut s = Stream::new(url, kind, ext);
            s.width = side("width");
            s.height = side("height");
            s.fps = f["fps"].as_f64().map(|x| x as f32);
            s.bitrate = f["bitrate"].as_u64().unwrap_or(0);
            s.filesize = f["contentLength"].as_str().and_then(|x| x.parse().ok());
            (s.vcodec, s.acodec) = match kind {
                StreamKind::Muxed => (codecs.first().cloned(), codecs.get(1).cloned()),
                StreamKind::Audio => (None, codecs.first().cloned()),
                _ => (codecs.first().cloned(), None),
            };
            s.headers = vec![("User-Agent".into(), ua.into())];
            // "en-US.4": the number tells what kind of track it is.
            s.language = f["audioTrack"]["id"].as_str().and_then(|i| i.split('.').next()).map(String::from);
            s.note = f["itag"].as_u64().map(|i| format!("itag {i}"));
            out.push(s);
        }
    }
}

#[async_trait]
impl Extractor for YouTube {
    fn name(&self) -> &'static str {
        SITE
    }

    fn can_handle(&self, url: &str) -> bool {
        host_matches(url, &["youtube.com", "youtu.be", "youtube-nocookie.com"])
    }

    async fn extract(&self, http: &HttpContext, url: &str) -> Result<Resolved> {
        if let Some(id) = video_id(url) {
            return Ok(Resolved::media(url, vec![video(&http.client, &id).await?]));
        }
        let (list, channel) = match list_id(url) {
            Some(l) => (l, None),
            None => {
                let (l, c) = channel_uploads(&http.client, url).await?;
                (l, Some(c))
            }
        };
        playlist(&http.client, &list, channel).await
    }
}

async fn video(client: &Client, id: &str) -> Result<MediaManifest> {
    let mut asks: FuturesUnordered<_> = profiles()
        .into_iter()
        .enumerate()
        .map(|(rank, p)| async move {
            let visitor = if p.name == VISION { visitor_data(client).await } else { None };
            let reply = player(client, id, &p, visitor.as_deref()).await;
            (rank, p, reply)
        })
        .collect();

    let mut m = MediaManifest::new(SITE, id, id);
    let mut found: Vec<(usize, Vec<Stream>)> = Vec::new();
    let (mut errors, mut seen): (Vec<String>, Vec<u32>) = Default::default();
    let (mut details, mut original) = (None, None);
    // The first client has every resolution, language and subtitle. Where it refuses, the lister knows at
    // least what there is.
    let (mut complete, mut asked, mut listed) = (false, false, false);
    let deadline = tokio::time::sleep(Duration::from_secs(20));
    tokio::pin!(deadline);

    loop {
        let (rank, p, reply) = tokio::select! {
            r = asks.next() => match r { Some(r) => r, None => break },
            _ = &mut deadline => break,
        };
        asked |= p.name == VISION;
        listed |= p.name == LISTER;
        let v = match reply {
            Ok(v) => v,
            Err(e) => {
                errors.push(format!("{}: {e}", p.name));
                if !found.is_empty() && asked && listed && m.meta.date.is_some() {
                    break;
                }
                continue;
            }
        };
        if v["videoDetails"]["isLive"].as_bool() == Some(true) {
            return Err(Error::extract(SITE, "live streams are not supported"));
        }
        if p.name == WEB {
            read_extras(&v["microformat"]["playerMicroformatRenderer"], &mut m.meta);
        } else if v["playabilityStatus"]["status"].as_str() != Some("OK") {
            let s = &v["playabilityStatus"];
            let why = s["reason"].as_str().or(s["status"].as_str()).unwrap_or("no answer");
            if !errors.iter().any(|e| e == why) {
                errors.push(why.to_string());
            }
        } else {
            if m.subtitles.is_empty() {
                m.subtitles = subtitles(&v);
            }
            original = original.or_else(|| original_language(&v));
            let mut streams = Vec::new();
            collect(&v, p.ua, &mut streams, &mut seen);
            if details.is_none() && v["videoDetails"]["title"].is_string() {
                details = Some(v["videoDetails"].clone());
            }
            if !streams.is_empty() {
                if found.is_empty() {
                    deadline.as_mut().reset(tokio::time::Instant::now() + GRACE);
                }
                complete |= p.name == VISION; // this one leaves no resolution out
                found.push((rank, streams));
            }
        }
        if m.meta.date.is_some() && (complete || (asked && listed && !found.is_empty())) {
            break;
        }
    }

    // Best client last: of equal streams, the last one is picked.
    found.sort_by_key(|(rank, _)| std::cmp::Reverse(*rank));
    m.streams = found.into_iter().flat_map(|(_, s)| s).collect();
    m.split_dubs(original.as_deref());
    if m.streams.is_empty() {
        let why = if errors.is_empty() { "no links in any reply".into() } else { errors.join(" | ") };
        return Err(Error::extract(SITE, why));
    }
    if let Some(d) = &details {
        read_details(d, &mut m);
    }
    let best = m.streams.iter().map(Stream::tier).max().unwrap_or(0);
    seen.retain(|t| *t > best);
    seen.sort_unstable();
    seen.dedup();
    m.locked = seen;
    m.covers = ["maxresdefault", "sddefault", "hqdefault", "mqdefault"]
        .map(|n| format!("https://i.ytimg.com/vi/{id}/{n}.jpg"))
        .into();
    m.meta.page = Some(format!("https://www.youtube.com/watch?v={id}"));
    Ok(m)
}

fn original_language(v: &Value) -> Option<String> {
    let mut all = v["streamingData"]["adaptiveFormats"].as_array()?.iter().map(|f| &f["audioTrack"]);
    let t = all.find(|t| t["audioIsDefault"].as_bool() == Some(true))?;
    Some(t["id"].as_str()?.split('.').next()?.to_string())
}

fn subtitles(v: &Value) -> Vec<Subtitle> {
    let all = v["captions"]["playerCaptionsTracklistRenderer"]["captionTracks"].as_array().into_iter().flatten();
    all.filter_map(|t| {
        let mut url = Url::parse(t["baseUrl"].as_str()?).ok()?;
        // Some links ask for another format already, and the first wish counts.
        let rest: Vec<(String, String)> = url.query_pairs().into_owned().filter(|(k, _)| k != "fmt").collect();
        url.query_pairs_mut().clear().extend_pairs(rest).append_pair("fmt", "vtt");
        Some(Subtitle { language: t["languageCode"].as_str()?.into(), generated: t["kind"].as_str() == Some("asr"), url: url.into() })
    })
    .collect()
}

fn number(v: &Value) -> Option<u64> {
    v.as_u64().or_else(|| v.as_str()?.parse().ok())
}

fn read_extras(v: &Value, meta: &mut Meta) {
    meta.date = v["publishDate"].as_str().and_then(|d| d.get(..10)).map(String::from);
    meta.category = v["category"].as_str().map(String::from);
    meta.likes = number(&v["likeCount"]);
}

fn read_details(v: &Value, m: &mut MediaManifest) {
    if let Some(t) = v["title"].as_str() {
        m.title = t.into();
    }
    let author = v["author"].as_str().unwrap_or("");
    let artist = author.strip_suffix(" - Topic").unwrap_or(author);
    m.uploader = Some(artist.to_string()).filter(|a| !a.is_empty());
    m.meta.duration = number(&v["lengthSeconds"]).map(|n| n as f64);
    m.meta.views = number(&v["viewCount"]);
    m.meta.tags = v["keywords"].as_array().into_iter().flatten().filter_map(|k| k.as_str().map(String::from)).collect();
    m.meta.description = v["shortDescription"].as_str().map(String::from);
    if let Some((track, artist, album)) = m.meta.description.as_deref().and_then(music_credits) {
        (m.meta.track, m.meta.artist, m.meta.album) = (Some(track), Some(artist), Some(album));
    }
}

/// Official audio uploads all share one description layout: "Provided to YouTube by X", then
/// "Track · Artist · Artist", then the album.
fn music_credits(description: &str) -> Option<(String, String, String)> {
    let mut lines = description.lines().map(str::trim).filter(|l| !l.is_empty());
    lines.next().filter(|l| l.starts_with("Provided to YouTube by"))?;
    let (track, artists) = lines.next()?.split_once(" · ")?;
    Some((track.into(), artists.replace(" · ", ", "), lines.next()?.into()))
}

async fn innertube(client: &Client, endpoint: &str, mut body: Value) -> Result<Value> {
    body["context"] = json!({ "client": web_client() });
    let url = format!("https://www.youtube.com/youtubei/v1/{endpoint}?prettyPrint=false");
    Ok(client.post(url).json(&body).send().await?.error_for_status()?.json().await?)
}

/// Every channel has hidden playlists of its uploads: `UU` for all, `UULF` for videos, `UUSH` for Shorts.
async fn channel_uploads(client: &Client, url: &str) -> Result<(String, String)> {
    let bad = || Error::extract(SITE, "this link is not a video, playlist or channel");
    let u = Url::parse(url).map_err(|_| bad())?;
    let segs: Vec<&str> = u.path_segments().ok_or_else(bad)?.filter(|s| !s.is_empty()).collect();
    let name = segs.first().filter(|s| s.starts_with('@') || matches!(**s, "channel" | "c" | "user")).ok_or_else(bad)?;
    let home = if name.starts_with('@') { name.to_string() } else { format!("{name}/{}", segs.get(1).ok_or_else(bad)?) };
    let v = innertube(client, "navigation/resolve_url", json!({ "url": format!("https://www.youtube.com/{home}") })).await?;
    let id = v["endpoint"]["browseEndpoint"]["browseId"].as_str().and_then(|i| i.strip_prefix("UC")).ok_or_else(bad)?;
    let kind = match segs.last() {
        Some(&"shorts") => "UUSH",
        Some(&"videos") => "UULF",
        _ => "UU",
    };
    let shown = home.rsplit('/').next().unwrap_or(&home).trim_start_matches('@').to_string();
    Ok((format!("{kind}{id}"), shown))
}

async fn playlist(client: &Client, id: &str, channel: Option<String>) -> Result<Resolved> {
    let first = innertube(client, "browse", json!({ "browseId": format!("VL{id}") })).await?;
    let mut title = first["metadata"]["playlistMetadataRenderer"]["title"].as_str().unwrap_or("YouTube playlist").to_string();
    if let Some(c) = &channel {
        title = format!("{c} - {title}");
    }

    let (mut entries, mut seen) = (Vec::new(), HashSet::new());
    let mut next = read_page(&first, &mut entries, &mut seen);
    while let Some(token) = next {
        let before = entries.len();
        let page = innertube(client, "browse", json!({ "continuation": token })).await?;
        next = read_page(&page, &mut entries, &mut seen);
        if entries.len() == before {
            break;
        }
    }
    if entries.is_empty() {
        return Err(Error::extract(SITE, "this playlist is empty, private or does not exist"));
    }
    Ok(Resolved { title, uploader: channel, list: true, entries })
}

/// Adds the videos on one page of a list and returns the token for the next page.
fn read_page(page: &Value, out: &mut Vec<Entry>, seen: &mut HashSet<String>) -> Option<String> {
    let items = video_list(page)?;
    for e in items.iter().filter_map(list_entry) {
        if seen.insert(e.url.clone()) {
            out.push(e);
        }
    }
    // Only a token inside this list continues it. Others on the page lead to recommendations.
    items.last().filter(|l| list_entry(l).is_none()).and_then(|l| find_str(l, "token"))
}

/// The first array that holds videos.
fn video_list(v: &Value) -> Option<&Vec<Value>> {
    match v {
        Value::Array(a) if a.iter().any(|x| list_entry(x).is_some()) => Some(a),
        Value::Array(a) => a.iter().find_map(video_list),
        Value::Object(o) => o.values().find_map(video_list),
        _ => None,
    }
}

fn find_str(v: &Value, key: &str) -> Option<String> {
    match v {
        Value::Object(o) => match o.get(key) {
            Some(Value::String(s)) => Some(s.clone()),
            _ => o.values().find_map(|x| find_str(x, key)),
        },
        Value::Array(a) => a.iter().find_map(|x| find_str(x, key)),
        _ => None,
    }
}

fn list_entry(v: &Value) -> Option<Entry> {
    let v = v.pointer("/richItemRenderer/content").unwrap_or(v);
    let (id, title, duration, path);
    if let Some(l) = v.get("lockupViewModel") {
        if l["contentType"].as_str() != Some("LOCKUP_CONTENT_TYPE_VIDEO") {
            return None;
        }
        id = l["contentId"].as_str()?;
        title = l.pointer("/metadata/lockupMetadataViewModel/title/content")?.as_str()?;
        duration = l.pointer("/contentImage/thumbnailViewModel/overlays").and_then(|o| {
            let badges = o.as_array()?.iter().filter_map(|x| x.pointer("/thumbnailBottomOverlayViewModel/badges")?.as_array());
            badges.flatten().find_map(|b| parse_clock(b["thumbnailBadgeViewModel"]["text"].as_str()?))
        });
        path = "watch?v=";
    } else if let Some(s) = v.get("shortsLockupViewModel") {
        id = s.pointer("/onTap/innertubeCommand/reelWatchEndpoint/videoId")?.as_str()?;
        title = s.pointer("/overlayMetadata/primaryText/content").and_then(Value::as_str).unwrap_or(id);
        duration = None;
        path = "shorts/";
    } else {
        let p = v.get("playlistVideoRenderer")?;
        id = p["videoId"].as_str()?;
        title = p.pointer("/title/runs/0/text")?.as_str()?;
        duration = number(&p["lengthSeconds"]).map(|n| n as f64);
        path = "watch?v=";
    }
    Some(Entry {
        url: format!("https://www.youtube.com/{path}{id}"),
        title: title.into(),
        duration,
        thumb: Some(format!("https://i.ytimg.com/vi/{id}/mqdefault.jpg")),
        media: None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_the_id_in_every_link_style() {
        for link in [
            "https://www.youtube.com/watch?v=jNQXAC9IVRw",
            "https://m.youtube.com/watch?v=jNQXAC9IVRw&t=5s",
            "https://www.youtube.com/watch?v=jNQXAC9IVRw&list=PL123&index=2",
            "https://youtu.be/jNQXAC9IVRw?si=abc",
            "https://youtube.com/shorts/jNQXAC9IVRw?feature=share",
            "https://www.youtube.com/live/jNQXAC9IVRw",
            "https://music.youtube.com/watch?v=jNQXAC9IVRw",
        ] {
            assert_eq!(video_id(link).as_deref(), Some("jNQXAC9IVRw"), "{link}");
        }
    }

    #[test]
    fn volume_compressed_audio_is_never_picked() {
        let audio = |drc: bool, bitrate| {
            json!({"url": "https://a/v", "mimeType": "audio/webm; codecs=\"opus\"", "bitrate": bitrate, "isDrc": drc})
        };
        let v = json!({"streamingData": {"adaptiveFormats": [audio(true, 130), audio(false, 129)]}});
        let mut out = Vec::new();
        collect(&v, "ua", &mut out, &mut Vec::new());
        assert_eq!(out.iter().map(|s| s.bitrate).collect::<Vec<_>>(), [129]);
    }

    #[test]
    fn streams_without_a_link_still_show_what_exists() {
        let v = json!({"streamingData": {"adaptiveFormats": [{"width": 3840, "height": 2160}, {"mimeType": "audio/mp4"}]}});
        let (mut out, mut seen) = (Vec::new(), Vec::new());
        collect(&v, "ua", &mut out, &mut seen);
        assert!(out.is_empty());
        assert_eq!(seen, [2160]);
    }

    #[test]
    fn clients_that_serve_whole_videos_come_first() {
        let names: Vec<_> = profiles().iter().map(|p| p.name).collect();
        assert_eq!(names, ["VISIONOS", "IOS_PRODUCER", "IOS", "ANDROID", "WEB"]);
    }

    #[test]
    fn music_uploads_name_their_artist_and_album() {
        let d = "Provided to YouTube by Label\n\nSong · Ann · Bob\n\nThe Album\n\n℗ 2020";
        assert_eq!(music_credits(d), Some(("Song".into(), "Ann, Bob".into(), "The Album".into())));
        assert_eq!(music_credits("Hello\nA · B\nC"), None);
    }

    #[test]
    fn subtitles_are_asked_for_as_vtt() {
        let v = json!({"captions": {"playerCaptionsTracklistRenderer": {"captionTracks": [
            {"baseUrl": "https://y/t?fmt=srv3&v=a%20b", "languageCode": "ur", "kind": "asr"}]}}});
        let s = subtitles(&v);
        assert_eq!((s[0].url.as_str(), s[0].language.as_str(), s[0].generated), ("https://y/t?v=a+b&fmt=vtt", "ur", true));
    }

    #[test]
    fn playlist_ids() {
        assert_eq!(list_id("https://www.youtube.com/watch?v=jNQXAC9IVRw&list=PL1-_a").as_deref(), Some("PL1-_a"));
        assert_eq!(list_id("https://www.youtube.com/watch?v=jNQXAC9IVRw"), None);
        assert_eq!(list_id("https://evil.com/?list=PL1"), None);
    }

    fn item(id: &str) -> Value {
        json!({"lockupViewModel": {
            "contentId": id, "contentType": "LOCKUP_CONTENT_TYPE_VIDEO",
            "contentImage": {"thumbnailViewModel": {"overlays": [{"thumbnailBottomOverlayViewModel": {"badges": [
                {"thumbnailBadgeViewModel": {"text": "1:30"}}]}}]}},
            "metadata": {"lockupMetadataViewModel": {"title": {"content": "T"}}}}})
    }

    #[test]
    fn a_list_page_gives_each_video_once_and_the_next_token() {
        let more = json!({"continuationItemViewModel": {"continuationCommand": {"token": "NEXT"}}});
        let page = json!({"contents": [{"itemSectionRenderer": {"contents": [item("a"), item("b"), item("a"), more]}}]});
        let (mut out, mut seen) = (Vec::new(), HashSet::new());
        assert_eq!(read_page(&page, &mut out, &mut seen).as_deref(), Some("NEXT"));
        let urls: Vec<_> = out.iter().map(|e| e.url.as_str()).collect();
        assert_eq!(urls, ["https://www.youtube.com/watch?v=a", "https://www.youtube.com/watch?v=b"]);
        assert_eq!(out[0].duration, Some(90.0));
    }

    #[test]
    fn a_token_outside_the_list_is_not_followed() {
        let page = json!({"contents": [
            {"itemSectionRenderer": {"contents": [item("a")]}},
            {"continuationItemViewModel": {"token": "RECOMMENDATIONS"}}]});
        assert_eq!(read_page(&page, &mut Vec::new(), &mut HashSet::new()), None);
    }
}
