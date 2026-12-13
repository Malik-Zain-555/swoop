//! Instagram. Strategies, in order:
//!   1. `/api/v1/media/{id}/info/` (needs cookies; the only way to get stories and private posts)
//!   2. the JSON inside the public `/p/{code}/` page (no login, public posts only)
//! Profiles are listed through `/api/v1/feed/user/`, which needs cookies too.
//! Cookies come from the shared jar (`--cookies` / `--cookies-from-browser`).

use super::Extractor;
use crate::{
    http::HttpContext,
    manifest::{Entry, MediaManifest, Resolved, Stream, StreamKind},
    util::{day, host_matches, truncate_chars},
    Error, Result,
};
use async_trait::async_trait;
use regex::Regex;
use reqwest::Client;
use serde_json::Value;
use std::sync::LazyLock;
use url::Url;

const SITE: &str = "instagram";
const HOME: &str = "https://www.instagram.com/";
const NO_MEDIA: &str = "there is nothing to download in this post";
const LOGIN_HELP: &str = "Instagram only shows this to logged-in people. Export cookies.txt from your browser and choose it in \
    Settings, or put it next to hyper-dl. If you already did, log in again and export it again";
const IG_APP_ID: &str = "936619743392459";

/// Script blocks that carry the page's data.
static DATA_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"<script\b[^>]+\bdata-sjs>(\{.+?\})</script>").unwrap());

pub struct Instagram;

enum Target {
    Post(String),
    Story(String),
    Profile(String),
}

fn parse_target(url: &str) -> Option<Target> {
    let u = Url::parse(url).ok()?;
    let segs: Vec<&str> = u.path_segments()?.filter(|s| !s.is_empty()).collect();
    if segs.first() == Some(&"stories") {
        return segs.get(2).filter(|s| s.chars().all(|c| c.is_ascii_digit())).map(|s| Target::Story(s.to_string()));
    }
    let post = |s: &&str| matches!(*s, "p" | "reel" | "reels" | "tv");
    if let Some(code) = segs.iter().position(post).and_then(|i| segs.get(i + 1)) {
        return Some(Target::Post(code.to_string()));
    }
    let name = segs.first().filter(|s| !post(s) && !matches!(**s, "explore" | "accounts" | "direct" | "share"))?;
    let fine = name.chars().all(|c| c.is_ascii_alphanumeric() || c == '.' || c == '_');
    fine.then(|| Target::Profile(name.to_string()))
}

/// Private posts have 28 extra characters after the actual code.
fn shortcode_to_id(code: &str) -> Option<u128> {
    let code = if code.len() > 28 { code.get(..code.len() - 28)? } else { code };
    const A: &str = "ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";
    let mut id: u128 = 0;
    for c in code.chars() {
        id = id.checked_mul(64)?.checked_add(A.find(c)? as u128)?;
    }
    Some(id)
}

/// Streams from a DASH manifest, which often has higher resolutions than `video_versions`.
/// A video without any sound is complete by itself, so it is marked as muxed.
fn dash_streams(xml: &str, silent: bool) -> Vec<Stream> {
    let Ok(doc) = roxmltree::Document::parse(xml) else { return Vec::new() };
    let mut out = Vec::new();
    for r in doc.descendants().filter(|n| n.tag_name().name() == "Representation") {
        let attr = |k: &str| r.attribute(k).or_else(|| r.parent().and_then(|p| p.attribute(k)));
        let number = |k: &str| attr(k).and_then(|v| v.parse::<u64>().ok());
        let Some(url) = r.children().find(|n| n.tag_name().name() == "BaseURL").and_then(|n| n.text()) else {
            continue;
        };
        let audio = attr("mimeType").is_some_and(|m| m.starts_with("audio/"));
        let (kind, ext) = match (audio, silent) {
            (true, _) => (StreamKind::Audio, "m4a"),
            (false, true) => (StreamKind::Muxed, "mp4"),
            (false, false) => (StreamKind::Video, "mp4"),
        };
        let mut s = Stream::new(url.trim(), kind, ext);
        s.bitrate = number("bandwidth").unwrap_or(0);
        s.filesize = number("FBContentLength");
        let codec = attr("codecs").map(String::from);
        if audio {
            s.acodec = codec;
        } else {
            s.width = number("width").map(|x| x as u32);
            s.height = number("height").map(|x| x as u32);
            s.vcodec = codec;
        }
        out.push(s);
    }
    out
}

fn streams(node: &Value) -> Vec<Stream> {
    let mut out = Vec::new();
    for v in node["video_versions"].as_array().into_iter().flatten() {
        let Some(u) = v["url"].as_str() else { continue };
        let mut s = Stream::new(u, StreamKind::Muxed, "mp4");
        s.width = v["width"].as_u64().map(|x| x as u32);
        s.height = v["height"].as_u64().map(|x| x as u32);
        s.bitrate = s.width.unwrap_or(0) as u64 * s.height.unwrap_or(0) as u64;
        out.push(s);
    }
    if let Some(xml) = node["video_dash_manifest"].as_str() {
        out.extend(dash_streams(xml, node["has_audio"].as_bool() == Some(false)));
    }
    if out.is_empty() {
        out.extend(photo(node));
    }
    out
}

/// Every size of a node's picture, largest first.
fn pictures(node: &Value) -> Vec<&Value> {
    let sizes = node["image_versions2"]["candidates"].as_array().into_iter().flatten();
    let mut sizes: Vec<&Value> = sizes.filter(|c| c["url"].is_string()).collect();
    sizes.sort_by_key(|c| std::cmp::Reverse(c["width"].as_u64()));
    sizes
}

/// The pictures worth showing: among the sizes are square cuts of the same picture, and very small ones.
fn covers(node: &Value) -> Vec<&Value> {
    let all = pictures(node);
    let shape = |c: &Value| Some(c["width"].as_f64()? / c["height"].as_f64().filter(|h| *h > 0.0)?);
    let Some(whole) = all.first().and_then(|c| shape(c)) else { return all };
    let good = |(i, c): &(usize, &Value)| {
        *i == 0 || (c["width"].as_u64() >= Some(320) && shape(c).is_some_and(|s| (s / whole - 1.0).abs() < 0.03))
    };
    all.into_iter().enumerate().filter(good).map(|(_, c)| c).collect()
}

fn photo(node: &Value) -> Option<Stream> {
    let best = *pictures(node).first()?;
    let url = best["url"].as_str()?;
    let path = url.split('?').next().unwrap_or("");
    let ext = ["webp", "png", "heic"].into_iter().find(|e| path.ends_with(e)).unwrap_or("jpg");
    let mut s = Stream::new(url, StreamKind::Image, ext);
    s.width = best["width"].as_u64().map(|x| x as u32);
    s.height = best["height"].as_u64().map(|x| x as u32);
    Some(s)
}

/// One manifest per video or photo in the post.
fn manifests(item: &Value, code: &str) -> Vec<MediaManifest> {
    let nodes = match item["carousel_media"].as_array() {
        Some(c) => c.iter().collect(),
        None => vec![item],
    };
    let found: Vec<(&Value, Vec<Stream>)> =
        nodes.into_iter().map(|n| (n, streams(n))).filter(|(_, s)| !s.is_empty()).collect();
    let many = found.len() > 1;
    let text = |v: &Value| v.as_str().filter(|s| !s.trim().is_empty()).map(String::from);
    let caption = text(&item["caption"]["text"]);
    let user = text(&item["user"]["username"]);
    let title = match (&caption, &user) {
        (Some(c), _) => truncate_chars(c.replace('\n', " ").trim(), 60),
        (None, Some(u)) => format!("{u} {code}"),
        (None, None) => format!("instagram {code}"),
    };
    let song = &item["clips_metadata"]["music_info"]["music_asset_info"];
    found
        .into_iter()
        .enumerate()
        .map(|(i, (node, streams))| {
            let id = if many { format!("{code}_{}", i + 1) } else { code.to_string() };
            let mut m = MediaManifest::new(SITE, id, title.clone());
            m.uploader = user.clone();
            m.streams = streams;
            m.covers = covers(node).iter().filter_map(|c| c["url"].as_str().map(String::from)).collect();
            m.meta.track = text(&song["title"]);
            m.meta.artist = text(&song["display_artist"]).filter(|_| m.meta.track.is_some());
            m.meta.description = caption.clone();
            m.meta.date = item["taken_at"].as_i64().map(day);
            m.meta.duration = node["video_duration"].as_f64();
            m.meta.likes = item["like_count"].as_u64();
            m.meta.views = item["play_count"].as_u64().or(item["view_count"].as_u64());
            m.meta.page = Some(format!("{HOME}p/{code}/"));
            m
        })
        .collect()
}

/// The first object stored under `key`, at any depth.
fn find<'a>(v: &'a Value, key: &str) -> Option<&'a Value> {
    match v {
        Value::Object(o) => o.get(key).filter(|x| x.is_object()).or_else(|| o.values().find_map(|x| find(x, key))),
        Value::Array(a) => a.iter().find_map(|x| find(x, key)),
        _ => None,
    }
}

fn parse_page(html: &str, code: &str) -> Result<Vec<MediaManifest>> {
    let media = DATA_RE
        .captures_iter(html)
        .filter(|c| c[1].contains("xig_polaris_media"))
        .filter_map(|c| serde_json::from_str::<Value>(&c[1]).ok())
        .find_map(|v| find(&v, "xig_polaris_media").cloned())
        .ok_or_else(|| Error::extract(SITE, "the page has no post data"))?;
    let item = &media["if_not_gated_logged_out"];
    if !item.is_object() {
        return Err(Error::extract(SITE, "only visible after login"));
    }
    Some(manifests(item, code)).filter(|m| !m.is_empty()).ok_or_else(|| Error::extract(SITE, NO_MEDIA))
}

async fn api(client: &Client, path: &str) -> Result<Value> {
    let resp = client
        .get(format!("{HOME}api/v1/{path}"))
        .header("x-ig-app-id", IG_APP_ID)
        .header("x-requested-with", "XMLHttpRequest")
        .header("Referer", HOME)
        .send()
        .await?
        .error_for_status()?;
    if resp.url().path().starts_with("/accounts/login") {
        return Err(Error::extract(SITE, "the login in cookies.txt has expired"));
    }
    Ok(resp.json().await?)
}

async fn from_api(client: &Client, media_id: &str, code: &str) -> Result<Vec<MediaManifest>> {
    let v = api(client, &format!("media/{media_id}/info/")).await?;
    let item = v["items"].get(0).ok_or_else(|| Error::extract(SITE, "API response has no post"))?;
    Some(manifests(item, code)).filter(|m| !m.is_empty()).ok_or_else(|| Error::extract(SITE, NO_MEDIA))
}

async fn profile(client: &Client, name: &str) -> Result<Resolved> {
    let user = api(client, &format!("users/web_profile_info/?username={name}")).await?;
    let id = user["data"]["user"]["id"].as_str().ok_or_else(|| Error::extract(SITE, "no such profile"))?;
    let mut entries = Vec::new();
    let mut after = String::new();
    loop {
        let page = api(client, &format!("feed/user/{id}/?count=33{after}")).await?;
        for item in page["items"].as_array().into_iter().flatten() {
            let Some(code) = item["code"].as_str() else { continue };
            let url = format!("{HOME}p/{code}/");
            entries.extend(manifests(item, code).into_iter().map(|m| Entry::ready(&url, m)));
        }
        match page["next_max_id"].as_str() {
            Some(next) if page["more_available"].as_bool() == Some(true) => after = format!("&max_id={next}"),
            _ => break,
        }
    }
    if entries.is_empty() {
        return Err(Error::extract(SITE, "this profile has no posts you can see"));
    }
    Ok(Resolved { title: name.into(), uploader: Some(name.into()), list: true, entries })
}

async fn from_page(client: &Client, code: &str) -> Result<Vec<MediaManifest>> {
    // Without the headers of a normal page visit, Instagram leaves the post out of the page.
    let resp = client
        .get(format!("https://www.instagram.com/p/{code}/"))
        .header("Accept", "text/html,application/xhtml+xml")
        .header("Accept-Language", "en-US,en;q=0.5")
        .header("Sec-Fetch-Mode", "navigate")
        .send()
        .await?
        .error_for_status()?;
    if resp.url().path() == "/" || resp.url().path().starts_with("/accounts/login") {
        return Err(Error::extract(SITE, "redirected to the login page (private post, or too many requests)"));
    }
    parse_page(&resp.text().await?, code)
}

#[async_trait]
impl Extractor for Instagram {
    fn name(&self) -> &'static str {
        SITE
    }

    fn can_handle(&self, url: &str) -> bool {
        host_matches(url, &["instagram.com", "instagr.am"])
    }

    async fn extract(&self, http: &HttpContext, url: &str) -> Result<Resolved> {
        let client = &http.client;
        // "Share" links only redirect to the real one.
        let real = if url.contains("instagram.com/share/") { client.get(url).send().await?.url().to_string() } else { url.into() };
        let target = parse_target(&real).ok_or_else(|| Error::extract(SITE, "this is not a post, reel, story or profile link"))?;
        let logged_in = http.has_cookie(HOME, "sessionid");
        let (code, media_id, is_post) = match &target {
            Target::Post(c) => (c.clone(), shortcode_to_id(c), true),
            _ if !logged_in => return Err(Error::NeedsLogin { site: SITE, msg: LOGIN_HELP.into() }),
            Target::Story(id) => (id.clone(), id.parse().ok(), false),
            Target::Profile(name) => return profile(client, name).await,
        };

        let mut errs: Vec<String> = Vec::new();
        // Without a login the API refuses everything, so do not spend time on asking.
        if let Some(mid) = media_id.filter(|_| logged_in) {
            match from_api(client, &mid.to_string(), &code).await {
                Ok(m) => return Ok(Resolved::media(url, m)),
                Err(e) => errs.push(format!("api: {e}")),
            }
        }
        if is_post {
            match from_page(client, &code).await {
                Ok(m) => return Ok(Resolved::media(url, m)),
                Err(e) => errs.push(format!("page: {e}")),
            }
        }
        if errs.iter().any(|e| e.ends_with(NO_MEDIA)) {
            return Err(Error::extract(SITE, NO_MEDIA));
        }
        Err(Error::NeedsLogin { site: SITE, msg: format!("{LOGIN_HELP}\n      details: {}", errs.join("; ")) })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Selection;
    use serde_json::json;

    const DASH: &str = r#"<?xml version="1.0"?><MPD xmlns="urn:mpeg:dash:schema:mpd:2011"><Period>
        <AdaptationSet><Representation mimeType="video/mp4" codecs="avc1" width="720" height="1280" bandwidth="300"
          FBContentLength="99"><BaseURL>https://v/hd.mp4?a=1&amp;b=2</BaseURL></Representation></AdaptationSet>
        <AdaptationSet mimeType="audio/mp4"><Representation codecs="mp4a" bandwidth="60">
          <BaseURL>https://v/a.mp4</BaseURL></Representation></AdaptationSet></Period></MPD>"#;

    fn video(name: &str) -> Value {
        json!({"video_versions": [{"url": format!("https://v/{name}.mp4")}]})
    }

    fn page(media: Value) -> String {
        let data = json!({"require": [["x", {"__bbox": {"result": {"data": {"xig_polaris_media": media}}}}]]});
        format!(r#"<script type="application/json" data-sjs>{{"a":1}}</script><script data-sjs>{data}</script>"#)
    }

    #[test]
    fn covers_are_whole_and_not_tiny() {
        let size = |w: u32, h: u32| json!({"url": format!("{w}x{h}"), "width": w, "height": h});
        let node = json!({"image_versions2": {"candidates": [size(150, 150), size(480, 480), size(320, 569), size(720, 1280), size(240, 427)]}});
        let urls: Vec<_> = covers(&node).iter().map(|c| c["url"].as_str().unwrap()).collect();
        assert_eq!(urls, ["720x1280", "320x569"]);
        let small = json!({"image_versions2": {"candidates": [size(150, 150)]}});
        assert_eq!(covers(&small).len(), 1);
    }

    #[test]
    fn public_page_is_read_without_login() {
        let mut post = video("one");
        post["caption"] = json!({"text": "hello\nworld"});
        let m = parse_page(&page(json!({"if_not_gated_logged_out": post})), "C").unwrap();
        assert_eq!((m.len(), m[0].id.as_str(), m[0].title.as_str()), (1, "C", "hello world"));
        assert_eq!(m[0].streams[0].url, "https://v/one.mp4");
    }

    #[test]
    fn every_video_and_photo_of_a_post_is_found() {
        let photo = json!({"image_versions2": {"candidates": [
            {"url": "https://i/s.jpg?x", "width": 100}, {"url": "https://i/l.jpg?x", "width": 900}]}});
        let m = manifests(&json!({"carousel_media": [video("a"), photo, video("b")]}), "C");
        assert_eq!(m.iter().map(|m| m.id.as_str()).collect::<Vec<_>>(), ["C_1", "C_2", "C_3"]);
        assert_eq!(m[2].streams[0].url, "https://v/b.mp4");
        match m[1].select(false, Some(720)).unwrap() {
            Selection::Single(s) => assert_eq!((s.url.as_str(), s.ext.as_str()), ("https://i/l.jpg?x", "jpg")),
            Selection::Merge { .. } => panic!("expected one photo"),
        }
        assert!(m[1].select(true, None).is_err());
    }

    #[test]
    fn links_are_told_apart() {
        let kind = |u: &str| match parse_target(u) {
            Some(Target::Post(c)) => format!("post {c}"),
            Some(Target::Story(c)) => format!("story {c}"),
            Some(Target::Profile(c)) => format!("profile {c}"),
            None => "none".into(),
        };
        assert_eq!(kind("https://www.instagram.com/some.one/reel/ABC/?x=1"), "post ABC");
        assert_eq!(kind("https://www.instagram.com/stories/some.one/123/"), "story 123");
        assert_eq!(kind("https://www.instagram.com/some.one/reels/"), "profile some.one");
        assert_eq!(kind("https://www.instagram.com/explore/"), "none");
    }

    #[test]
    fn best_dash_quality_is_merged_with_its_audio() {
        let mut v = video("low");
        v["video_dash_manifest"] = json!(DASH);
        let m = manifests(&v, "C").remove(0);
        match m.select(false, None).unwrap() {
            Selection::Merge { video, audio } => {
                assert_eq!((video.url.as_str(), video.height, video.filesize), ("https://v/hd.mp4?a=1&b=2", Some(1280), Some(99)));
                assert_eq!(audio.url, "https://v/a.mp4");
            }
            Selection::Single(_) => panic!("expected video + audio"),
        }
    }

    #[test]
    fn silent_dash_video_needs_no_merge() {
        let mut v = video("low");
        v["has_audio"] = json!(false);
        v["video_dash_manifest"] = json!(DASH.replace("audio/mp4", "video/mp4"));
        let m = manifests(&v, "C").remove(0);
        assert!(matches!(m.select(false, None).unwrap(), Selection::Single(s) if s.height == Some(1280)));
    }

    #[test]
    fn errors_say_why() {
        let err = |media| parse_page(&page(media), "C").unwrap_err().to_string();
        assert!(err(json!({"if_not_gated_logged_out": null})).contains("login"));
        assert!(err(json!({"if_not_gated_logged_out": {"image_versions2": {}}})).ends_with(NO_MEDIA));
    }

    #[test]
    fn private_codes_lose_their_suffix() {
        assert_eq!(shortcode_to_id("Chunk8-jurw"), Some(2913440072144448240));
        assert_eq!(shortcode_to_id(&format!("Chunk8-jurw{}", "x".repeat(28))), Some(2913440072144448240));
    }
}
