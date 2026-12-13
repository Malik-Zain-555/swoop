#![cfg_attr(not(windows), allow(dead_code))] // only the icon is used there
//! Drawing for the things outside the main window: the wheel, the progress pill and the app icon.

use crate::{
    core::{size_text, time_text},
    settings::Quality,
};
use ab_glyph::{Font, FontRef, PxScale, ScaleFont};
use hyper_dl::{extractors::youtube::list_id, Resolved};
use std::{f32::consts::TAU, sync::LazyLock};
use tiny_skia::{
    Color, FillRule, FilterQuality, GradientStop, LineCap, LineJoin, LinearGradient, Paint, Path, PathBuilder, Pattern, Pixmap, Point,
    PremultipliedColorU8, SpreadMode, Stroke, Transform,
};

pub type Rgb = [u8; 3];
pub const GROUND: Rgb = [0x18, 0x1A, 0x26];
pub const RAISED: Rgb = [0x34, 0x39, 0x50];
pub const TEXT: Rgb = [0xF1, 0xF2, 0xF8];
pub const MUTED: Rgb = [0xA2, 0xA8, 0xBE];
/// The two ends of the Swoop gradient.
pub const SUN: Rgb = [0xFF, 0xC0, 0x4A];
pub const EMBER: Rgb = [0xFF, 0x7D, 0x5A];
pub const INK: Rgb = [0x22, 0x13, 0x0A];
pub const CORAL: Rgb = [0xFF, 0x8A, 0x73];

/// Window size of the wheel at 100% scaling.
pub const WHEEL: f32 = 460.0;
const OUTER: f32 = 218.0;
const INNER: f32 = 112.0;
/// Closer to the middle than this nothing is chosen.
pub const DEAD_ZONE: f32 = 46.0;
/// Width of the progress pill, and height of each download in it.
pub const PILL: (f32, f32) = (388.0, 68.0);
const BUTTON: f32 = 32.0;

static FONTS: LazyLock<Vec<FontRef<'static>>> = LazyLock::new(|| {
    let main = ["seguisb.ttf", "segoeui.ttf"].into_iter().map(crate::fonts::get);
    let icons = std::iter::once(Some(egui_phosphor::Variant::Regular.font_bytes()));
    let all = main.chain(icons).chain(crate::fonts::OTHERS.iter().map(|f| crate::fonts::get(f)));
    all.filter_map(|f| FontRef::try_from_slice_and_index(f?, 0).ok()).collect()
});

/// Reading the fonts takes a moment, so do it before the first use.
pub fn warm_up() {
    LazyLock::force(&FONTS);
}

pub struct Canvas {
    pub map: Pixmap,
    k: f32,
}

fn paint(c: Rgb, alpha: f32) -> Paint<'static> {
    let mut p = Paint { anti_alias: true, ..Default::default() };
    p.set_color(Color::from_rgba8(c[0], c[1], c[2], (alpha * 255.0) as u8));
    p
}

impl Canvas {
    pub fn new(w: f32, h: f32, scale: f32) -> Self {
        Canvas { map: Pixmap::new((w * scale).ceil() as u32, (h * scale).ceil() as u32).expect("has a size"), k: scale }
    }

    fn at(&self) -> Transform {
        Transform::from_scale(self.k, self.k)
    }

    fn fill(&mut self, path: &Path, c: Rgb, alpha: f32) {
        let t = self.at();
        self.map.fill_path(path, &paint(c, alpha), FillRule::Winding, t, None);
    }

    fn fill_sweep(&mut self, path: &Path) {
        let (t, b) = (self.at(), path.bounds());
        self.map.fill_path(path, &sweep(b.left(), b.top(), b.right(), b.bottom()), FillRule::Winding, t, None);
    }

    fn glyphs(&self, s: &str, size: f32) -> (Vec<(usize, ab_glyph::Glyph)>, f32) {
        let px = PxScale::from(size * self.k);
        let mut x = 0.0;
        let mut out = Vec::new();
        for c in s.chars().filter(|c| !c.is_control()) {
            let Some(f) = FONTS.iter().position(|f| f.glyph_id(c).0 != 0) else { continue };
            let font = FONTS[f].as_scaled(px);
            let id = font.glyph_id(c);
            out.push((f, id.with_scale_and_position(px, ab_glyph::point(x, 0.0))));
            x += font.h_advance(id);
        }
        (out, x / self.k)
    }

    /// The text cut to a width, with an ellipsis if needed.
    fn fit(&self, s: &str, size: f32, width: f32) -> String {
        if self.glyphs(s, size).1 <= width {
            return s.into();
        }
        let mut t: Vec<char> = s.chars().take(200).collect();
        while !t.is_empty() && self.glyphs(&format!("{}…", t.iter().collect::<String>().trim_end()), size).1 > width {
            t.pop();
        }
        format!("{}…", t.iter().collect::<String>().trim_end())
    }

    /// Text in at most two lines.
    fn wrap(&self, s: &str, size: f32, width: f32) -> Vec<String> {
        let mut first = String::new();
        let mut words = s.split_whitespace().peekable();
        while let Some(w) = words.peek() {
            let longer = if first.is_empty() { w.to_string() } else { format!("{first} {w}") };
            if !first.is_empty() && self.glyphs(&longer, size).1 > width {
                break;
            }
            first = longer;
            words.next();
        }
        let rest: Vec<&str> = words.collect();
        let mut lines = vec![self.fit(&first, size, width)];
        if !rest.is_empty() {
            lines.push(self.fit(&rest.join(" "), size, width));
        }
        lines
    }

    /// `x` is the middle for `center`, else the left edge. `y` is the baseline.
    fn text(&mut self, s: &str, x: f32, y: f32, size: f32, c: Rgb, center: bool) {
        let (glyphs, w) = self.glyphs(s, size);
        let left = (if center { x - w / 2.0 } else { x }) * self.k;
        let top = y * self.k;
        let (mw, mh) = (self.map.width() as i32, self.map.height() as i32);
        let pixels = self.map.pixels_mut();
        for (f, g) in glyphs {
            let Some(o) = FONTS[f].outline_glyph(g) else { continue };
            let b = o.px_bounds();
            o.draw(|gx, gy, a| {
                let (px, py) = ((left + b.min.x) as i32 + gx as i32, (top + b.min.y) as i32 + gy as i32);
                if a <= 0.0 || px < 0 || py < 0 || px >= mw || py >= mh {
                    return;
                }
                let d = &mut pixels[(py * mw + px) as usize];
                let a = a.min(1.0);
                let over = |s: u8, d: u8| (s as f32 * a + d as f32 * (1.0 - a)).round().min(255.0) as u8;
                let alpha = over(255, d.alpha());
                let (r, g, b) = (over(c[0], d.red()), over(c[1], d.green()), over(c[2], d.blue()));
                *d = PremultipliedColorU8::from_rgba(r.min(alpha), g.min(alpha), b.min(alpha), alpha).expect("premultiplied");
            });
        }
    }

    /// A picture covering a circle.
    fn disc(&mut self, img: &image::RgbaImage, x: f32, y: f32, r: f32) {
        let (w, h) = img.dimensions();
        let mut data = img.as_raw().clone();
        for p in data.chunks_exact_mut(4) {
            let a = p[3] as u16;
            for c in &mut p[..3] {
                *c = (*c as u16 * a / 255) as u8;
            }
        }
        let Some(pic) = tiny_skia::IntSize::from_wh(w, h).and_then(|s| Pixmap::from_vec(data, s)) else { return };
        let s = 2.0 * r / w.min(h) as f32;
        let place = Transform::from_scale(s, s).post_translate(x - w as f32 * s / 2.0, y - h as f32 * s / 2.0);
        let p = Paint {
            shader: Pattern::new(pic.as_ref(), SpreadMode::Pad, FilterQuality::Bilinear, 1.0, place),
            anti_alias: true,
            ..Default::default()
        };
        let t = self.at();
        self.map.fill_path(&circle(x, y, r), &p, FillRule::Winding, t, None);
    }
}

fn circle(x: f32, y: f32, r: f32) -> Path {
    PathBuilder::from_circle(x, y, r).expect("has a size")
}

/// The gradient from the top left to the bottom right of a box.
fn sweep(x0: f32, y0: f32, x1: f32, y1: f32) -> Paint<'static> {
    let c = |c: Rgb| Color::from_rgba8(c[0], c[1], c[2], 255);
    let stops = vec![GradientStop::new(0.0, c(SUN)), GradientStop::new(1.0, c(EMBER))];
    let shader = LinearGradient::new(Point::from_xy(x0, y0), Point::from_xy(x1, y1), stops, SpreadMode::Pad, Transform::identity());
    Paint { shader: shader.expect("two different points"), anti_alias: true, ..Default::default() }
}

fn round_rect(x: f32, y: f32, w: f32, h: f32, r: f32) -> Path {
    let r = r.min(w / 2.0).min(h / 2.0);
    let k = r * 0.4477;
    let mut p = PathBuilder::new();
    p.move_to(x + r, y);
    p.line_to(x + w - r, y);
    p.cubic_to(x + w - k, y, x + w, y + k, x + w, y + r);
    p.line_to(x + w, y + h - r);
    p.cubic_to(x + w, y + h - k, x + w - k, y + h, x + w - r, y + h);
    p.line_to(x + r, y + h);
    p.cubic_to(x + k, y + h, x, y + h - k, x, y + h - r);
    p.line_to(x, y + r);
    p.cubic_to(x, y + k, x + k, y, x + r, y);
    p.close();
    p.finish().expect("has a size")
}

/// One of eight pieces of a ring. The gaps between them stay equally wide from inside to outside.
fn segment(c: f32, i: usize, inner: f32, outer: f32) -> Path {
    const GAP: f32 = 2.5;
    let mid = i as f32 / 8.0 * TAU - TAU / 4.0;
    let half = TAU / 16.0;
    let mut p = PathBuilder::new();
    let steps = 28;
    for s in 0..=steps {
        let a = mid + (half - GAP / outer) * (s as f32 / steps as f32 * 2.0 - 1.0);
        let (x, y) = (c + outer * a.cos(), c + outer * a.sin());
        if s == 0 { p.move_to(x, y) } else { p.line_to(x, y) }
    }
    for s in (0..=steps).rev() {
        let a = mid + (half - GAP / inner) * (s as f32 / steps as f32 * 2.0 - 1.0);
        p.line_to(c + inner * a.cos(), c + inner * a.sin());
    }
    p.close();
    p.finish().expect("has a size")
}

/// Which piece lies in this direction from the middle.
pub fn segment_at(dx: f32, dy: f32) -> Option<usize> {
    if dx.hypot(dy) < DEAD_ZONE {
        return None;
    }
    let turn = (dy.atan2(dx) + TAU / 4.0 + TAU / 16.0).rem_euclid(TAU);
    Some((turn / TAU * 8.0) as usize % 8)
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Action {
    Save(Quality),
    /// The whole playlist the video was opened from.
    Playlist(Quality),
    OpenApp,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Item {
    pub label: String,
    pub detail: String,
    pub action: Action,
}

/// What the eight pieces offer, clockwise from the top. The places never change, so that the hand can
/// learn them. Several items in one piece are reached with the mouse wheel; none means not available.
pub fn items(url: Option<&str>, r: Option<&Resolved>) -> [Vec<Item>; 8] {
    let first = r.and_then(|r| r.entries.first()?.media.as_deref());
    let photo = first.is_some_and(|m| m.is_photo());
    let tiers = first.map(|m| m.tiers());
    let several = r.is_some_and(|r| r.entries.len() > 1);

    let item = |q: Quality| {
        let (audio, cap) = q.parts();
        let size = first.filter(|_| !several && !matches!(q, Quality::Cover | Quality::Mp3 | Quality::Subtitles)).and_then(|m| m.size_of(audio, cap));
        let detail = match q {
            _ if size.is_some() => size_text(size.unwrap()),
            Quality::Mp3 | Quality::M4a => "audio".into(),
            Quality::Cover => "picture".into(),
            Quality::Subtitles => "text".into(),
            _ => "video".into(),
        };
        Item { label: q.label(), detail, action: Action::Save(q) }
    };
    let heights = |from: u32, to: u32| -> Vec<Item> {
        let fits = |t: &u32| (from..=to).contains(t);
        match &tiers {
            Some(t) => t.iter().copied().filter(fits).map(|t| item(Quality::Height(t))).collect(),
            None => vec![item(Quality::Height(to))],
        }
    };
    let sound = |q| if photo { vec![] } else { vec![item(q)] };

    let mut top = if tiers.is_some() && !photo { heights(1081, u32::MAX) } else { vec![] };
    if top.is_empty() {
        let mut best = item(Quality::Best);
        match (photo, tiers.as_deref()) {
            (true, _) => (best.label, best.detail) = ("Photo".into(), "full size".into()),
            (_, Some([t, ..])) => best.detail = format!("{t}p"),
            _ => {}
        }
        top.push(best);
    }
    let mut more = vec![Item { label: "Open".into(), detail: "in the app".into(), action: Action::OpenApp }];
    if url.and_then(list_id).is_some() && r.is_none_or(|r| !r.list) {
        for q in [Quality::Best, Quality::M4a, Quality::Mp3] {
            more.push(Item { label: "Playlist".into(), detail: format!("all, {}", q.label()), action: Action::Playlist(q) });
        }
    }
    [
        top,
        heights(1080, 1080),
        heights(720, 720),
        heights(0, 480),
        more,
        vec![item(Quality::Cover), item(Quality::Subtitles)],
        sound(Quality::Mp3),
        sound(Quality::M4a),
    ]
}

/// What is known about the link so far.
pub enum Link {
    Loading(String),
    Ready(std::sync::Arc<Resolved>),
    Failed(String),
}

pub struct View<'a> {
    pub link: &'a Link,
    pub items: &'a [Vec<Item>; 8],
    pub chosen: [usize; 8],
    pub hover: Option<usize>,
    pub cover: Option<&'a image::RgbaImage>,
}

pub fn wheel(v: &View, scale: f32) -> Pixmap {
    let mut c = Canvas::new(WHEEL, WHEEL, scale);
    let m = WHEEL / 2.0;
    let usable = !matches!(v.link, Link::Failed(_));

    for (i, items) in v.items.iter().enumerate() {
        let on = v.hover == Some(i) && usable && !items.is_empty();
        let path = segment(m, i, INNER, if on { OUTER + 8.0 } else { OUTER });
        if on {
            c.fill_sweep(&path);
        } else {
            c.fill(&path, GROUND, 0.94);
        }

        let Some(item) = items.get(v.chosen[i]) else { continue };
        let a = i as f32 / 8.0 * TAU - TAU / 4.0;
        let r = (INNER + OUTER) / 2.0;
        let (x, y) = (m + r * a.cos(), m + r * a.sin());
        let (strong, weak) = match (on, usable) {
            (true, _) => (INK, INK),
            (_, true) => (TEXT, MUTED),
            _ => (RAISED, RAISED),
        };
        c.text(&item.label, x, y + 3.0, 23.0, strong, true);
        c.text(&item.detail, x, y + 20.0, 13.0, weak, true);
        if items.len() > 1 {
            for d in 0..items.len() {
                let dx = (d as f32 - (items.len() - 1) as f32 / 2.0) * 9.0;
                c.fill(&circle(x + dx, y + 31.0, 2.5), strong, if d == v.chosen[i] { 1.0 } else { 0.35 });
            }
        }
    }

    let r = INNER - 6.0;
    c.fill(&circle(m, m, r), GROUND, 0.96);
    if let Some(img) = v.cover {
        c.disc(img, m, m, r);
        c.fill(&circle(m, m, r), GROUND, 0.72);
    }
    let (title, small): (String, Vec<String>) = match v.link {
        Link::Loading(u) => ("Looking it up".into(), vec![short_host(u), "You can already choose".into()]),
        Link::Failed(e) => ("Can't download this".into(), c.wrap(e, 13.0, r * 1.55)),
        Link::Ready(x) => {
            let mut s = vec![];
            s.extend(x.uploader.clone());
            let count = x.entries.len();
            match x.entries.first().and_then(|e| e.duration) {
                _ if count > 1 => s.push(format!("{count} items")),
                Some(d) => s.push(time_text(d)),
                None => {}
            }
            (x.title.clone(), s)
        }
    };
    let lines = c.wrap(&title, 18.0, r * 1.65);
    let mut y = m - (lines.len() as f32 * 21.0 + small.len() as f32 * 18.0) / 2.0 + 17.0;
    for l in lines {
        c.text(&l, m, y, 18.0, TEXT, true);
        y += 21.0;
    }
    for l in small {
        let l = c.fit(&l, 14.0, r * 1.6);
        c.text(&l, m, y, 14.0, MUTED, true);
        y += 18.0;
    }
    c.map
}

fn short_host(u: &str) -> String {
    url::Url::parse(u).ok().and_then(|u| u.host_str().map(|h| h.trim_start_matches("www.").to_string())).unwrap_or_default()
}

/// What the buttons of the pill do.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Act {
    Save,
    Pause,
    Resume,
    Stop,
    Retry,
    Open,
    Folder,
    Hide,
}

impl Act {
    fn symbol(self) -> &'static str {
        use egui_phosphor::regular as p;
        match self {
            Act::Save => p::DOWNLOAD_SIMPLE,
            Act::Pause => p::PAUSE,
            Act::Resume => p::PLAY,
            Act::Stop => p::STOP,
            Act::Retry => p::ARROW_CLOCKWISE,
            Act::Open => p::PLAY,
            Act::Folder => p::FOLDER_OPEN,
            Act::Hide => p::X,
        }
    }

    /// Shown while the pointer is on the button.
    fn name(self) -> &'static str {
        match self {
            Act::Save => "Download in your usual quality",
            Act::Pause => "Pause",
            Act::Resume => "Resume",
            Act::Stop => "Stop this download",
            Act::Retry => "Try again",
            Act::Open => "Open the file",
            Act::Folder => "Show in folder",
            Act::Hide => "Hide this",
        }
    }
}

/// One download in the pill.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Row {
    pub title: String,
    pub detail: String,
    /// In thousandths. Whole numbers, so that equal rows need no drawing.
    pub progress: Option<u32>,
    pub failed: bool,
    pub acts: Vec<Act>,
}

impl Row {
    /// The middle of a button, from the top left of the row.
    fn button(&self, i: usize) -> (f32, f32) {
        (PILL.0 - 12.0 - BUTTON * ((self.acts.len() - i) as f32 - 0.5), 28.0)
    }
}

/// The row and the button at a point of the pill.
pub fn pill_at(rows: &[Row], x: f32, y: f32) -> Option<(usize, Option<Act>)> {
    if !(0.0..PILL.0).contains(&x) || y < 0.0 {
        return None;
    }
    let i = (y / PILL.1) as usize;
    let row = rows.get(i)?;
    let on = |n: &usize| {
        let (bx, by) = row.button(*n);
        (x - bx).abs() < BUTTON / 2.0 && (y - i as f32 * PILL.1 - by).abs() < BUTTON / 2.0
    };
    Some((i, (0..row.acts.len()).find(on).map(|n| row.acts[n])))
}

/// The small progress display in the corner of the screen.
pub fn pill(rows: &[Row], hover: Option<(usize, Act)>, scale: f32) -> Pixmap {
    let (w, h) = PILL;
    let mut c = Canvas::new(w, h * rows.len() as f32, scale);
    c.fill(&round_rect(0.0, 0.0, w, h * rows.len() as f32, 14.0), GROUND, 0.98);
    for (i, row) in rows.iter().enumerate() {
        let top = i as f32 * h;
        if i > 0 {
            c.fill(&round_rect(16.0, top - 0.5, w - 32.0, 1.0, 0.5), RAISED, 0.8);
        }
        let on = hover.filter(|(r, _)| *r == i).map(|(_, a)| a);
        let room = w - 16.0 - 22.0 - BUTTON * row.acts.len() as f32;
        let t = c.fit(&row.title, 16.0, room);
        c.text(&t, 16.0, top + 25.0, 16.0, TEXT, false);
        let (detail, color) = match on {
            Some(a) => (a.name(), TEXT),
            None => (row.detail.as_str(), if row.failed { CORAL } else { MUTED }),
        };
        let d = c.fit(detail, 13.5, room);
        c.text(&d, 16.0, top + 44.0, 13.5, color, false);
        for (n, a) in row.acts.iter().enumerate() {
            let (x, y) = row.button(n);
            let lit = on == Some(*a);
            if lit {
                c.fill(&round_rect(x - 15.0, top + y - 15.0, 30.0, 30.0, 8.0), RAISED, 1.0);
            }
            c.text(a.symbol(), x, top + y + 6.5, 17.0, if lit { TEXT } else { MUTED }, true);
        }
        if let Some(p) = row.progress.filter(|_| !row.failed) {
            c.fill(&round_rect(16.0, top + 54.0, w - 32.0, 4.0, 2.0), RAISED, 1.0);
            c.fill_sweep(&round_rect(16.0, top + 54.0, ((w - 32.0) * p as f32 / 1000.0).max(4.0), 4.0, 2.0));
        }
    }
    c.map
}

/// An arrow swooping down into a tray, as straight RGBA.
pub fn icon(size: u32) -> Vec<u8> {
    let mut c = Canvas::new(64.0, 64.0, size as f32 / 64.0);
    c.fill_sweep(&round_rect(1.0, 1.0, 62.0, 62.0, 17.0));
    // Thicker when small, or it would fade away.
    let width = if size <= 24 { 8.0 } else { 6.5 };
    let stroke = Stroke { width, line_cap: LineCap::Round, line_join: LineJoin::Round, ..Default::default() };
    let mut p = PathBuilder::new();
    p.move_to(49.0, 13.0);
    p.cubic_to(35.0, 13.0, 30.0, 21.0, 30.0, 38.0);
    p.move_to(19.0, 28.0);
    p.line_to(30.0, 39.0);
    p.line_to(41.0, 28.0);
    p.move_to(17.0, 51.0);
    p.line_to(47.0, 51.0);
    let t = c.at();
    c.map.stroke_path(&p.finish().expect("has points"), &paint([0xFF; 3], 1.0), &stroke, t, None);
    c.map.pixels().iter().flat_map(|p| { let p = p.demultiply(); [p.red(), p.green(), p.blue(), p.alpha()] }).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use hyper_dl::{MediaManifest, Stream, StreamKind};

    #[test]
    fn directions() {
        assert_eq!(segment_at(0.0, -100.0), Some(0));
        assert_eq!(segment_at(100.0, 0.0), Some(2));
        assert_eq!(segment_at(0.0, 500.0), Some(4));
        assert_eq!(segment_at(-70.0, -70.0), Some(7));
        assert_eq!(segment_at(10.0, 10.0), None);
    }

    fn video(heights: &[u32]) -> Resolved {
        let mut m = MediaManifest::new("youtube", "i", "t");
        for h in heights {
            let mut s = Stream::new(format!("{h}"), StreamKind::Muxed, "mp4");
            (s.height, s.filesize) = (Some(*h), Some(5_000_000));
            m.streams.push(s);
        }
        Resolved::media("u", vec![m])
    }

    fn labels(i: &[Vec<Item>; 8]) -> Vec<String> {
        i.iter().map(|v| v.iter().map(|i| i.label.as_str()).collect::<Vec<_>>().join(",")).collect()
    }

    #[test]
    fn everything_can_be_chosen_before_the_lookup() {
        assert_eq!(labels(&items(None, None)), ["Best", "1080p", "720p", "480p", "Open", "Cover,Subtitles", "MP3", "M4A"]);
    }

    #[test]
    fn real_formats_take_their_usual_places() {
        let r = video(&[2160, 1440, 720, 360, 144]);
        assert_eq!(labels(&items(None, Some(&r))), ["4K,1440p", "", "720p", "360p,144p", "Open", "Cover,Subtitles", "MP3", "M4A"]);
        assert_eq!(items(None, Some(&r))[2][0].detail, "5.0 MB");
        assert_eq!(items(None, Some(&video(&[640])))[0][0].detail, "640p");
    }

    #[test]
    fn a_playlist_behind_the_video_is_offered() {
        let i = items(Some("https://www.youtube.com/watch?v=jNQXAC9IVRw&list=PL1"), None);
        assert_eq!(i[4][1].action, Action::Playlist(Quality::Best));
    }

    #[test]
    fn buttons_of_the_pill_are_where_they_are_drawn() {
        let row = Row { acts: vec![Act::Pause, Act::Stop, Act::Hide], ..Default::default() };
        let rows = [row.clone(), row.clone()];
        for (i, top) in [(0, 0.0), (1, PILL.1)] {
            for n in 0..3 {
                let (x, y) = row.button(n);
                assert_eq!(pill_at(&rows, x, top + y), Some((i, Some(row.acts[n]))));
            }
            assert_eq!(pill_at(&rows, 20.0, top + 20.0), Some((i, None)));
        }
        assert_eq!(pill_at(&rows, 20.0, 2.0 * PILL.1 + 1.0), None);
        assert_eq!(pill_at(&rows, -1.0, 5.0), None);
    }

    /// Not a check: writes pictures to look at. HYPERDL_PICTURES=<folder> cargo test -p hyper-dl-gui pictures -- --ignored
    #[test]
    #[ignore]
    fn pictures() {
        let dir = std::path::PathBuf::from(std::env::var_os("HYPERDL_PICTURES").expect("a folder"));
        let mut r = video(&[2160, 1440, 1080, 720, 480, 360, 240]);
        r.title = "Big Buck Bunny 60fps 4K - Official Blender Foundation Short Film".into();
        r.uploader = Some("Blender".into());
        r.entries[0].duration = Some(635.0);
        let cover = image::open(dir.join("cover.jpg")).ok().map(|i| i.to_rgba8());
        let url = "https://www.youtube.com/watch?v=aqz-KE-bpKQ&list=PL1";
        let ready = items(Some(url), Some(&r));
        let r = std::sync::Arc::new(r);
        let show = |name: &str, link: Link, items: &[Vec<Item>; 8], hover, cover| {
            let v = View { link: &link, items, chosen: [0; 8], hover, cover };
            wheel(&v, 1.5).save_png(dir.join(name)).unwrap();
        };
        show("wheel-ready.png", Link::Ready(r), &ready, Some(1), cover.as_ref());
        show("wheel-loading.png", Link::Loading(url.into()), &items(Some(url), None), Some(6), None);
        show("wheel-failed.png", Link::Failed("This video is private".into()), &items(None, None), None, None);
        let row = |title: &str, detail: &str, progress, failed, acts: &[Act]| Row { title: title.into(), detail: detail.into(), progress, failed, acts: acts.to_vec() };
        let long = "Big Buck Bunny 60fps 4K - Official Blender Foundation";
        let one = [row(long, "43%, 6.1 MB/s", Some(430), false, &[Act::Pause, Act::Stop, Act::Hide])];
        pill(&one, None, 1.5).save_png(dir.join("pill.png")).unwrap();
        let three = [
            row(long, "Paused at 43%", Some(430), false, &[Act::Resume, Act::Stop, Act::Hide]),
            row("Sintel", "Saved, 5.4 MB", Some(1000), false, &[Act::Open, Act::Folder, Act::Hide]),
            row("Something private", "This video is private", None, true, &[Act::Retry, Act::Hide]),
        ];
        pill(&three, Some((0, Act::Resume)), 1.5).save_png(dir.join("pills.png")).unwrap();
        for s in [16, 24, 32, 48, 128, 256] {
            image::RgbaImage::from_raw(s, s, icon(s)).unwrap().save(dir.join(format!("icon{s}.png"))).unwrap();
        }
    }
}
