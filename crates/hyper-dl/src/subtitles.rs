//! Subtitles that a site links to directly, saved as .srt.

use crate::{
    language::{base, wanted},
    manifest::Subtitle,
    Error, MediaManifest, Result,
};
use futures::{stream, StreamExt};
use reqwest::Client;
use std::{
    path::{Path, PathBuf},
    time::Duration,
};

/// The tracks a list like "en,ur" or "all" asks for, one for each language. Written ones win over
/// generated ones, and "all" does not mean the generated ones if there are any others.
pub fn choose<'a>(all: &'a [Subtitle], list: &str) -> Vec<&'a Subtitle> {
    let mut fits: Vec<&Subtitle> = all.iter().filter(|s| wanted(list, &s.language)).collect();
    fits.sort_by_key(|s| s.generated);
    if list.trim().eq_ignore_ascii_case("all") && fits.first().is_some_and(|s| !s.generated) {
        fits.retain(|s| !s.generated);
    }
    let mut seen = std::collections::HashSet::new();
    fits.retain(|s| seen.insert(base(&s.language)));
    fits
}

/// The chosen tracks as SubRip text, with their languages. `None` for one that could not be loaded.
pub async fn load(client: &Client, m: &MediaManifest, list: &str) -> Vec<(String, Option<String>)> {
    let get = |s: Subtitle| async move {
        // YouTube leaves some of these requests without an answer, and answers the same one a moment later.
        for wait in [0, 300, 900, 2000] {
            tokio::time::sleep(Duration::from_millis(wait)).await;
            let Ok(resp) = client.get(&s.url).send().await else { continue };
            let Ok(text) = (match resp.error_for_status() { Ok(r) => r.text().await, Err(e) => Err(e) }) else { continue };
            let text = srt(&text);
            if !text.is_empty() {
                return (s.language, Some(text));
            }
        }
        (s.language, None)
    };
    let chosen: Vec<Subtitle> = choose(&m.subtitles, list).into_iter().cloned().collect();
    stream::iter(chosen).map(get).buffered(4).collect().await
}

/// Save the wanted languages as `stem`.<language>.srt and return the first file.
pub async fn save(client: &Client, m: &MediaManifest, list: &str, stem: &Path) -> Result<PathBuf> {
    let mut first = None;
    let loaded = load(client, m, list).await;
    let tried = !loaded.is_empty();
    for (language, text) in loaded {
        let Some(text) = text else { continue };
        let file = crate::util::suffixed(stem, &format!(".{language}.srt"));
        tokio::fs::write(&file, text).await?;
        first.get_or_insert(file);
    }
    first.ok_or_else(|| {
        if tried {
            return Error::extract(m.site, "the subtitles did not load. Try again in a moment");
        }
        let mut have: Vec<&str> = m.subtitles.iter().map(|s| s.language.as_str()).collect();
        have.dedup();
        Error::NoMedia { site: m.site, msg: format!("no subtitles in \"{list}\". This video has: {}", have.join(", ")) }
    })
}

/// WebVTT to SubRip.
fn srt(vtt: &str) -> String {
    let mut out = String::new();
    let mut n = 0;
    let mut last = String::new();
    let vtt = vtt.replace("\r\n", "\n");
    for block in vtt.split("\n\n") {
        let mut lines = block.lines().skip_while(|l| !l.contains(" --> "));
        let Some((from, rest)) = lines.next().and_then(|l| l.split_once(" --> ")) else { continue };
        let to = rest.split_whitespace().next().unwrap_or("");
        let text = lines.map(clean).filter(|l| !l.trim().is_empty()).collect::<Vec<_>>().join("\n");
        // Generated ones repeat each line while the next one rolls in.
        if text.is_empty() || text == last {
            continue;
        }
        n += 1;
        out += &format!("{n}\n{} --> {}\n{text}\n\n", time(from), time(to));
        last = text;
    }
    out
}

/// "01:02.500" to "00:01:02,500".
fn time(t: &str) -> String {
    let t = t.trim().replace('.', ",");
    if t.matches(':').count() == 1 { format!("00:{t}") } else { t }
}

/// Without the tags that time single words.
fn clean(line: &str) -> String {
    let mut out = String::new();
    let mut tag = false;
    for c in line.chars() {
        match c {
            '<' => tag = true,
            '>' if tag => tag = false,
            c if !tag => out.push(c),
            _ => {}
        }
    }
    out.replace("&amp;", "&").replace("&lt;", "<").replace("&gt;", ">").replace("&nbsp;", " ")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn vtt_becomes_srt() {
        let vtt = "WEBVTT\nKind: captions\n\n00:01.200 --> 00:03.360 position:63%\nAll <c>right</c> &amp; so\nhere\n\n01:00:05.000 --> 01:00:07.000\nAll right & so\nhere\n\n01:00:08.000 --> 01:00:09.000\nnew\n";
        assert_eq!(srt(vtt), "1\n00:00:01,200 --> 00:00:03,360\nAll right & so\nhere\n\n2\n01:00:08,000 --> 01:00:09,000\nnew\n\n");
    }

    #[test]
    fn languages_are_matched_sensibly() {
        let s = |language: &str, generated| Subtitle { language: language.into(), generated, url: format!("{language}{generated}") };
        let all = [s("en", true), s("en-GB", false), s("de-DE", false), s("ja", true)];
        let urls = |l: &str| choose(&all, l).iter().map(|s| s.url.as_str()).collect::<Vec<_>>();
        assert_eq!(urls("en"), ["en-GBfalse"]);
        assert_eq!(urls("de,ja"), ["de-DEfalse", "jatrue"]);
        assert_eq!(urls("all"), ["en-GBfalse", "de-DEfalse"]);
        assert!(urls("ur").is_empty() && urls("").is_empty());
    }
}
