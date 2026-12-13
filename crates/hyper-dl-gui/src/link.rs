//! Finds the link under the mouse pointer through UI Automation, the interface screen readers use. It
//! needs no browser extension.

use crate::win;
use hyper_dl::extractors::web::is_file;
use windows::{
    core::{Interface, BSTR},
    Win32::{
        Foundation::{POINT, RECT},
        System::Com::{CoCreateInstance, CoInitializeEx, CLSCTX_INPROC_SERVER, COINIT_MULTITHREADED},
        UI::Accessibility::*,
    },
};

/// How sure we are, from the address alone, that there is a video behind a link.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Odds {
    Sure,
    /// Worth a look at the page.
    Maybe,
    No,
}

pub fn odds(url: &str) -> Odds {
    let Ok(u) = url::Url::parse(url) else { return Odds::No };
    let Some(host) = u.host_str().filter(|_| u.scheme().starts_with("http")) else { return Odds::No };
    let host = host.trim_start_matches("www.").trim_start_matches("m.").trim_start_matches("old.");
    let seg: Vec<&str> = u.path_segments().map(|s| s.filter(|s| !s.is_empty()).collect()).unwrap_or_default();
    let at = |i: usize| seg.get(i).copied().unwrap_or("");
    let after = |names: &[&str]| seg.iter().position(|s| names.contains(s)).is_some_and(|i| i + 1 < seg.len());
    let has = |k: &str| u.query_pairs().any(|(q, v)| q == k && !v.is_empty());
    let sure = |b: bool| if b { Odds::Sure } else { Odds::No };
    match host {
        "youtube.com" | "music.youtube.com" => {
            sure((at(0) == "watch" && has("v")) || (at(0) == "playlist" && has("list")) || after(&["shorts", "live"]))
        }
        "youtu.be" | "fb.watch" | "v.redd.it" | "vm.tiktok.com" | "vt.tiktok.com" | "clips.twitch.tv" | "dai.ly" | "streamable.com" => sure(seg.len() == 1),
        "instagram.com" if at(0) == "stories" => if seg.len() > 2 { Odds::Maybe } else { Odds::No },
        "instagram.com" => sure(after(&["p", "reel", "tv"])),
        "tiktok.com" => sure(after(&["video"])),
        "x.com" | "twitter.com" | "mobile.twitter.com" if after(&["status"]) => if after(&["video"]) { Odds::Sure } else { Odds::Maybe },
        "reddit.com" | "new.reddit.com" if after(&["comments"]) => Odds::Maybe,
        "facebook.com" => sure((at(0) == "watch" && has("v")) || after(&["reel", "videos"])),
        "vimeo.com" => sure(seg.iter().any(|s| s.len() > 5 && s.bytes().all(|b| b.is_ascii_digit()))),
        "dailymotion.com" => sure(after(&["video"])),
        "twitch.tv" => sure(after(&["videos", "clip"])),
        "bilibili.com" => sure(after(&["video"])),
        // Everything else on these is menus, profiles and feeds.
        "x.com" | "twitter.com" | "mobile.twitter.com" | "reddit.com" | "new.reddit.com" | "google.com" | "bing.com" | "claude.ai"
        | "mail.google.com" | "docs.google.com" | "drive.google.com" | "web.whatsapp.com" => Odds::No,
        _ if is_file(url) => Odds::Sure,
        _ => Odds::Maybe,
    }
}

/// Sites where a feed shows videos whose link is somewhere else in the same post.
fn is_feed(page: &str) -> bool {
    let sites = ["x.com", "twitter.com", "instagram.com", "facebook.com", "reddit.com", "tiktok.com"];
    hyper_dl::util::host_matches(page, &sites)
}

#[derive(Debug, Clone, PartialEq)]
pub enum Found {
    /// Show the wheel for this.
    Sure(String),
    /// Show it only if a closer look finds a video.
    Maybe(String),
}

fn found(url: String) -> Option<Found> {
    let url = unwrap(&url);
    match odds(&url) {
        Odds::Sure => Some(Found::Sure(url)),
        Odds::Maybe => Some(Found::Maybe(url)),
        Odds::No => None,
    }
}

/// The address itself, without the wrapper some sites put around outgoing links.
fn unwrap(url: &str) -> String {
    let Ok(u) = url::Url::parse(url) else { return url.into() };
    let redirect = matches!(
        (u.host_str().unwrap_or(""), u.path()),
        ("www.youtube.com", "/redirect") | ("l.instagram.com", "/") | ("www.google.com", "/url") | ("l.facebook.com", "/l.php")
    );
    let target = u.query_pairs().find(|(k, v)| matches!(&**k, "q" | "u" | "url") && v.starts_with("http"));
    target.filter(|_| redirect).map_or_else(|| url.into(), |(_, v)| v.into_owned())
}

pub struct Finder {
    uia: IUIAutomation,
    walker: IUIAutomationTreeWalker,
    /// Asks for type, address and position together with the element, which saves a round trip each.
    cache: IUIAutomationCacheRequest,
    links: IUIAutomationCondition,
}

impl Finder {
    /// For use on the calling thread, which must not have a window.
    pub fn new() -> windows::core::Result<Self> {
        unsafe {
            let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
            let uia: IUIAutomation = CoCreateInstance(&CUIAutomation, None, CLSCTX_INPROC_SERVER)?;
            let cache = uia.CreateCacheRequest()?;
            for p in [UIA_ControlTypePropertyId, UIA_ValueValuePropertyId, UIA_BoundingRectanglePropertyId, UIA_NamePropertyId] {
                cache.AddProperty(p)?;
            }
            let links = uia.CreatePropertyCondition(UIA_ControlTypePropertyId, &UIA_HyperlinkControlTypeId.0.into())?;
            Ok(Finder { walker: uia.RawViewWalker()?, cache, links, uia })
        }
    }

    /// What can be downloaded at this point of the screen, if a browser is there.
    pub fn at(&self, x: i32, y: i32) -> Option<Found> {
        let pt = POINT { x, y };
        let browser = win::browser_at(pt)?;
        // Browsers only start describing their pages after the first question, so ask a few times.
        for wait in [0, 60, 120, 200, 300] {
            std::thread::sleep(std::time::Duration::from_millis(wait));
            match self.look(pt) {
                Look::NotReady => continue,
                Look::Link(f) => return f,
                // No link, but a player has none. Something playing in this browser settles it.
                Look::Page(p) => {
                    return match found(p)? {
                        Found::Maybe(p) if win::is_playing(&browser) => Some(Found::Sure(p)),
                        f => Some(f),
                    }
                }
            }
        }
        None
    }

    fn look(&self, pt: POINT) -> Look {
        unsafe {
            // Going up is quick and nearly always enough.
            let mut above = Vec::new();
            let mut page = None;
            let mut other = None;
            let mut next = self.uia.ElementFromPointBuildCache(pt, &self.cache).ok();
            while let Some(el) = next.take().filter(|_| above.len() < 60) {
                let Ok(kind) = el.CachedControlType() else { break };
                if kind == UIA_HyperlinkControlTypeId {
                    match address(&el).and_then(found) {
                        Some(f @ Found::Sure(_)) => return Look::Link(Some(f)),
                        // A channel name inside a video's card, for example.
                        f => other = other.or(Some(f)),
                    }
                }
                if kind == UIA_DocumentControlTypeId {
                    page = Some((address(&el), el));
                    break;
                }
                next = self.walker.GetParentElementBuildCache(&el, &self.cache).ok().filter(|p| !p.as_raw().is_null());
                above.push((kind, el));
            }
            let Some((Some(page), document)) = page else {
                // The page is not described yet, or this is outside of it, like the address bar.
                return Look::NotReady;
            };
            let on_video_page = odds(&page) == Odds::Sure;

            // Pictures and video previews often lie next to their link instead of inside it. On a page that is
            // itself a video, anything that does not cover the pointer is only a recommendation.
            for (_, el) in above.iter().take(14) {
                let r = el.CachedBoundingRectangle().unwrap_or_default();
                if (r.right - r.left) as i64 * (r.bottom - r.top) as i64 > 1_500_000 {
                    break; // more than one item, and slow to search
                }
                if let Some(l) = self.nearby(el, pt, !on_video_page) {
                    return Look::Link(found(l));
                }
            }
            if let Some(f) = other {
                return Look::Link(f);
            }
            // Text and input fields are not players.
            let on = above.first().map(|(k, _)| *k);
            if on.is_some_and(|k| [UIA_TextControlTypeId, UIA_EditControlTypeId, UIA_ComboBoxControlTypeId, UIA_ListItemControlTypeId].contains(&k)) {
                return Look::Link(None);
            }
            if is_feed(&page) && !on_video_page {
                // The page of a single post has no link to itself.
                let own = || Some(page.clone()).filter(|p| odds(p) != Odds::No);
                return Look::Link(self.post_above(&document, pt).or_else(own).and_then(found));
            }
            Look::Page(page)
        }
    }

    /// A video link in `el` that covers the pointer, or else the only one in there.
    unsafe fn nearby(&self, el: &IUIAutomationElement, pt: POINT, or_only: bool) -> Option<String> {
        let mut only: Option<String> = None;
        let mut several = false;
        for (v, r) in self.links_in(el, 60) {
            if contains(&r, pt) {
                return Some(v);
            }
            let key = |u: &str| u.split('&').next().unwrap_or("").to_string();
            several |= only.as_deref().is_some_and(|o| key(o) != key(&v));
            only.get_or_insert(v);
        }
        only.filter(|_| or_only && !several)
    }

    /// In a feed the time of a post links to it, in a line above its video.
    unsafe fn post_above(&self, document: &IUIAutomationElement, pt: POINT) -> Option<String> {
        let same_column = |r: &RECT| pt.x > r.left - 150 && pt.x < r.left + 750 && r.top < pt.y && pt.y - r.top < 1200;
        self.links_in(document, 500).into_iter().filter(|(_, r)| same_column(r)).min_by_key(|(_, r)| pt.y - r.top).map(|(v, _)| v)
    }

    /// Links that can lead to a video on a site we know, with their place on the screen.
    unsafe fn links_in(&self, el: &IUIAutomationElement, most: i32) -> Vec<(String, RECT)> {
        let Ok(all) = el.FindAllBuildCache(TreeScope_Descendants, &self.links, &self.cache) else { return vec![] };
        (0..all.Length().unwrap_or(0).min(most))
            .filter_map(|i| {
                let l = all.GetElement(i).ok()?;
                let v = address(&l)?;
                let known = odds(&v) == Odds::Sure || (is_feed(&v) && odds(&v) == Odds::Maybe);
                known.then(|| (v, l.CachedBoundingRectangle().unwrap_or_default()))
            })
            .collect()
    }
}

enum Look {
    NotReady,
    Link(Option<Found>),
    /// On the page itself, at this address.
    Page(String),
}

fn contains(r: &RECT, p: POINT) -> bool {
    (r.left..r.right).contains(&p.x) && (r.top..r.bottom).contains(&p.y)
}

unsafe fn address(el: &IUIAutomationElement) -> Option<String> {
    let v = BSTR::try_from(&el.GetCachedPropertyValue(UIA_ValueValuePropertyId).ok()?).ok()?.display().to_string();
    (v.starts_with("https://") || v.starts_with("http://")).then_some(v)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn links_are_judged_by_their_address() {
        for u in [
            "https://www.youtube.com/watch?v=a",
            "https://youtu.be/a",
            "https://m.youtube.com/shorts/a",
            "https://www.instagram.com/x/reel/a/",
            "https://www.tiktok.com/@a/video/1",
            "https://vimeo.com/76979871",
            "https://www.facebook.com/cnn/videos/1/",
            "https://x.com/a/status/1/video/1",
            "https://any.site/files/clip.MP4?x=1",
        ] {
            assert_eq!(odds(u), Odds::Sure, "{u}");
        }
        for u in ["https://x.com/a/status/1", "https://www.reddit.com/r/a/comments/b/c/", "https://news.site/story"] {
            assert_eq!(odds(u), Odds::Maybe, "{u}");
        }
        for u in [
            "https://www.youtube.com/",
            "https://www.youtube.com/@x",
            "https://www.youtube.com/shorts/",
            "https://www.instagram.com/x/",
            "https://x.com/home",
            "https://claude.ai/new",
            "mailto:a@b.c",
            "x",
        ] {
            assert_eq!(odds(u), Odds::No, "{u}");
        }
    }

    #[test]
    fn redirects_are_unwrapped() {
        assert_eq!(unwrap("https://www.youtube.com/redirect?event=x&q=https%3A%2F%2Fa.b%2Fc"), "https://a.b/c");
        assert_eq!(unwrap("https://a.b/?q=https://c.d"), "https://a.b/?q=https://c.d");
    }

    /// Not a check: prints the link under the pointer and how long that took.
    #[test]
    #[ignore]
    fn under_the_pointer() {
        let mut p = POINT::default();
        unsafe {
            let _ = windows::Win32::UI::HiDpi::SetProcessDpiAwarenessContext(windows::Win32::UI::HiDpi::DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
            windows::Win32::UI::WindowsAndMessaging::GetCursorPos(&mut p).unwrap();
        }
        let f = Finder::new().unwrap();
        for _ in 0..3 {
            let t = std::time::Instant::now();
            let l = f.at(p.x, p.y);
            println!("FOUND {l:?} in {:?}", t.elapsed());
        }
        unsafe {
            let mut next = f.uia.ElementFromPointBuildCache(p, &f.cache).ok();
            while let Some(el) = next.filter(|e| !e.as_raw().is_null()) {
                let r = el.CachedBoundingRectangle().unwrap_or_default();
                let links = el.FindAllBuildCache(TreeScope_Descendants, &f.links, &f.cache).and_then(|l| l.Length());
                println!("CHAIN {:?} {}x{} links {links:?} {:?}", el.CachedControlType().map(|k| k.0), r.right - r.left, r.bottom - r.top, address(&el));
                next = f.walker.GetParentElementBuildCache(&el, &f.cache).ok();
            }
        }
    }
}
