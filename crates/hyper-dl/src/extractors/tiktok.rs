//! TikTok: parse the hydration JSON (`__UNIVERSAL_DATA_FOR_REHYDRATION__`, or legacy `SIGI_STATE`)
//! from the page and use the playback URLs, which are the watermark-free renditions.
//! The CDN wants the cookies set by the page request; they live in the shared jar.

use super::Extractor;
use crate::{
    http::{HttpContext, DESKTOP_UA},
    manifest::{MediaManifest, Resolved, Stream, StreamKind},
    util::{day, host_matches, script_json, truncate_chars},
    Error, Result,
};
use async_trait::async_trait;
use serde_json::Value;

const SITE: &str = "tiktok";

pub struct TikTok;

fn stream(url: &str, w: Option<u64>, h: Option<u64>, bitrate: u64) -> Stream {
    let mut s = Stream::new(url, StreamKind::Muxed, "mp4");
    s.width = w.map(|x| x as u32);
    s.height = h.map(|x| x as u32);
    s.bitrate = bitrate;
    s.headers = vec![("Referer".into(), "https://www.tiktok.com/".into()), ("User-Agent".into(), DESKTOP_UA.into())];
    s
}

#[async_trait]
impl Extractor for TikTok {
    fn name(&self) -> &'static str {
        SITE
    }

    fn can_handle(&self, url: &str) -> bool {
        host_matches(url, &["tiktok.com"])
    }

    async fn extract(&self, http: &HttpContext, url: &str) -> Result<Resolved> {
        let client = &http.client;
        let resp = client.get(url).header("Referer", "https://www.tiktok.com/").send().await?;
        if !resp.status().is_success() {
            return Err(Error::Status { status: resp.status().as_u16(), url: url.into() });
        }
        let html = resp.text().await?;

        let (item, status_msg) = if let Some(v) = script_json(&html, "__UNIVERSAL_DATA_FOR_REHYDRATION__") {
            let d = &v["__DEFAULT_SCOPE__"]["webapp.video-detail"];
            (d["itemInfo"]["itemStruct"].clone(), d["statusMsg"].as_str().map(String::from))
        } else if let Some(v) = script_json(&html, "SIGI_STATE") {
            let first = v["ItemModule"].as_object().and_then(|m| m.values().next()).cloned().unwrap_or(Value::Null);
            (first, None)
        } else {
            return Err(Error::extract(SITE, "TikTok sent a bot check instead of the video page; log in with your browser and pass --cookies cookies.txt or --cookies-from-browser firefox"));
        };
        if item.is_null() {
            return Err(Error::extract(SITE, format!("video unavailable: {}", status_msg.unwrap_or_default())));
        }

        let video = &item["video"];
        let (w, h) = (video["width"].as_u64(), video["height"].as_u64());
        let mut streams = Vec::new();
        for b in video["bitrateInfo"].as_array().into_iter().flatten() {
            if let Some(u) = b["PlayAddr"]["UrlList"][0].as_str() {
                streams.push(stream(u, b["PlayAddr"]["Width"].as_u64().or(w), b["PlayAddr"]["Height"].as_u64().or(h), b["Bitrate"].as_u64().unwrap_or(0)));
            }
        }
        if let Some(u) = video["playAddr"].as_str().filter(|u| !u.is_empty()) {
            streams.push(stream(u, w, h, 0));
        }
        if streams.is_empty() {
            return Err(Error::NoStreams(SITE));
        }

        let id = item["id"].as_str().unwrap_or("tiktok").to_string();
        let desc = item["desc"].as_str().unwrap_or("").replace('\n', " ");
        let title = if desc.trim().is_empty() { format!("tiktok {id}") } else { truncate_chars(desc.trim(), 80) };
        let mut m = MediaManifest::new(SITE, id, title);
        m.uploader = item["author"]["uniqueId"].as_str().map(String::from);
        m.streams = streams;
        m.covers = ["originCover", "cover"].iter().filter_map(|k| video[*k].as_str().map(String::from)).collect();
        m.meta.description = item["desc"].as_str().map(String::from);
        m.meta.duration = video["duration"].as_f64();
        m.meta.date = item["createTime"].as_str().and_then(|t| t.parse().ok()).or(item["createTime"].as_i64()).map(day);
        m.meta.likes = item["stats"]["diggCount"].as_u64();
        m.meta.views = item["stats"]["playCount"].as_u64();
        m.meta.page = Some(url.split('?').next().unwrap_or(url).into());
        Ok(Resolved::media(url, vec![m]))
    }
}
