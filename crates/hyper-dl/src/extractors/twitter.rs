//! X / Twitter: the data behind embedded posts, which takes one request. Posts that it leaves out go through an anonymous guest token + `TweetResultByRestId` GraphQL, picking the highest-bitrate MP4.
//!
//! GraphQL query ids rotate. Override with HYPERDL_X_QUERY_ID if the default stops working.

use super::Extractor;
use crate::{
    http::HttpContext,
    manifest::{MediaManifest, Resolved, Stream, StreamKind},
    util::{host_matches, truncate_chars},
    Error, Result,
};
use async_trait::async_trait;
use regex::Regex;
use serde_json::{json, Value};
use std::{
    sync::{LazyLock, Mutex},
    time::{Duration, Instant},
};

const SITE: &str = "x";
/// The public web-app bearer token (same one x.com's own JS ships).
const BEARER: &str = "Bearer AAAAAAAAAAAAAAAAAAAAANRILgAAAAAAnNwIzUejRCOuH5E6I8xnZz4puTs%3D1Zv7ttfk8LF81IUq16cHjhLTvJu4FA33AGWWjCpTnA";
const DEFAULT_QUERY_ID: &str = "2ICDjqPd81tulZcYrtpTuQ";

static STATUS_RE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"/status(?:es)?/(\d+)").unwrap());
static VIDEO_RE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"/status(?:es)?/\d+/video/(\d+)").unwrap());
static RES_RE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"/(\d{2,5})x(\d{2,5})/").unwrap());

pub struct Twitter;

fn features() -> Value {
    json!({
        "creator_subscriptions_tweet_preview_api_enabled": true,
        "premium_content_api_read_enabled": false,
        "communities_web_enable_tweet_community_results_fetch": true,
        "c9s_tweet_anatomy_moderator_badge_enabled": true,
        "responsive_web_grok_analyze_button_fetch_trends_enabled": false,
        "responsive_web_grok_analyze_post_followups_enabled": false,
        "responsive_web_grok_share_attachment_enabled": true,
        "articles_preview_enabled": true,
        "responsive_web_edit_tweet_api_enabled": true,
        "graphql_is_translatable_rweb_tweet_is_translatable_enabled": true,
        "view_counts_everywhere_api_enabled": true,
        "longform_notetweets_consumption_enabled": true,
        "responsive_web_twitter_article_tweet_consumption_enabled": true,
        "tweet_awards_web_tipping_enabled": false,
        "creator_subscriptions_quote_tweet_preview_enabled": false,
        "freedom_of_speech_not_reach_fetch_enabled": true,
        "standardized_nudges_misinfo": true,
        "tweet_with_visibility_results_prefer_gql_limited_actions_policy_enabled": true,
        "rweb_video_timestamps_enabled": true,
        "longform_notetweets_rich_text_read_enabled": true,
        "longform_notetweets_inline_media_enabled": true,
        "responsive_web_graphql_exclude_directive_enabled": true,
        "verified_phone_label_enabled": false,
        "responsive_web_graphql_skip_user_profile_image_extensions_enabled": false,
        "responsive_web_graphql_timeline_navigation_enabled": true,
        "responsive_web_enhance_cards_enabled": false,
    })
}

/// The 1-based N of a `/status/ID/video/N` link.
fn video_index(url: &str) -> Option<usize> {
    VIDEO_RE.captures(url).and_then(|c| c[1].parse().ok())
}

/// The post itself, without the wrapper X adds to posts with limited visibility.
fn unwrap_post(result: &Value) -> &Value {
    if result["__typename"] == "TweetWithVisibilityResults" { &result["tweet"] } else { result }
}

/// Media attached to the post, or else shown in its card (ads and the like).
fn media_of(post: &Value) -> Vec<Value> {
    if let Some(m) = post["legacy"]["extended_entities"]["media"].as_array() {
        return m.clone();
    }
    post["card"]["legacy"]["binding_values"]
        .as_array()
        .into_iter()
        .flatten()
        .find(|b| b["key"] == "unified_card")
        .and_then(|b| b["value"]["string_value"].as_str())
        .and_then(|s| serde_json::from_str::<Value>(s).ok())
        .and_then(|card| card["media_entities"].as_object().map(|m| m.values().cloned().collect()))
        .unwrap_or_default()
}

fn mp4_streams(media: &Value) -> Vec<Stream> {
    let mut streams = Vec::new();
    for var in media["video_info"]["variants"].as_array().into_iter().flatten() {
        if var["content_type"] != "video/mp4" {
            continue;
        }
        let Some(u) = var["url"].as_str() else { continue };
        let mut s = Stream::new(u, StreamKind::Muxed, "mp4");
        s.bitrate = var["bitrate"].as_u64().unwrap_or(0);
        if let Some(c) = RES_RE.captures(u) {
            s.width = c[1].parse().ok();
            s.height = c[2].parse().ok();
        }
        streams.push(s);
    }
    streams
}

/// `index` is the link's `/video/N`, which counts every attachment, photos included.
fn pick_video(post: &Value, index: Option<usize>) -> Option<Vec<Stream>> {
    let media = media_of(post);
    index
        .and_then(|n| media.get(n.checked_sub(1)?))
        .into_iter()
        .chain(&media)
        .map(mp4_streams)
        .find(|s| !s.is_empty())
}

fn parse_tweet(v: &Value, id: &str, index: Option<usize>) -> Result<MediaManifest> {
    let result = &v["data"]["tweetResult"]["result"];
    if result.is_null() {
        return Err(Error::extract(SITE, "tweet not found (deleted, protected, or login required)"));
    }
    if result["__typename"] == "TweetUnavailable" {
        let reason = result["reason"].as_str().unwrap_or("no reason given");
        return Err(Error::extract(SITE, format!("post is unavailable: {reason}")));
    }
    let post = unwrap_post(result);
    let quoted = unwrap_post(&post["quoted_status_result"]["result"]);
    let Some(streams) = pick_video(post, index).or_else(|| pick_video(quoted, None)) else {
        let links: Vec<&str> = post["legacy"]["entities"]["urls"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|u| u["expanded_url"].as_str())
            .collect();
        let hint = if links.is_empty() { String::new() } else { format!(" (it links to {})", links.join(", ")) };
        return Err(Error::NoMedia { site: SITE, msg: format!("post has no video attached{hint}") });
    };

    let user = &post["core"]["user_results"]["result"];
    let uploader = user["core"]["screen_name"]
        .as_str()
        .or_else(|| user["legacy"]["screen_name"].as_str())
        .map(String::from);
    let text = post["legacy"]["full_text"].as_str().unwrap_or("").replace('\n', " ");
    let title = if text.trim().is_empty() { format!("tweet {id}") } else { truncate_chars(text.trim(), 80) };

    let mut m = MediaManifest::new(SITE, id, title);
    m.meta.page = Some(format!("https://x.com/{}/status/{id}", uploader.as_deref().unwrap_or("i")));
    m.meta.description = post["legacy"]["full_text"].as_str().map(String::from);
    m.meta.likes = post["legacy"]["favorite_count"].as_u64();
    m.covers = media_of(post).iter().chain(&media_of(quoted)).find_map(|x| x["media_url_https"].as_str().map(String::from)).into_iter().collect();
    m.uploader = uploader;
    m.streams = streams;
    Ok(m)
}

async fn from_embed(client: &reqwest::Client, id: &str, index: Option<usize>) -> Result<MediaManifest> {
    let url = format!("https://cdn.syndication.twimg.com/tweet-result?id={id}&token=a&lang=en");
    parse_embed(&client.get(url).send().await?.error_for_status()?.json().await?, id, index)
}

fn parse_embed(v: &Value, id: &str, index: Option<usize>) -> Result<MediaManifest> {
    if v["__typename"] != "Tweet" {
        return Err(Error::extract(SITE, "not available as an embed"));
    }
    let find = |post: &Value, index: Option<usize>| -> Option<(Vec<Stream>, Option<String>)> {
        let media = post["mediaDetails"].as_array()?;
        let wanted = index.and_then(|n| media.get(n.checked_sub(1)?));
        wanted.into_iter().chain(media).find_map(|m| {
            Some((mp4_streams(m), m["media_url_https"].as_str().map(String::from))).filter(|(s, _)| !s.is_empty())
        })
    };
    let Some((streams, cover)) = find(v, index).or_else(|| find(&v["quoted_tweet"], None)) else {
        // A card can hold a video that is not listed here.
        return Err(if v["card"].is_object() {
            Error::extract(SITE, "the card has to be looked up")
        } else {
            Error::NoMedia { site: SITE, msg: "post has no video attached".into() }
        });
    };
    let text = v["text"].as_str().unwrap_or("");
    let words = text.split_whitespace().filter(|w| !w.starts_with("https://t.co/")).collect::<Vec<_>>().join(" ");
    let title = if words.is_empty() { format!("tweet {id}") } else { truncate_chars(&words, 80) };
    let mut m = MediaManifest::new(SITE, id, title);
    m.uploader = v["user"]["screen_name"].as_str().map(String::from);
    m.streams = streams;
    m.covers = cover.into_iter().collect();
    m.meta.description = Some(text.to_string());
    m.meta.date = v["created_at"].as_str().and_then(|d| d.get(..10)).map(String::from);
    m.meta.likes = v["favorite_count"].as_u64();
    m.meta.page = Some(format!("https://x.com/{}/status/{id}", m.uploader.as_deref().unwrap_or("i")));
    Ok(m)
}

async fn guest_token(client: &reqwest::Client) -> Result<String> {
    static CACHE: Mutex<Option<(Instant, String)>> = Mutex::new(None);
    if let Some((at, t)) = &*CACHE.lock().unwrap() {
        if at.elapsed() < Duration::from_secs(3600) {
            return Ok(t.clone());
        }
    }
    let v: Value = client
        .post("https://api.x.com/1.1/guest/activate.json")
        .header("Authorization", BEARER)
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?;
    let t = v["guest_token"].as_str().ok_or_else(|| Error::extract(SITE, "guest token request returned no token"))?.to_string();
    *CACHE.lock().unwrap() = Some((Instant::now(), t.clone()));
    Ok(t)
}

#[async_trait]
impl Extractor for Twitter {
    fn name(&self) -> &'static str {
        SITE
    }

    fn can_handle(&self, url: &str) -> bool {
        host_matches(url, &["x.com", "twitter.com", "fxtwitter.com", "vxtwitter.com"]) && STATUS_RE.is_match(url)
    }

    async fn extract(&self, http: &HttpContext, url: &str) -> Result<Resolved> {
        let client = &http.client;
        let id = STATUS_RE
            .captures(url)
            .map(|c| c[1].to_string())
            .ok_or_else(|| Error::extract(SITE, "no status id in URL"))?;

        match from_embed(client, &id, video_index(url)).await {
            Ok(m) => return Ok(Resolved::media(url, vec![m])),
            Err(e @ Error::NoMedia { .. }) => return Err(e),
            Err(_) => {}
        }
        let guest = guest_token(client).await?;

        let qid = std::env::var("HYPERDL_X_QUERY_ID").unwrap_or_else(|_| DEFAULT_QUERY_ID.into());
        let variables = json!({"tweetId": id, "withCommunity": false, "includePromotedContent": false, "withVoice": false});
        let toggles = json!({"withArticleRichContentState": true, "withArticlePlainText": false, "withGrokAnalyze": false, "withDisallowedReplyControls": false});

        let resp = client
            .get(format!("https://x.com/i/api/graphql/{qid}/TweetResultByRestId"))
            .header("Authorization", BEARER)
            .header("x-guest-token", guest)
            .header("x-twitter-active-user", "yes")
            .header("x-twitter-client-language", "en")
            .query(&[
                ("variables", variables.to_string()),
                ("features", features().to_string()),
                ("fieldToggles", toggles.to_string()),
            ])
            .send()
            .await?;
        if !resp.status().is_success() {
            return Err(Error::extract(
                SITE,
                format!("GraphQL returned HTTP {} (query id may be stale; set HYPERDL_X_QUERY_ID)", resp.status()),
            ));
        }
        let v: Value = resp.json().await?;

        Ok(Resolved::media(url, vec![parse_tweet(&v, &id, video_index(url))?]))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn video(name: &str) -> Value {
        json!({"type": "video", "video_info": {"variants": [
            {"content_type": "application/x-mpegURL", "url": "https://v/x.m3u8"},
            {"content_type": "video/mp4", "bitrate": 832000, "url": format!("https://v/vid/640x360/{name}.mp4")},
        ]}})
    }

    fn post(media: Value) -> Value {
        json!({"__typename": "Tweet", "legacy": {"full_text": "hi", "extended_entities": {"media": media}}})
    }

    fn parse(result: Value, index: Option<usize>) -> Result<MediaManifest> {
        parse_tweet(&json!({"data": {"tweetResult": {"result": result}}}), "1", index)
    }

    fn url(m: Result<MediaManifest>) -> String {
        m.unwrap().streams[0].url.clone()
    }

    #[test]
    fn attached_video_wins_over_the_quoted_one() {
        let mut p = post(json!([video("own")]));
        p["quoted_status_result"] = json!({"result": post(json!([video("quoted")]))});
        let m = parse(p, None).unwrap();
        assert_eq!(m.streams.len(), 1);
        assert_eq!(m.streams[0].height, Some(360));
        assert!(m.streams[0].url.ends_with("own.mp4"));
    }

    #[test]
    fn quoted_video_is_used_when_the_post_has_none() {
        let mut p = json!({"__typename": "Tweet", "legacy": {"full_text": "look"}});
        p["quoted_status_result"] = json!({"result": {
            "__typename": "TweetWithVisibilityResults", "tweet": post(json!([video("quoted")]))
        }});
        assert!(url(parse(p, None)).ends_with("quoted.mp4"));
    }

    #[test]
    fn card_video_is_used() {
        let card = json!({"media_entities": {"1_2": video("card")}}).to_string();
        let p = json!({"__typename": "Tweet", "legacy": {"full_text": "ad"}, "card": {"legacy": {"binding_values": [
            {"key": "unified_card", "value": {"string_value": card}}
        ]}}});
        assert!(url(parse(p, None)).ends_with("card.mp4"));
    }

    #[test]
    fn link_can_choose_the_video() {
        assert_eq!(video_index("https://x.com/a/status/1/video/3?s=20"), Some(3));
        assert_eq!(video_index("https://x.com/a/status/1"), None);
        let p = post(json!([video("first"), {"type": "photo"}, video("third")]));
        assert!(url(parse(p.clone(), Some(3))).ends_with("third.mp4"));
        assert!(url(parse(p.clone(), None)).ends_with("first.mp4"));
        assert!(url(parse(p, Some(9))).ends_with("first.mp4"));
    }

    #[test]
    fn embedded_posts_have_everything_in_one_reply() {
        let mut v = json!({"__typename": "Tweet", "text": "Hi there https://t.co/x", "created_at": "2023-12-07T18:09:33.000Z",
            "user": {"screen_name": "ann"}, "mediaDetails": [{"type": "photo"}, video("v")]});
        let m = parse_embed(&v, "1", None).unwrap();
        assert_eq!((m.title.as_str(), m.uploader.as_deref(), m.meta.date.as_deref()), ("Hi there", Some("ann"), Some("2023-12-07")));
        assert!(m.streams[0].url.ends_with("v.mp4"));
        v["mediaDetails"] = json!([{"type": "photo"}]);
        assert!(matches!(parse_embed(&v, "1", None), Err(Error::NoMedia { .. })));
    }

    #[test]
    fn errors_say_why() {
        let e = parse(json!({"__typename": "TweetUnavailable", "reason": "Suspended"}), None).unwrap_err();
        assert_eq!(e.to_string(), "[x] post is unavailable: Suspended");
        let p = json!({"__typename": "Tweet", "legacy": {
            "full_text": "v", "entities": {"urls": [{"expanded_url": "https://vine.co/v/1"}]}
        }});
        assert_eq!(parse(p, None).unwrap_err().to_string(), "[x] post has no video attached (it links to https://vine.co/v/1)");
        assert!(parse(Value::Null, None).unwrap_err().to_string().contains("not found"));
    }
}
