//! The main window: paste a link, choose a format, watch the queue.

use crate::{
    core::{size_text, time_text, Core, Job, State, Thumb},
    draw, fonts,
    helpers::Helpers,
    online,
    settings::{Quality, Settings},
    win,
};
#[cfg(windows)]
use crate::{install, wheel};
use eframe::egui::{
    self, pos2, vec2, Align, Align2, Color32, CornerRadius, FontId, Frame, Key, Layout, Margin, Rect, Response, RichText, ScrollArea, Sense,
    Stroke, TextureHandle, Ui, Vec2,
};
use hyper_dl::{extractors::youtube::list_id, language, util::parse_clock, Extras, MediaManifest, Resolved};
use std::{
    collections::{HashMap, HashSet},
    path::PathBuf,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

mod icon {
    use egui_phosphor::regular as p;
    pub const DOWNLOAD: &str = p::DOWNLOAD_SIMPLE;
    pub const SETTINGS: &str = p::GEAR_SIX;
    pub const FOLDER: &str = p::FOLDER_OPEN;
    pub const PLAY: &str = p::PLAY;
    pub const PAUSE: &str = p::PAUSE;
    pub const CLOSE: &str = p::X;
    pub const DELETE: &str = p::TRASH;
    pub const RETRY: &str = p::ARROW_CLOCKWISE;
    pub const SEARCH: &str = p::MAGNIFYING_GLASS;
    pub const PASTE: &str = p::CLIPBOARD_TEXT;
    pub const CHECK: &str = p::CHECK;
    pub const SUN: &str = p::SUN;
    pub const MOON: &str = p::MOON;
    pub const LINK: &str = p::LINK;
    pub const WHEEL: &str = p::CHART_PIE_SLICE;
    pub const CLEAR: &str = p::BROOM;
    pub const VIDEO: &str = p::FILM_STRIP;
    pub const INFO: &str = p::INFO;
    pub const MORE: &str = p::CARET_DOWN;
    pub const LESS: &str = p::CARET_UP;
}

#[derive(Clone, Copy)]
struct Palette {
    ground: Color32,
    side: Color32,
    card: Color32,
    raised: Color32,
    hover: Color32,
    text: Color32,
    muted: Color32,
    accent: Color32,
    bad: Color32,
}

const fn c(r: u8, g: u8, b: u8) -> Color32 {
    Color32::from_rgb(r, g, b)
}

const DARK: Palette = Palette {
    ground: c(0x12, 0x13, 0x1C),
    side: c(0x18, 0x1A, 0x26),
    card: c(0x1F, 0x22, 0x31),
    raised: c(0x2B, 0x2F, 0x43),
    hover: c(0x38, 0x3D, 0x56),
    text: c(0xF1, 0xF2, 0xF8),
    muted: c(0xA2, 0xA8, 0xBE),
    accent: c(0xFF, 0xA3, 0x52),
    bad: c(0xFF, 0x8A, 0x73),
};
const LIGHT: Palette = Palette {
    ground: c(0xF4, 0xF5, 0xFA),
    side: c(0xE9, 0xEB, 0xF4),
    card: c(0xFF, 0xFF, 0xFF),
    raised: c(0xE4, 0xE7, 0xF1),
    hover: c(0xD6, 0xDA, 0xE8),
    text: c(0x1B, 0x1D, 0x2A),
    muted: c(0x5B, 0x61, 0x79),
    accent: c(0xC6, 0x55, 0x12),
    bad: c(0xB8, 0x32, 0x1C),
};
const INK: Color32 = c(draw::INK[0], draw::INK[1], draw::INK[2]);

/// Wishes for the video that is being looked at.
struct Custom {
    quality: Quality,
    name: String,
    folder: PathBuf,
    /// Codes of the chosen languages.
    subtitles: HashSet<String>,
    dubs: HashSet<String>,
    from: String,
    to: String,
}

impl Custom {
    fn new(m: &MediaManifest, s: &Settings) -> Self {
        let chosen = hyper_dl::subtitles::choose(&m.subtitles, &s.subtitle_languages);
        let dubs = m.dubs.iter().filter_map(|d| d.language.clone());
        Custom {
            quality: usual(&offers(m), s.quality),
            name: m.title.clone(),
            folder: s.folder.clone(),
            subtitles: chosen.iter().map(|t| t.language.clone()).collect(),
            dubs: dubs.filter(|l| language::wanted(&s.dub_languages, l)).collect(),
            from: String::new(),
            to: String::new(),
        }
    }

    /// The part to keep, or what is wrong with it.
    fn cut(&self) -> Result<Option<(f64, Option<f64>)>, &'static str> {
        let read = |t: &str| if t.trim().is_empty() { Ok(None) } else { parse_clock(t).map(Some).ok_or("Write times like 1:30") };
        match (read(&self.from)?, read(&self.to)?) {
            (None, None) => Ok(None),
            (from, Some(to)) if to <= from.unwrap_or(0.0) => Err("The end has to be after the start"),
            (from, to) => Ok(Some((from.unwrap_or(0.0), to))),
        }
    }

    fn extras(&self, title: &str) -> Extras {
        let list = |s: &HashSet<String>| s.iter().cloned().collect::<Vec<_>>().join(",");
        Extras {
            // An unchanged name keeps the usual form, with the id that tells equal titles apart.
            name: Some(self.name.clone()).filter(|n| n != title),
            subtitles: list(&self.subtitles),
            dubs: list(&self.dubs),
            cut: self.cut().unwrap_or(None),
        }
    }
}

type Slot<T> = Arc<Mutex<Option<T>>>;

struct Look {
    url: String,
    answer: Slot<Result<Arc<Resolved>, String>>,
    /// Chosen entries of a list, set once the answer is there.
    picked: Option<HashSet<usize>>,
    custom: Option<Custom>,
}

#[derive(Clone, Copy, PartialEq)]
enum Page {
    Downloads,
    Settings,
}

#[derive(Clone, Copy, PartialEq)]
enum Filter {
    All,
    Active,
    Finished,
    Failed,
}

impl Filter {
    fn fits(self, s: &State) -> bool {
        match self {
            Filter::All => true,
            Filter::Active => !s.is_over(),
            Filter::Finished => matches!(s, State::Done(_)),
            Filter::Failed => matches!(s, State::Failed(_) | State::Cancelled),
        }
    }
}

pub struct Window {
    core: Arc<Core>,
    p: Palette,
    light: Option<bool>,
    page: Page,
    filter: Filter,
    search: String,
    link: String,
    edited: Option<Instant>,
    look: Option<Look>,
    /// Several links pasted at once.
    many: Vec<String>,
    list_quality: Quality,
    textures: HashMap<String, TextureHandle>,
    gradient: TextureHandle,
    logo: TextureHandle,
    /// Waiting for the new hotkey. Holds the problem with the last try.
    #[cfg(windows)]
    capturing: Option<&'static str>,
    cookie_note: Option<String>,
    #[cfg(windows)]
    install_problem: Option<String>,
}

impl Window {
    pub fn new(cc: &eframe::CreationContext<'_>, core: Arc<Core>) -> Self {
        let ctx = &cc.egui_ctx;
        fonts::install(ctx);
        core.attach_window(Some(ctx.clone()));
        #[cfg(windows)]
        {
            use raw_window_handle::{HasWindowHandle, RawWindowHandle};
            if let Ok(RawWindowHandle::Win32(h)) = cc.window_handle().map(|h| h.as_raw()) {
                win::set_main(h.hwnd.get());
            }
        }
        let mix = |a: u8, b: u8, t: f32| (a as f32 + (b as f32 - a as f32) * t) as u8;
        let pixels = (0..32 * 32)
            .map(|i| {
                let t = ((i % 32) as f32 * 0.8 + (i / 32) as f32 * 0.2) / 31.0;
                let k = |n: usize| mix(draw::SUN[n], draw::EMBER[n], t);
                c(k(0), k(1), k(2))
            })
            .collect();
        let gradient = ctx.load_texture("gradient", egui::ColorImage::new([32, 32], pixels), Default::default());
        let logo = egui::ColorImage::from_rgba_unmultiplied([96, 96], &draw::icon(96));
        Window {
            p: DARK,
            light: None,
            page: Page::Downloads,
            filter: Filter::All,
            search: String::new(),
            list_quality: core.settings().quality,
            core,
            link: String::new(),
            edited: None,
            look: None,
            many: vec![],
            textures: HashMap::new(),
            gradient,
            logo: ctx.load_texture("logo", logo, Default::default()),
            #[cfg(windows)]
            capturing: None,
            cookie_note: None,
            #[cfg(windows)]
            install_problem: None,
        }
    }

    fn texture(&mut self, ctx: &egui::Context, url: &str) -> Option<TextureHandle> {
        if let Some(t) = self.textures.get(url) {
            return Some(t.clone());
        }
        let Thumb::Ready(img) = self.core.thumb(url) else { return None };
        let size = [img.width() as usize, img.height() as usize];
        let t = ctx.load_texture(url, egui::ColorImage::from_rgba_unmultiplied(size, img.as_raw()), Default::default());
        self.core.drop_thumb(url);
        if self.textures.len() > 60 {
            self.textures.clear(); // the visible ones load again
        }
        self.textures.insert(url.into(), t.clone());
        Some(t)
    }

    /// A picture filling `rect`, cropped to fit.
    fn picture(&mut self, ui: &Ui, rect: Rect, url: Option<&str>, radius: u8) {
        ui.painter().rect_filled(rect, radius, self.p.raised);
        let Some(t) = url.and_then(|u| self.texture(ui.ctx(), u)) else { return };
        let (have, want) = (t.aspect_ratio(), rect.aspect_ratio());
        let cut = if have > want { vec2((1.0 - want / have) / 2.0, 0.0) } else { vec2(0.0, (1.0 - have / want) / 2.0) };
        // Faces are in the upper part of tall pictures.
        let top = cut.y * if have < 0.9 { 0.5 } else { 1.0 };
        let uv = Rect::from_min_max(pos2(cut.x, top), pos2(1.0 - cut.x, 1.0 - 2.0 * cut.y + top));
        egui::Image::new(&t).uv(uv).corner_radius(radius).paint_at(ui, rect);
    }

    fn sweep(&self, ui: &Ui, rect: Rect, radius: u8) {
        let all = Rect::from_min_max(pos2(0.02, 0.02), pos2(0.98, 0.98));
        ui.painter().add(egui::epaint::RectShape::filled(rect, radius, Color32::WHITE).with_texture(self.gradient.id(), all));
    }

    /// The one button that matters most.
    fn primary(&self, ui: &mut Ui, text: &str, size: Vec2, on: bool) -> bool {
        let (rect, r) = ui.allocate_exact_size(size, if on { Sense::click() } else { Sense::hover() });
        r.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, on, text));
        if on {
            self.sweep(ui, rect, 10);
            if r.hovered() || r.has_focus() {
                ui.painter().rect_stroke(rect, 10, Stroke::new(2.0, self.p.text), egui::StrokeKind::Inside);
            }
        } else {
            ui.painter().rect_filled(rect, 10, self.p.raised);
        }
        ui.painter().text(rect.center(), Align2::CENTER_CENTER, text, strong(16.0), if on { INK } else { self.p.muted });
        r.clicked()
    }

    fn icon_button(&self, ui: &mut Ui, symbol: &str, name: &str) -> Response {
        let (rect, r) = ui.allocate_exact_size(Vec2::splat(34.0), Sense::click());
        r.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, true, name));
        let lit = r.hovered() || r.has_focus();
        if lit {
            ui.painter().rect_filled(rect, 8, self.p.hover);
        }
        let color = if lit { self.p.text } else { self.p.muted };
        ui.painter().text(rect.center(), Align2::CENTER_CENTER, symbol, FontId::proportional(16.0), color);
        r.on_hover_text(name)
    }

    fn open_link(&mut self, text: &str) {
        let clean = |w: &str| w.trim_matches(|c| "\"'<>,;".contains(c)).to_string();
        let mut links: Vec<String> = text.split_whitespace().map(clean).filter(|w| w.starts_with("http")).collect();
        links.dedup();
        self.edited = None;
        self.page = Page::Downloads;
        if links.len() > 1 {
            self.close_link();
            self.many = links;
            return;
        }
        let text = links.pop().unwrap_or_else(|| clean(text.trim()));
        self.many.clear();
        self.link = text.clone();
        if text.is_empty() || text.contains(char::is_whitespace) || !text.contains('.') {
            self.look = None;
            return;
        }
        let url = if text.contains("://") { text } else { format!("https://{text}") };
        if self.look.as_ref().is_some_and(|l| l.url == url) {
            return;
        }
        let answer: Slot<_> = Arc::default();
        let slot = answer.clone();
        self.core.look_up(url.clone(), move |r| *slot.lock().unwrap() = Some(r));
        self.look = Some(Look { url, answer, picked: None, custom: None });
    }

    fn close_link(&mut self) {
        self.link.clear();
        self.many.clear();
        self.look = None;
        self.edited = None;
    }

    // ---- the side

    fn side(&mut self, ui: &mut Ui) {
        ui.add_space(4.0);
        ui.horizontal(|ui| {
            ui.add(egui::Image::new(&self.logo).fit_to_exact_size(Vec2::splat(36.0)));
            ui.add_space(2.0);
            ui.label(RichText::new("Swoop").font(strong(24.0)));
        });
        ui.add_space(22.0);
        let active = self.core.jobs().iter().filter(|j| !j.state().is_over()).count();
        for (page, symbol, name, count) in
            [(Page::Downloads, icon::DOWNLOAD, "Downloads", active), (Page::Settings, icon::SETTINGS, "Settings", 0)]
        {
            let (rect, r) = ui.allocate_exact_size(vec2(ui.available_width(), 42.0), Sense::click());
            r.widget_info(|| egui::WidgetInfo::selected(egui::Role::Tab, true, self.page == page, name));
            let on = self.page == page;
            if on || r.hovered() || r.has_focus() {
                ui.painter().rect_filled(rect, 10, if on { self.p.raised } else { self.p.card });
            }
            let color = if on { self.p.text } else { self.p.muted };
            let left = rect.left_center();
            let tint = if on { self.p.accent } else { color };
            ui.painter().text(left + vec2(22.0, 0.0), Align2::CENTER_CENTER, symbol, FontId::proportional(17.0), tint);
            ui.painter().text(left + vec2(42.0, 0.0), Align2::LEFT_CENTER, name, strong(15.5), color);
            if count > 0 {
                let badge = Rect::from_center_size(rect.right_center() - vec2(22.0, 0.0), vec2(26.0, 22.0));
                self.sweep(ui, badge, 11);
                ui.painter().text(badge.center(), Align2::CENTER_CENTER, count, strong(13.0), INK);
            }
            if r.clicked() {
                self.page = page;
                self.stop_capture();
            }
        }

        ui.with_layout(Layout::bottom_up(Align::LEFT), |ui| {
            ui.horizontal(|ui| {
                let light = self.core.settings().light;
                let (symbol, name) = if light { (icon::MOON, "Dark colours") } else { (icon::SUN, "Light colours") };
                if self.icon_button(ui, symbol, name).clicked() {
                    self.core.change(|s| s.light = !light);
                }
                if self.icon_button(ui, icon::FOLDER, "Open the download folder").clicked() {
                    win::open(&self.core.settings().folder);
                }
            });
            ui.add_space(8.0);
            let muted = |t: String| egui::Label::new(RichText::new(t).color(self.p.muted).size(13.5)).wrap();
            match self.core.hotkey_problem.lock().unwrap().clone() {
                _ if cfg!(not(windows)) => ui.add(muted(String::new())),
                Some(p) => ui.add(egui::Label::new(RichText::new(p).color(self.p.bad).size(13.5)).wrap()),
                None => ui.add(muted(format!("Hold {} over a video in your browser", self.core.settings().hotkey.label()))),
            };
            let speed: u64 = self.core.jobs().iter().filter(|j| j.state() == State::Downloading).map(|j| j.speed()).sum();
            if speed > 0 {
                ui.add_space(10.0);
                ui.label(RichText::new(format!("{}/s", size_text(speed))).font(strong(22.0)));
            }
        });
    }

    // ---- adding something

    fn top(&mut self, ui: &mut Ui) {
        let mut go = false;
        Frame::new().fill(self.p.card).corner_radius(CornerRadius::same(14)).inner_margin(Margin::same(8)).show(ui, |ui| {
            ui.horizontal(|ui| {
                ui.set_height(42.0);
                ui.add_space(6.0);
                ui.label(RichText::new(icon::LINK).size(18.0).color(self.p.muted));
                let field = egui::TextEdit::singleline(&mut self.link)
                    .hint_text(RichText::new("Paste one or more video links").color(self.p.muted))
                    .font(FontId::proportional(17.0))
                    .frame(Frame::new())
                    .margin(Margin::symmetric(4, 10))
                    .align(egui::Align2::LEFT_CENTER)
                    .desired_width(ui.available_width() - 124.0 - 34.0 - 20.0);
                let r = ui.add(field);
                let pasted = ui.input(|i| i.events.iter().find_map(|e| match e { egui::Event::Paste(t) => Some(t.clone()), _ => None }));
                // A paste works wherever the focus is, except in another text field.
                let elsewhere = ui.memory(|m| m.focused().is_some()) && !r.has_focus() && ui.ctx().egui_wants_keyboard_input();
                let button = self.icon_button(ui, icon::PASTE, "Paste").clicked();
                if let Some(t) = pasted.filter(|_| !elsewhere).or_else(|| win::clipboard().filter(|_| button)) {
                    self.open_link(&t);
                } else if r.changed() {
                    self.edited = Some(Instant::now());
                }
                let enter = r.lost_focus() && ui.input(|i| i.key_pressed(Key::Enter));
                let (text, ready) = self.offer();
                go = self.primary(ui, &text, vec2(124.0, 42.0), ready) || (enter && ready);
            });
        });
        if let Some(t) = self.edited {
            if t.elapsed() > Duration::from_millis(400) {
                let t = self.link.clone();
                self.open_link(&t);
            } else {
                ui.ctx().request_repaint_after(Duration::from_millis(100));
            }
        }
        if go {
            let t = self.link.clone();
            if self.many.is_empty() {
                self.open_link(&t);
            }
            self.take();
            self.close_link();
        }
    }

    /// What the Download button says, and whether there is something to download.
    fn offer(&self) -> (String, bool) {
        let plain = "Download".to_string();
        let Some(look) = self.look.as_ref().filter(|_| self.edited.is_none()) else {
            return (plain, !self.link.trim().is_empty() || !self.many.is_empty());
        };
        match (&look.picked, &look.custom) {
            (Some(p), _) => (format!("Download {}", p.len()), !p.is_empty()),
            (_, Some(c)) => (plain, c.cut().is_ok()),
            _ => (plain, true),
        }
    }

    /// Download what is open, the way it was asked for. A link that is still being looked up comes in the usual quality.
    fn take(&mut self) {
        let settings = self.core.settings();
        for url in std::mem::take(&mut self.many) {
            self.core.download(&url, settings.quality, false);
        }
        let Some(look) = self.look.take() else { return };
        let answer = look.answer.lock().unwrap().clone();
        match answer {
            Some(Ok(r)) if r.entries.len() > 1 => {
                let mut which: Vec<usize> = look.picked.map_or_else(|| (0..r.entries.len()).collect(), |p| p.into_iter().collect());
                which.sort_unstable();
                self.core.download_some(&r, which, self.list_quality, false);
            }
            Some(Ok(r)) if r.entries.first().is_some_and(|e| e.media.is_some()) => {
                let m = r.entries[0].media.as_ref().expect("just checked");
                let want = look.custom.unwrap_or_else(|| Custom::new(m, &settings));
                self.core.download_one(&r, want.quality, want.folder.clone(), want.extras(&m.title));
            }
            _ => self.core.download(&look.url, settings.quality, false),
        }
    }

    fn preview(&mut self, ui: &mut Ui) {
        if self.look.is_none() && self.many.is_empty() {
            return;
        }
        ui.add_space(12.0);
        Frame::new().fill(self.p.card).corner_radius(CornerRadius::same(14)).inner_margin(Margin::same(16)).show(ui, |ui| {
            ui.set_width(ui.available_width());
            let Some(look) = &self.look else {
                ui.horizontal(|ui| {
                    ui.label(RichText::new(format!("{} links", self.many.len())).font(strong(19.0)));
                    let q = self.core.settings().quality.label();
                    ui.label(RichText::new(format!("Download gets all of them in your usual quality ({q}).")).color(self.p.muted));
                });
                return;
            };
            let (url, answer) = (look.url.clone(), look.answer.lock().unwrap().clone());
            match answer {
                None => {
                    ui.horizontal(|ui| {
                        ui.add(egui::Spinner::new().color(self.p.accent));
                        ui.label("Looking for formats");
                    });
                }
                Some(Err(e)) => {
                    ui.label(RichText::new("This link can't be downloaded").font(strong(17.0)).color(self.p.bad));
                    ui.label(RichText::new(e).color(self.p.muted));
                }
                Some(Ok(r)) if r.entries.len() > 1 => self.list(ui, &r),
                Some(Ok(r)) => self.single(ui, &url, &r),
            }
        });
    }

    /// Most people only want the video, so this shows what they get and one choice. The rest waits behind a button.
    fn single(&mut self, ui: &mut Ui, url: &str, r: &Arc<Resolved>) {
        let Some(m) = r.entries.first().and_then(|e| e.media.clone()) else { return };
        let settings = self.core.settings();
        let mut want = self.look.as_mut().and_then(|l| l.custom.take()).unwrap_or_else(|| Custom::new(&m, &settings));
        let mut playlist = None;
        ui.horizontal_top(|ui| {
            let (rect, _) = ui.allocate_exact_size(vec2(200.0, 112.0), Sense::hover());
            self.picture(ui, rect, r.entries[0].thumb.as_deref(), 10);
            if r.entries[0].thumb.is_none() {
                ui.painter().text(rect.center(), Align2::CENTER_CENTER, icon::VIDEO, FontId::proportional(40.0), self.p.muted);
            }
            if let Some(t) = m.meta.duration.map(time_text) {
                let g = ui.painter().layout_no_wrap(t, strong(13.0), Color32::WHITE);
                let tag = Rect::from_min_size(rect.right_bottom() - g.size() - vec2(18.0, 12.0), g.size() + vec2(12.0, 6.0));
                ui.painter().rect_filled(tag, 5, Color32::from_black_alpha(190));
                ui.painter().galley(tag.min + vec2(6.0, 3.0), g, Color32::WHITE);
            }
            ui.add_space(8.0);
            ui.vertical(|ui| {
                ui.add(egui::Label::new(RichText::new(&m.title).font(strong(20.0))).truncate());
                ui.add(egui::Label::new(RichText::new(facts(&m)).color(self.p.muted)).truncate());
                ui.add_space(12.0);
                ui.horizontal(|ui| {
                    self.choice(ui, &m, &mut want, settings.quality);
                    if let Some(id) = list_id(url) {
                        if ui.add(egui::Button::new("Whole playlist").min_size(vec2(0.0, 38.0))).clicked() {
                            playlist = Some(format!("https://www.youtube.com/playlist?list={id}"));
                        }
                    }
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        let open = settings.more_options;
                        let text = if open { format!("Fewer options {}", icon::LESS) } else { format!("More options {}", icon::MORE) };
                        let b = egui::Button::new(RichText::new(text).color(self.p.muted)).fill(Color32::TRANSPARENT);
                        if ui.add(b.min_size(vec2(0.0, 38.0))).clicked() {
                            self.core.change(|s| s.more_options = !open);
                        }
                    });
                });
            });
        });
        // A mistake in there has to stay in sight, because it stops the download.
        if settings.more_options || want.cut().is_err() {
            ui.add_space(12.0);
            self.wishes(ui, &m, &mut want);
        }
        if let Some(l) = self.look.as_mut().filter(|l| l.url == url) {
            l.custom = Some(want);
        }
        if let Some(p) = playlist {
            self.open_link(&p);
        }
    }

    /// Video or sound, and how good.
    fn choice(&mut self, ui: &mut Ui, m: &MediaManifest, want: &mut Custom, preferred: Quality) {
        let all = offers(m);
        let is_sound = |q: Quality| q.parts().0;
        let is_video = |q: Quality| matches!(q, Quality::Best | Quality::Height(_));
        if !m.is_photo() {
            Frame::new().fill(self.p.ground).corner_radius(CornerRadius::same(10)).inner_margin(Margin::same(3)).show(ui, |ui| {
                ui.spacing_mut().item_spacing.x = 2.0;
                for (name, sound) in [("Video", false), ("Audio", true)] {
                    let fits = |q: Quality| if sound { is_sound(q) } else { is_video(q) };
                    let on = fits(want.quality);
                    let text = RichText::new(name).font(strong(15.0)).color(if on { self.p.text } else { self.p.muted });
                    let b = egui::Button::new(text).fill(if on { self.p.hover } else { Color32::TRANSPARENT }).min_size(vec2(70.0, 32.0));
                    let r = ui.add(b);
                    r.widget_info(|| egui::WidgetInfo::selected(egui::Role::RadioButton, true, on, name));
                    if r.clicked() && !on {
                        let some: Vec<_> = all.iter().filter(|(q, _)| fits(*q)).cloned().collect();
                        want.quality = usual(&some, preferred);
                    }
                }
            });
        }
        let cut = !matches!(want.cut(), Ok(None));
        let text = |q: Quality, label: &str| {
            let mut t = egui::text::LayoutJob::default();
            let part = |font_id, color| egui::TextFormat { font_id, color, valign: Align::Center, ..Default::default() };
            t.append(label, 0.0, part(strong(15.0), self.p.text));
            // The size of a part is not known.
            if let Some(s) = size_for(m, q).filter(|_| !cut) {
                t.append(&size_text(s), 8.0, part(FontId::proportional(13.0), self.p.muted));
            }
            t
        };
        let sound = is_sound(want.quality);
        let same: Vec<_> = all.iter().filter(|(q, _)| if sound { is_sound(*q) } else { is_video(*q) }).collect();
        let label = all.iter().find(|(q, _)| *q == want.quality).map_or_else(|| want.quality.label(), |(_, l)| l.clone());
        ui.spacing_mut().interact_size.y = 38.0;
        let shown = text(want.quality, &label);
        if same.len() < 2 {
            ui.label(shown);
            return;
        }
        let list = egui::ComboBox::from_id_salt("format").selected_text(shown).width(150.0).height(340.0).show_ui(ui, |ui| {
            ui.spacing_mut().interact_size.y = 32.0;
            for (q, label) in same {
                ui.selectable_value(&mut want.quality, *q, text(*q, label));
            }
        });
        list.response.widget_info(|| egui::WidgetInfo::labeled(egui::Role::ComboBox, true, format!("Quality, {label}")));
    }

    /// Name, folder, languages and the part to keep.
    fn wishes(&mut self, ui: &mut Ui, m: &MediaManifest, want: &mut Custom) {
        let p = self.p;
        let label = |ui: &mut Ui, t: &str| {
            let (rect, _) = ui.allocate_exact_size(vec2(66.0, 32.0), Sense::hover());
            ui.painter().text(rect.left_center(), Align2::LEFT_CENTER, t, FontId::proportional(14.0), p.muted);
        };
        fn field(text: &mut String, width: f32) -> egui::TextEdit<'_> {
            egui::TextEdit::singleline(text).desired_width(width).margin(Margin::symmetric(10, 7))
        }
        ui.horizontal(|ui| {
            label(ui, "Name");
            let name = ui.add(field(&mut want.name, ui.available_width() - 4.0));
            name.widget_info(|| egui::WidgetInfo::labeled(egui::Role::TextInput, true, "Name"));
        });
        ui.horizontal(|ui| {
            label(ui, "Folder");
            if ui.button("Change").clicked() {
                if let Some(f) = rfd::FileDialog::new().set_directory(&want.folder).pick_folder() {
                    want.folder = f;
                }
            }
            ui.add(egui::Label::new(RichText::new(want.folder.display().to_string()).size(14.0)).truncate());
        });
        if m.is_photo() {
            return;
        }
        let dubs: Vec<String> = m.dubs.iter().filter_map(|d| d.language.clone()).collect();
        if !dubs.is_empty() || !m.subtitles.is_empty() {
            ui.horizontal(|ui| {
                label(ui, "Include");
                let all: Vec<String> = hyper_dl::subtitles::choose(&m.subtitles, "all").iter().map(|s| s.language.clone()).collect();
                let generated: Vec<String> = m.subtitles.iter().map(|s| s.language.clone()).filter(|l| !all.contains(l)).collect();
                for (name, there, chosen) in [("Subtitles", [all, generated].concat(), &mut want.subtitles), ("Dubs", dubs, &mut want.dubs)] {
                    if !there.is_empty() {
                        languages(ui, name, &there, chosen);
                    }
                }
            });
        }
        ui.horizontal(|ui| {
            label(ui, "Only from");
            ui.add(field(&mut want.from, 62.0).hint_text("0:00"));
            ui.label(RichText::new("to").color(p.muted));
            let end = m.meta.duration.map(time_text).unwrap_or_else(|| "end".into());
            ui.add(field(&mut want.to, 62.0).hint_text(end));
            if let Err(e) = want.cut() {
                ui.label(RichText::new(e).color(p.bad));
            }
        });
        let alone: Vec<_> = offers(m).into_iter().filter(|(q, _)| matches!(q, Quality::Cover | Quality::Subtitles)).collect();
        if !alone.is_empty() {
            ui.horizontal(|ui| {
                label(ui, "Save just");
                for (q, name) in alone {
                    let on = want.quality == q;
                    let b = egui::Button::new(name).fill(if on { p.hover } else { p.raised });
                    if ui.add(b.stroke(if on { Stroke::new(1.5, p.accent) } else { Stroke::NONE })).clicked() {
                        want.quality = if on { usual(&offers(m), self.core.settings().quality) } else { q };
                    }
                }
            });
        }
    }

    fn list(&mut self, ui: &mut Ui, r: &Arc<Resolved>) {
        let n = r.entries.len();
        let mut picked = self.look.as_mut().and_then(|l| l.picked.take()).unwrap_or_else(|| (0..n).collect());
        ui.horizontal(|ui| {
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                quality_box(ui, "list-quality", &mut self.list_quality);
                if ui.button(if picked.len() == n { "Select none" } else { "Select all" }).clicked() {
                    picked = if picked.len() == n { HashSet::new() } else { (0..n).collect() };
                }
                ui.with_layout(Layout::left_to_right(Align::Center), |ui| {
                    ui.add(egui::Label::new(RichText::new(&r.title).font(strong(19.0))).truncate());
                });
            });
        });
        ui.add_space(6.0);
        let height = (ui.ctx().content_rect().height() * 0.42).min(n as f32 * 50.0);
        ScrollArea::vertical().id_salt("entries").max_height(height).auto_shrink([false, true]).show_rows(ui, 44.0, n, |ui, rows| {
            for i in rows {
                let e = &r.entries[i];
                let (rect, resp) = ui.allocate_exact_size(vec2(ui.available_width(), 44.0), Sense::click());
                let on = picked.contains(&i);
                resp.widget_info(|| egui::WidgetInfo::selected(egui::Role::CheckBox, true, on, &e.title));
                if resp.hovered() || resp.has_focus() {
                    ui.painter().rect_filled(rect, 8, self.p.raised);
                }
                let check = Rect::from_center_size(rect.left_center() + vec2(18.0, 0.0), Vec2::splat(20.0));
                if on {
                    self.sweep(ui, check, 6);
                    ui.painter().text(check.center(), Align2::CENTER_CENTER, icon::CHECK, FontId::proportional(13.0), INK);
                } else {
                    ui.painter().rect_stroke(check, 6, Stroke::new(1.5, self.p.muted), egui::StrokeKind::Inside);
                }
                let thumb = Rect::from_min_size(rect.min + vec2(42.0, 4.0), vec2(64.0, 36.0));
                self.picture(ui, thumb, e.thumb.as_deref(), 5);
                let time = e.duration.map(time_text).unwrap_or_default();
                ui.painter().text(rect.right_center() - vec2(12.0, 0.0), Align2::RIGHT_CENTER, time, FontId::proportional(14.0), self.p.muted);
                let place = Rect::from_min_max(pos2(thumb.right() + 12.0, rect.top()), pos2(rect.right() - 72.0, rect.bottom()));
                line(ui, place, &e.title, FontId::proportional(15.5), self.p.text);
                if resp.clicked() && !picked.remove(&i) {
                    picked.insert(i);
                }
            }
        });
        if let Some(l) = &mut self.look {
            l.picked = Some(picked);
        }
    }

    // ---- things to know

    /// A card with something to decide. Only the most important one is shown.
    fn notice(&mut self, ui: &mut Ui) {
        let s = self.core.settings();
        let update = self.core.update.lock().unwrap().clone();
        let helpers = self.core.helpers();
        if let Helpers::Getting(name, done) = helpers {
            let what = if name == "ffmpeg" { "ffmpeg, which joins picture and sound" } else { "yt-dlp, which opens more sites" };
            let text = format!("Getting {what}. This happens only once, and you can already paste links.");
            self.card(ui, "Setting up", &text, |ui, me| {
                ui.label(RichText::new(format!("{:.0}%", done * 100.0)).font(strong(15.0)));
                let (rect, _) = ui.allocate_exact_size(vec2(130.0, 6.0), Sense::hover());
                ui.painter().rect_filled(rect, 3, me.p.raised);
                me.sweep(ui, Rect::from_min_size(rect.min, vec2((130.0 * done).max(6.0), 6.0)), 3);
            });
        } else if let Helpers::Failed(why) = helpers {
            let text = format!("Without it some videos can't be saved. Check your connection. ({why})");
            self.card(ui, "Swoop could not finish setting up", &text, |ui, me| {
                if ui.button("Try again").clicked() {
                    me.core.try_helpers.notify_one();
                }
            });
        } else if let Some((version, page)) = update {
            self.card(ui, &format!("Swoop {version} is out"), "Download it and open it. It replaces this version.", |ui, me| {
                if ui.button("Get it").clicked() {
                    ui.ctx().open_url(egui::OpenUrl::new_tab(&page));
                }
                if ui.button("Later").clicked() {
                    *me.core.update.lock().unwrap() = None;
                }
            });
        } else if online::counts() && !s.count_notice_seen {
            let text = "Once a day Swoop fetches a tiny file from GitHub, so that your system (like \"windows\") is counted. No name, no id, \
                        nothing about what you download.";
            self.card(ui, "Help count how many people use Swoop", text, |ui, me| {
                if ui.button("Fine").clicked() {
                    me.core.change(|s| s.count_notice_seen = true);
                }
                if ui.button("Don't count me").clicked() {
                    me.core.change(|s| (s.count_notice_seen, s.be_counted) = (true, false));
                }
            });
        } else {
            self.offer_install(ui, &s);
        }
    }

    #[cfg(not(windows))]
    fn offer_install(&mut self, _: &mut Ui, _: &Settings) {}

    #[cfg(windows)]
    fn offer_install(&mut self, ui: &mut Ui, s: &Settings) {
        if s.no_install || Settings::is_separate() || install::is_installed_copy() {
            return;
        }
        let update = install::is_installed();
        let (title, text) = if update {
            ("Update the installed Swoop?", "This is another copy than the one in your Start menu.")
        } else {
            ("Install Swoop?", "Puts it into your Start menu, so that Windows search finds it. You can remove it like any app.")
        };
        let text = self.install_problem.clone().unwrap_or_else(|| text.into());
        self.card(ui, title, &text, |ui, me| {
            if ui.button(if update { "Update" } else { "Install" }).clicked() {
                match install::install().and_then(|exe| install::hand_over(&exe)) {
                    Ok(()) => {
                        me.core.cancel_all();
                        std::thread::sleep(Duration::from_millis(300));
                        std::process::exit(0);
                    }
                    Err(e) => me.install_problem = Some(format!("That did not work: {e}")),
                }
            }
            if ui.button("Not now").clicked() {
                me.core.change(|s| s.no_install = true);
            }
        });
    }

    fn card(&mut self, ui: &mut Ui, title: &str, text: &str, buttons: impl FnOnce(&mut Ui, &mut Self)) {
        let p = self.p;
        let edge = Stroke::new(1.0, p.accent);
        Frame::new().fill(p.card).stroke(edge).corner_radius(CornerRadius::same(12)).inner_margin(Margin::symmetric(16, 12)).show(ui, |ui| {
            ui.horizontal(|ui| {
                ui.set_width(ui.available_width());
                ui.label(RichText::new(icon::INFO).size(22.0).color(p.accent));
                ui.vertical(|ui| {
                    ui.set_width((ui.available_width() - 260.0).max(160.0));
                    ui.label(RichText::new(title).font(strong(15.5)));
                    ui.add(egui::Label::new(RichText::new(text).size(14.0)).wrap());
                });
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| buttons(ui, self));
            });
        });
        ui.add_space(12.0);
    }

    // ---- the queue

    fn queue(&mut self, ui: &mut Ui) {
        let all = self.core.jobs();
        if all.is_empty() {
            if self.look.is_none() && self.many.is_empty() {
                self.welcome(ui);
            }
            return;
        }
        let states: Vec<State> = all.iter().map(|j| j.state()).collect();
        let count = |f: Filter| states.iter().filter(|s| f.fits(s)).count();
        ui.horizontal(|ui| {
            for (f, name) in [(Filter::All, "All"), (Filter::Active, "Active"), (Filter::Finished, "Finished"), (Filter::Failed, "Stopped")] {
                let n = count(f);
                if n == 0 && f != Filter::All && f != self.filter {
                    continue;
                }
                let on = self.filter == f;
                let color = if on { self.p.text } else { self.p.muted };
                let text = RichText::new(format!("{name} {n}")).font(strong(14.5)).color(color);
                let b = egui::Button::new(text).fill(if on { self.p.raised } else { Color32::TRANSPARENT });
                if ui.add(b).clicked() {
                    self.filter = f;
                }
            }
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if count(Filter::All) > count(Filter::Active) && self.icon_button(ui, icon::CLEAR, "Clear the list. Your files stay").clicked() {
                    self.core.clear_finished();
                }
                if count(Filter::Active) > 1 {
                    if self.icon_button(ui, icon::CLOSE, "Stop all").clicked() {
                        self.core.cancel_all();
                    }
                    let paused = all.iter().any(|j| !j.state().is_over() && j.is_paused());
                    let (symbol, name) = if paused { (icon::PLAY, "Resume all") } else { (icon::PAUSE, "Pause all") };
                    if self.icon_button(ui, symbol, name).clicked() {
                        self.core.pause_all(!paused);
                    }
                }
                if all.len() > 5 {
                    Frame::new().fill(self.p.card).corner_radius(CornerRadius::same(8)).inner_margin(Margin::symmetric(10, 4)).show(ui, |ui| {
                        let hint = RichText::new("Search").color(self.p.muted);
                        ui.add(egui::TextEdit::singleline(&mut self.search).hint_text(hint).frame(Frame::new()).desired_width(150.0));
                        ui.label(RichText::new(icon::SEARCH).color(self.p.muted));
                    });
                } else {
                    self.search.clear();
                }
            });
        });
        ui.add_space(6.0);
        let wanted = self.search.trim().to_lowercase();
        let fits = |j: &Arc<Job>, s: &State| self.filter.fits(s) && (wanted.is_empty() || j.title().to_lowercase().contains(&wanted));
        let shown: Vec<_> = all.iter().zip(&states).filter(|(j, s)| fits(j, s)).map(|(j, _)| j.clone()).collect();
        if shown.is_empty() {
            ui.label(RichText::new("Nothing here").color(self.p.muted));
        }
        ScrollArea::vertical().id_salt("queue").auto_shrink([false, false]).show_rows(ui, 78.0, shown.len(), |ui, rows| {
            for j in &shown[rows] {
                self.row(ui, j);
            }
        });
    }

    fn welcome(&mut self, ui: &mut Ui) {
        ui.add_space((ui.available_height() * 0.16).max(8.0));
        ui.label(RichText::new("Get a video").font(strong(22.0)));
        ui.add_space(12.0);
        let paste = (icon::PASTE, "Paste a link".to_string(), format!("Copy the address of a video and press {}+V here. Several at once are fine.", if cfg!(target_os = "macos") { "Cmd" } else { "Ctrl" }));
        let key = self.core.settings().hotkey.label();
        let wheel = (icon::WHEEL, format!("Hold {key}"), "Point at a video in your browser, hold the keys, move to a format and let go.".to_string());
        let ways = if cfg!(windows) { vec![paste, wheel] } else { vec![paste] };
        for (symbol, name, text) in ways {
            Frame::new().fill(self.p.card).corner_radius(CornerRadius::same(12)).inner_margin(Margin::symmetric(18, 14)).show(ui, |ui| {
                ui.horizontal(|ui| {
                    ui.set_width(ui.available_width());
                    ui.label(RichText::new(symbol).size(24.0).color(self.p.accent));
                    ui.add_space(8.0);
                    ui.vertical(|ui| {
                        ui.label(RichText::new(name).font(strong(16.5)));
                        ui.label(RichText::new(text).color(self.p.muted));
                    });
                });
            });
        }
    }

    fn row(&mut self, ui: &mut Ui, j: &Arc<Job>) {
        let (rect, whole) = ui.allocate_exact_size(vec2(ui.available_width(), 78.0), Sense::click());
        let state = j.state();
        let over = whole.hovered() || whole.contains_pointer();
        ui.painter().rect_filled(rect, 12, self.p.card);
        let thumb = Rect::from_min_size(rect.min + vec2(10.0, 10.0), vec2(103.0, 58.0));
        self.picture(ui, thumb, j.thumb().as_deref(), 7);

        let mut b = ui.new_child(egui::UiBuilder::new().max_rect(rect.shrink2(vec2(12.0, 0.0))).layout(Layout::right_to_left(Align::Center)));
        b.spacing_mut().item_spacing.x = 4.0;
        match &state {
            State::Done(p) => {
                if over {
                    if self.icon_button(&mut b, icon::DELETE, "Move the file to the recycle bin").clicked() {
                        self.core.delete(j);
                    }
                    if self.icon_button(&mut b, icon::LINK, "Copy the link").clicked() {
                        b.ctx().copy_text(j.url.clone());
                    }
                }
                if self.icon_button(&mut b, icon::FOLDER, "Show in folder").clicked() {
                    win::reveal(p);
                }
                if self.icon_button(&mut b, icon::PLAY, "Open").clicked() || whole.double_clicked() {
                    win::open(p);
                }
            }
            State::Failed(_) | State::Cancelled => {
                if self.icon_button(&mut b, icon::CLOSE, "Remove from the list").clicked() {
                    self.core.remove(j);
                }
                if self.icon_button(&mut b, icon::RETRY, "Try again").clicked() {
                    self.core.retry(j);
                }
            }
            _ => {
                if self.icon_button(&mut b, icon::CLOSE, "Stop").clicked() {
                    self.core.cancel(j);
                }
                let paused = j.is_paused();
                if paused || j.can_pause() {
                    let (symbol, name) = if paused { (icon::PLAY, "Resume") } else { (icon::PAUSE, "Pause") };
                    if self.icon_button(&mut b, symbol, name).clicked() {
                        j.pause(!paused);
                    }
                }
            }
        }
        let right = b.min_rect().left() - 12.0;

        let (done, total) = j.bytes();
        let (detail, color) = match &state {
            _ if j.is_paused() && !state.is_over() => (format!("Paused at {:.0}%", j.fraction() * 100.0), self.p.accent),
            State::LookingUp => ("Looking it up".to_string(), self.p.muted),
            State::Waiting if matches!(self.core.helpers(), Helpers::Getting("ffmpeg", _)) => ("Starts when Swoop is set up".into(), self.p.muted),
            State::Waiting => ("Waiting for its turn".into(), self.p.muted),
            State::Downloading => {
                let mut s = format!("{:.0}%, {} of {}", j.fraction() * 100.0, size_text(done), size_text(total));
                if j.speed() > 0 {
                    s += &format!(", {}/s, {} left", size_text(j.speed()), time_text(total.saturating_sub(done) as f64 / j.speed() as f64));
                }
                (s, self.p.muted)
            }
            State::Finishing => ("Putting the file together".into(), self.p.muted),
            State::Done(_) => (size_text(done), self.p.muted),
            State::Failed(e) => (e.lines().next().unwrap_or("").into(), self.p.bad),
            State::Cancelled => ("Stopped".into(), self.p.muted),
        };
        let note = j.note();
        let detail = match &state {
            State::Failed(_) => detail,
            _ if note.is_empty() => format!("{}   {detail}", j.quality.label()),
            _ => format!("{}   {detail} ({note})", j.quality.label()),
        };
        let left = thumb.right() + 14.0;
        let busy = !state.is_over();
        let y = rect.top() + if busy { 9.0 } else { 15.0 };
        line(ui, Rect::from_min_max(pos2(left, y), pos2(right, y + 24.0)), &j.title(), strong(15.5), self.p.text);
        let low = Rect::from_min_max(pos2(left, y + 24.0), pos2(right, y + 46.0));
        line(ui, low, &detail, FontId::proportional(14.0), color);
        if busy {
            let bar = Rect::from_min_max(pos2(left, y + 51.0), pos2(right, y + 56.0));
            ui.painter().rect_filled(bar, 3, self.p.raised);
            let mut part = bar;
            part.set_width((bar.width() * j.fraction()).max(5.0));
            self.sweep(ui, part, 3);
        }
        if let State::Failed(e) = &state {
            whole.on_hover_text(e);
        }
    }

    // ---- settings

    fn stop_capture(&mut self) {
        #[cfg(windows)]
        if self.capturing.take().is_some() {
            wheel::rebind();
        }
    }

    fn settings(&mut self, ui: &mut Ui) {
        let old = self.core.settings();
        let mut s = old.clone();
        ScrollArea::vertical().id_salt("settings").auto_shrink([false, false]).show(ui, |ui| {
            self.heading(ui, "Browser");
            #[cfg(windows)]
            self.wheel_settings(ui, &mut s);
            self.cookie_settings(ui, &mut s);
            self.heading(ui, "Downloads");
            self.download_settings(ui, &mut s);
            self.heading(ui, "App");
            let p = self.p;
            #[cfg(windows)]
            option(ui, p, "Start with Windows", "Waits in the tray so the wheel always works.", |ui| {
                if toggle(ui, p, &mut s.start_with_windows, "Start with Windows").changed() && !win::start_with_windows(s.start_with_windows) {
                    s.start_with_windows = false;
                }
            });
            option(ui, p, "Light colours", "", |ui| {
                toggle(ui, p, &mut s.light, "Light colours");
            });
            if online::counts() {
                option(ui, p, "Be counted", "Once a day, counts your system (like \"windows\") on GitHub. Nothing that could tell who you are.", |ui| {
                    toggle(ui, p, &mut s.be_counted, "Be counted");
                });
            }
            ui.add_space(8.0);
            let mut about = format!("Swoop {}", env!("CARGO_PKG_VERSION"));
            if let Some(u) = self.core.users.lock().unwrap().filter(|u| u.month > 0) {
                about += &format!(", used by {} this month and {} today", people(u.month), u.today);
            }
            ui.label(RichText::new(about).color(p.muted).size(13.5));
        });
        #[cfg(windows)]
        let hotkey_changed = s.hotkey != old.hotkey;
        if serde_json::to_string(&s).ok() != serde_json::to_string(&old).ok() {
            self.core.change(|x| *x = s);
        }
        #[cfg(windows)]
        if hotkey_changed {
            wheel::rebind();
        }
    }

    fn heading(&self, ui: &mut Ui, text: &str) {
        ui.add_space(10.0);
        ui.label(RichText::new(text).font(strong(20.0)));
        ui.add_space(4.0);
    }

    #[cfg(windows)]
    fn wheel_settings(&mut self, ui: &mut Ui, s: &mut Settings) {
        let p = self.p;
        let help = self.capturing.filter(|p| !p.is_empty()).unwrap_or("Hold it over a video in your browser, move to a format, let go.");
        option(ui, p, "Wheel key", help, |ui| {
            let text = if self.capturing.is_some() { "Press the new keys".to_string() } else { s.hotkey.label() };
            if ui.button(text).clicked() && self.capturing.is_none() {
                self.capturing = Some("");
                wheel::suspend();
            }
        });
        if self.capturing.is_some() {
            ui.ctx().request_repaint_after(Duration::from_millis(30));
            let focused = ui.input(|i| i.focused);
            match win::pressed() {
                win::Press::Cancel => self.stop_capture(),
                _ if !focused => self.stop_capture(),
                win::Press::Keys(k) if win::needs_modifier(&k) => self.capturing = Some("Add Ctrl or Alt to that key."),
                win::Press::Keys(k) => {
                    s.hotkey = k;
                    self.capturing = None;
                    wheel::rebind();
                }
                win::Press::Nothing => {}
            }
        }
        option(ui, p, "Notice copied links", "Offers to download when you copy a video link. What you copy stays on this computer.", |ui| {
            toggle(ui, p, &mut s.watch_clipboard, "Notice copied links");
        });
    }

    fn cookie_settings(&mut self, ui: &mut Ui, s: &mut Settings) {
        let p = self.p;
        let cookies = match (&self.cookie_note, &s.cookies) {
            (Some(n), _) => n.clone(),
            (_, Some(p)) => p.display().to_string(),
            _ => "For things only you can see, such as Instagram stories and profiles. Export cookies.txt from your browser.".into(),
        };
        option(ui, p, "Login cookies", &cookies, |ui| {
            if ui.button("Choose file").clicked() {
                if let Some(f) = rfd::FileDialog::new().add_filter("cookies.txt", &["txt"]).pick_file() {
                    self.cookie_note = Some(match self.core.engine.use_cookies(f.clone()) {
                        Ok(0) => "There are no valid cookies in that file. Export it again in the Netscape format.".into(),
                        Ok(n) => {
                            s.cookies = Some(f);
                            format!("{n} cookies loaded")
                        }
                        Err(e) => e.to_string(),
                    });
                }
            }
            if s.cookies.is_some() && ui.button("Forget").clicked() {
                s.cookies = None;
                self.cookie_note = Some("They are no longer used after a restart".into());
            }
        });
    }

    fn download_settings(&mut self, ui: &mut Ui, s: &mut Settings) {
        let p = self.p;
        option(ui, p, "Folder", &s.folder.display().to_string(), |ui| {
            if ui.button("Change").clicked() {
                if let Some(f) = rfd::FileDialog::new().set_directory(&s.folder).pick_folder() {
                    s.folder = f;
                }
            }
        });
        option(ui, p, "Usual quality", "What the Download button takes.", |ui| quality_box(ui, "quality", &mut s.quality));
        option(ui, p, "Speed limit", "For all downloads together, in megabytes per second.", |ui| {
            let off = |n: f64, _: std::ops::RangeInclusive<usize>| if n == 0.0 { "Off".to_string() } else { format!("{n:.1} MB/s") };
            ui.add(egui::Slider::new(&mut s.speed_limit, 0.0..=50.0).step_by(0.5).custom_formatter(off));
        });
        option(ui, p, "Files at once", "For playlists, channels and posts with several items.", |ui| {
            ui.add(egui::Slider::new(&mut s.at_once, 1..=16));
        });
        let languages = |text| egui::TextEdit::singleline(text).desired_width(130.0).margin(Margin::symmetric(10, 7)).hint_text("none");
        option(ui, p, "Subtitles in videos", "\"all\", or short names like en,ur. Leave it empty for none.", |ui| {
            ui.add(languages(&mut s.subtitle_languages));
        });
        option(ui, p, "Dubbed sound in videos", "In the same way. Each language adds about 1 MB a minute, and some videos have 20.", |ui| {
            ui.add(languages(&mut s.dub_languages));
        });
        option(ui, p, "Tag files", "Write title, artist, date and cover into each file.", |ui| {
            toggle(ui, p, &mut s.tags, "Tag files");
        });
        option(ui, p, "Save details separately", "Adds the cover as .jpg and description, date, likes and more as .json.", |ui| {
            toggle(ui, p, &mut s.details, "Save details separately");
        });
    }
}

impl eframe::App for Window {
    fn ui(&mut self, ui: &mut Ui, _: &mut eframe::Frame) {
        let light = self.core.settings().light;
        if self.light != Some(light) {
            self.light = Some(light);
            self.p = if light { LIGHT } else { DARK };
            style(ui.ctx(), self.p, light);
            let [r, g, b, _] = self.p.ground.to_array();
            win::title_bar([r, g, b], !light);
            ui.ctx().request_repaint();
        }
        let sent = self.core.inbox.lock().unwrap().take();
        if let Some(url) = sent {
            self.open_link(&url);
        }

        let edge = |fill, x, y| Frame::new().fill(fill).inner_margin(Margin::symmetric(x, y));
        egui::Panel::left("side")
            .exact_size(212.0)
            .resizable(false)
            .show_separator_line(false)
            .frame(edge(self.p.side, 14, 14))
            .show(ui, |ui| self.side(ui));
        egui::CentralPanel::default().frame(edge(self.p.ground, 22, 18)).show(ui, |ui| match self.page {
            Page::Settings => self.settings(ui),
            Page::Downloads => {
                self.notice(ui);
                self.top(ui);
                self.preview(ui);
                ui.add_space(14.0);
                self.queue(ui);
            }
        });
    }
}

fn strong(size: f32) -> FontId {
    FontId::new(size, fonts::strong())
}

/// One line of text, cut off where the space ends.
fn line(ui: &Ui, rect: Rect, text: &str, font: FontId, color: Color32) {
    let mut job = egui::text::LayoutJob::simple_singleline(text.into(), font, color);
    job.wrap = egui::text::TextWrapping::truncate_at_width(rect.width().max(0.0));
    let g = ui.fonts_mut(|f| f.layout_job(job));
    ui.painter().galley(pos2(rect.left(), rect.center().y - g.size().y / 2.0), g, color);
}

/// A menu to tick languages.
fn languages(ui: &mut Ui, name: &str, all: &[String], chosen: &mut HashSet<String>) {
    let n = all.iter().filter(|l| chosen.contains(*l)).count();
    let text = if n == all.len() { format!("{name}: all {n}") } else { format!("{name}: {n} of {}", all.len()) };
    ui.scope(|ui| {
        let menu = egui::containers::menu::MenuButton::new(text);
        let menu = menu.config(egui::containers::menu::MenuConfig::new().close_behavior(egui::PopupCloseBehavior::CloseOnClickOutside));
        menu.ui(ui, |ui| {
            ui.set_min_width(190.0);
            ui.spacing_mut().icon_width = 18.0;
            let edge = Stroke::new(1.0, ui.visuals().weak_text_color());
            ui.visuals_mut().widgets.inactive.bg_stroke = edge;
            if ui.button(if n == all.len() { "None" } else { "All" }).clicked() {
                *chosen = if n == all.len() { HashSet::new() } else { all.iter().cloned().collect() };
            }
            ScrollArea::vertical().max_height(260.0).show(ui, |ui| {
                for l in all {
                    let mut on = chosen.contains(l);
                    let known = language::name(l);
                    let label = if known == *l || !l.contains('-') { known } else { format!("{known} ({l})") };
                    if ui.checkbox(&mut on, label).changed() && !chosen.remove(l) {
                        chosen.insert(l.clone());
                    }
                }
            });
        });
    });
}

fn quality_box(ui: &mut Ui, id: &str, q: &mut Quality) {
    egui::ComboBox::from_id_salt(id).selected_text(q.label()).width(104.0).show_ui(ui, |ui| {
        for x in Quality::DEFAULTS {
            ui.selectable_value(q, x, x.label());
        }
    });
}

fn toggle(ui: &mut Ui, p: Palette, on: &mut bool, name: &str) -> Response {
    let (rect, mut r) = ui.allocate_exact_size(vec2(44.0, 24.0), Sense::click());
    if r.clicked() {
        *on = !*on;
        r.mark_changed();
    }
    r.widget_info(|| egui::WidgetInfo::selected(egui::Role::CheckBox, true, *on, name));
    let t = ui.ctx().animate_bool_responsive(r.id, *on);
    ui.painter().rect_filled(rect, 12, if *on { p.accent } else { p.raised });
    let ring = if r.has_focus() || r.hovered() { p.text } else if *on { p.accent } else { p.muted };
    ui.painter().rect_stroke(rect, 12, Stroke::new(1.5, ring), egui::StrokeKind::Inside);
    let x = egui::lerp(rect.left() + 12.0..=rect.right() - 12.0, t);
    ui.painter().circle_filled(pos2(x, rect.center().y), 7.5, if *on { Color32::WHITE } else { p.muted });
    r
}

fn option(ui: &mut Ui, p: Palette, name: &str, help: &str, control: impl FnOnce(&mut Ui)) {
    Frame::new().fill(p.card).corner_radius(CornerRadius::same(12)).inner_margin(Margin::symmetric(18, 12)).show(ui, |ui| {
        ui.horizontal(|ui| {
            ui.set_width(ui.available_width());
            ui.vertical(|ui| {
                ui.set_width((ui.available_width() - 250.0).max(160.0));
                ui.label(RichText::new(name).font(strong(15.5)));
                if !help.is_empty() {
                    ui.add(egui::Label::new(RichText::new(help).color(p.muted).size(14.0)).wrap());
                }
            });
            ui.with_layout(Layout::right_to_left(Align::Center), control);
        });
    });
}

fn people(n: u64) -> String {
    if n == 1 { "1 person".into() } else { format!("{n} people") }
}

fn facts(m: &MediaManifest) -> String {
    let count = |n: u64| match n {
        0..=999 => n.to_string(),
        1_000..=999_999 => format!("{:.0}K", n as f64 / 1e3),
        _ => format!("{:.1}M", n as f64 / 1e6),
    };
    let artist = m.meta.artist.clone().or_else(|| m.uploader.clone());
    let parts = [
        artist,
        m.meta.album.clone(),
        m.meta.date.clone(),
        m.meta.views.map(|v| format!("{} views", count(v))),
        m.meta.likes.map(|v| format!("{} likes", count(v))),
    ];
    parts.into_iter().flatten().collect::<Vec<_>>().join(", ")
}

/// Every format there is.
pub fn offers(m: &MediaManifest) -> Vec<(Quality, String)> {
    if m.is_photo() {
        return vec![(Quality::Best, "Photo".into())];
    }
    let named = |q: Quality| (q, q.label());
    let mut v: Vec<_> = m.tiers().into_iter().map(|t| named(Quality::Height(t))).collect();
    if v.is_empty() {
        v.push((Quality::Best, "Video".into()));
    }
    v.extend([Quality::M4a, Quality::Mp3].map(named));
    v.extend((!m.covers.is_empty()).then(|| named(Quality::Cover)));
    v.extend((!m.subtitles.is_empty()).then(|| named(Quality::Subtitles)));
    v
}

/// The offer that comes closest to the usual quality.
fn usual(offers: &[(Quality, String)], q: Quality) -> Quality {
    let all = || offers.iter().map(|(q, _)| *q);
    if all().any(|x| x == q) {
        return q;
    }
    let fits = |x: &Quality| matches!((x, q), (Quality::Height(a), Quality::Height(b)) if *a <= b);
    let smallest = || all().filter(|x| matches!(x, Quality::Height(_))).last();
    let near = if matches!(q, Quality::Height(_)) { all().find(fits).or_else(smallest) } else { None };
    near.or_else(|| all().next()).unwrap_or(Quality::Best)
}

/// Download size, when the site says and nothing is converted.
pub fn size_for(m: &MediaManifest, q: Quality) -> Option<u64> {
    let (audio, cap) = q.parts();
    if matches!(q, Quality::Cover | Quality::Mp3 | Quality::Subtitles) { None } else { m.size_of(audio, cap) }
}

fn style(ctx: &egui::Context, p: Palette, light: bool) {
    ctx.set_theme(if light { egui::Theme::Light } else { egui::Theme::Dark });
    ctx.all_styles_mut(|s| {
        use egui::TextStyle::*;
        s.text_styles = [(Small, 13.0), (Body, 15.0), (Button, 15.0), (Heading, 22.0), (Monospace, 14.0)]
            .map(|(k, v)| (k, FontId::proportional(v)))
            .into();
        s.spacing.item_spacing = vec2(10.0, 8.0);
        s.spacing.button_padding = vec2(12.0, 7.0);
        s.interaction.selectable_labels = false;
        let v = &mut s.visuals;
        v.panel_fill = p.ground;
        v.window_fill = p.card;
        v.text_edit_bg_color = Some(p.raised);
        v.extreme_bg_color = p.raised;
        v.override_text_color = Some(p.text);
        v.selection.bg_fill = p.accent.gamma_multiply(0.45);
        v.selection.stroke = Stroke::new(1.0, p.text);
        v.window_stroke = Stroke::new(1.0, p.raised);
        for (w, fill) in [
            (&mut v.widgets.noninteractive, p.ground),
            (&mut v.widgets.inactive, p.raised),
            (&mut v.widgets.hovered, p.hover),
            (&mut v.widgets.active, p.hover),
            (&mut v.widgets.open, p.raised),
        ] {
            w.bg_fill = fill;
            w.weak_bg_fill = fill;
            w.bg_stroke = Stroke::NONE;
            w.fg_stroke = Stroke::new(1.5, p.text);
            w.corner_radius = CornerRadius::same(8);
            w.expansion = 0.0;
        }
        // Keyboard focus has to be visible, and egui draws it like hovering.
        v.widgets.hovered.bg_stroke = Stroke::new(1.0, p.muted);
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_usual_quality_becomes_one_that_is_there() {
        let list = |q: &[Quality]| q.iter().map(|q| (*q, q.label())).collect::<Vec<_>>();
        use Quality::*;
        let all = list(&[Height(2160), Height(720), Height(360), M4a, Mp3, Cover]);
        for (wish, gets) in [(Best, Height(2160)), (Height(1080), Height(720)), (Height(144), Height(360)), (Mp3, Mp3), (Subtitles, Height(2160))] {
            assert_eq!(usual(&all, wish), gets, "{wish:?}");
        }
        assert_eq!(usual(&list(&[Best, M4a]), Height(720)), Best);
        assert_eq!(usual(&list(&[M4a, Mp3]), Height(720)), M4a);
    }
}
