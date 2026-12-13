//! The hold-to-open wheel, the progress pill and the tray icon. They share one thread with its own
//! Windows message loop, so they react at once no matter what the main window is doing.

use crate::{
    core::{size_text, Core, Job, State, Thumb},
    draw::{self, Act, Action, Item, Link, Row, View},
    link::{odds, Finder, Found, Odds},
    settings::Hotkey,
    win,
};
use hyper_dl::{extractors::youtube::list_id, Resolved};
use std::{
    cell::RefCell,
    sync::{
        atomic::{AtomicIsize, Ordering::Relaxed},
        mpsc, Arc,
    },
    time::{Duration, Instant},
};
use tiny_skia::Pixmap;
use tray_icon::{
    menu::{Menu, MenuEvent, MenuItem},
    MouseButton, MouseButtonState, TrayIconBuilder, TrayIconEvent,
};
use windows::{
    core::{w, PCWSTR},
    Win32::{
        Foundation::{COLORREF, HWND, LPARAM, LRESULT, POINT, RECT, SIZE, WPARAM},
        Graphics::Gdi::*,
        System::LibraryLoader::GetModuleHandleW,
        UI::{HiDpi::*, Input::KeyboardAndMouse::*, WindowsAndMessaging::*},
    },
};

pub const CLASS: PCWSTR = w!("swoop-wheel");
/// Sent by a second copy of the app, which then exits.
pub const SHOW_MAIN: u32 = WM_APP + 1;
/// The hotkey setting changed.
const REBIND: u32 = WM_APP + 2;
/// A background answer is waiting in the channel.
const NEWS: u32 = WM_APP + 3;
/// Stop listening while the user picks a new hotkey.
const SUSPEND: u32 = WM_APP + 4;
/// Sent by an update or the uninstaller.
pub const QUIT: u32 = WM_APP + 5;
const HOTKEY_ID: i32 = 1;

static WINDOW: AtomicIsize = AtomicIsize::new(0);

fn post(msg: u32) {
    let h = WINDOW.load(Relaxed);
    if h != 0 {
        let _ = unsafe { PostMessageW(Some(HWND(h as _)), msg, WPARAM(0), LPARAM(0)) };
    }
}

pub fn rebind() {
    post(REBIND);
}

pub fn suspend() {
    post(SUSPEND);
}

enum Event {
    Hotkey,
    Rebind,
    Suspend,
    ShowMain,
    Scroll(i32),
    /// The mouse button goes down or up, at a point in the window.
    Down(HWND, i32, i32),
    Click(HWND, i32, i32),
    Copied,
    Quit,
}

thread_local! {
    static EVENTS: RefCell<Vec<Event>> = const { RefCell::new(Vec::new()) };
}

extern "system" fn proc(h: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    let push = |e| EVENTS.with_borrow_mut(|v| v.push(e));
    match msg {
        WM_HOTKEY => push(Event::Hotkey),
        REBIND => push(Event::Rebind),
        SUSPEND => push(Event::Suspend),
        QUIT => push(Event::Quit),
        SHOW_MAIN => push(Event::ShowMain),
        NEWS => {}
        WM_MOUSEWHEEL => push(Event::Scroll(((wp.0 >> 16) as u16 as i16) as i32)),
        WM_CLIPBOARDUPDATE => push(Event::Copied),
        WM_LBUTTONDOWN | WM_LBUTTONUP => {
            let (x, y) = (lp.0 as i16 as i32, (lp.0 >> 16) as i16 as i32);
            push(if msg == WM_LBUTTONUP { Event::Click(h, x, y) } else { Event::Down(h, x, y) });
        }
        WM_MOUSEACTIVATE => return LRESULT(MA_NOACTIVATE as isize),
        _ => return unsafe { DefWindowProcW(h, msg, wp, lp) },
    }
    LRESULT(0)
}

/// A borderless window that shows a picture with real transparency and never takes the focus.
struct Layer {
    hwnd: HWND,
}

impl Layer {
    fn new() -> windows::core::Result<Self> {
        unsafe {
            let hwnd = CreateWindowExW(
                WS_EX_LAYERED | WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE,
                CLASS,
                w!(""),
                WS_POPUP,
                0,
                0,
                1,
                1,
                None,
                None,
                Some(GetModuleHandleW(None)?.into()),
                None,
            )?;
            Ok(Layer { hwnd })
        }
    }

    fn show(&self, p: &Pixmap, x: i32, y: i32, alpha: u8) {
        unsafe {
            let (w, h) = (p.width() as i32, p.height() as i32);
            let info = BITMAPINFO {
                bmiHeader: BITMAPINFOHEADER {
                    biSize: size_of::<BITMAPINFOHEADER>() as u32,
                    biWidth: w,
                    biHeight: -h, // top row first
                    biPlanes: 1,
                    biBitCount: 32,
                    ..Default::default()
                },
                ..Default::default()
            };
            let mut bits = std::ptr::null_mut();
            let Ok(bmp) = CreateDIBSection(None, &info, DIB_RGB_COLORS, &mut bits, None, 0) else { return };
            let out = std::slice::from_raw_parts_mut(bits as *mut u8, (w * h * 4) as usize);
            for (o, i) in out.chunks_exact_mut(4).zip(p.data().chunks_exact(4)) {
                o.copy_from_slice(&[i[2], i[1], i[0], i[3]]);
            }
            let dc = CreateCompatibleDC(None);
            let old = SelectObject(dc, bmp.into());
            let blend = BLENDFUNCTION {
                BlendOp: AC_SRC_OVER as u8,
                BlendFlags: 0,
                SourceConstantAlpha: alpha,
                AlphaFormat: AC_SRC_ALPHA as u8,
            };
            let _ = UpdateLayeredWindow(
                self.hwnd,
                None,
                Some(&POINT { x, y }),
                Some(&SIZE { cx: w, cy: h }),
                Some(dc),
                Some(&POINT::default()),
                COLORREF(0),
                Some(&blend),
                ULW_ALPHA,
            );
            SelectObject(dc, old);
            let _ = DeleteObject(bmp.into());
            let _ = DeleteDC(dc);
            let _ = ShowWindow(self.hwnd, SW_SHOWNOACTIVATE);
        }
    }

    /// Above other windows that are always on top, like a floating video.
    fn raise(&self) {
        let _ = unsafe { SetWindowPos(self.hwnd, Some(HWND_TOPMOST), 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE) };
    }

    fn hide(&self) {
        let _ = unsafe { ShowWindow(self.hwnd, SW_HIDE) };
    }
}

fn pointer() -> POINT {
    let mut p = POINT::default();
    let _ = unsafe { GetCursorPos(&mut p) };
    p
}

/// Scaling and usable area of the screen at a point.
fn screen(p: POINT) -> (f32, RECT) {
    unsafe {
        let m = MonitorFromPoint(p, MONITOR_DEFAULTTONEAREST);
        let (mut dx, mut dy) = (96, 96);
        let _ = GetDpiForMonitor(m, MDT_EFFECTIVE_DPI, &mut dx, &mut dy);
        let mut info = MONITORINFO { cbSize: size_of::<MONITORINFO>() as u32, ..Default::default() };
        let _ = GetMonitorInfoW(m, &mut info);
        (dx as f32 / 96.0, info.rcWork)
    }
}

fn held(key: u32) -> bool {
    (unsafe { GetAsyncKeyState(key as i32) } as u16) & 0x8000 != 0
}

/// Apps open their menu when Alt is pressed and released alone, and they never saw the other key.
/// An unassigned key in between prevents that.
fn mask_alt() {
    let key = |flags| INPUT {
        r#type: INPUT_KEYBOARD,
        Anonymous: INPUT_0 { ki: KEYBDINPUT { wVk: VIRTUAL_KEY(0xE8), dwFlags: flags, ..Default::default() } },
    };
    unsafe { SendInput(&[key(KEYBD_EVENT_FLAGS(0)), key(KEYEVENTF_KEYUP)], size_of::<INPUT>() as i32) };
}

enum News {
    Found(Option<Found>),
    /// The closer look at a link is done.
    Checked(String, bool),
    Info(Result<Arc<Resolved>, String>),
}

struct Wheel {
    center: POINT,
    scale: f32,
    link: Link,
    url: String,
    items: [Vec<Item>; 8],
    chosen: [usize; 8],
    hover: Option<usize>,
    /// Since when the pointer is on this piece, until its download was prepared.
    resting: Option<Instant>,
    opened: Instant,
    drawn: Option<(u8, bool)>,
}

/// One press of the hotkey, from going down to being let go.
struct Press {
    /// Tells answers for this press from late ones for an earlier one.
    round: u64,
    start: POINT,
    began: Instant,
    /// When the key first looked released. Believed only if it stays that way.
    up: Option<Instant>,
}

/// The progress pill as it is on the screen.
struct Pill {
    rows: Vec<Row>,
    /// The downloads each row stands for.
    jobs: Vec<Vec<u64>>,
    hover: Option<(usize, Act)>,
    x: i32,
    y: i32,
    scale: f32,
}

impl Pill {
    /// The row and button at a point in the window.
    fn at(&self, x: i32, y: i32) -> Option<(usize, Option<Act>)> {
        draw::pill_at(&self.rows, x as f32 / self.scale, y as f32 / self.scale)
    }
}

struct Overlay {
    core: Arc<Core>,
    wheel_window: Layer,
    pill_window: Layer,
    ask: mpsc::Sender<(u64, POINT)>,
    news: mpsc::Receiver<(u64, News)>,
    tell: mpsc::Sender<(u64, News)>,
    press: Option<Press>,
    wheel: Option<Wheel>,
    last_bind: Instant,
    round: u64,
    hotkey: Option<Hotkey>,
    pill: Option<Pill>,
    /// Where in the pill the mouse button went down: the downloads and the button.
    down: Option<(Vec<u64>, Option<Act>)>,
    /// A video link that was just copied.
    offer: Option<(String, Instant)>,
}

pub fn spawn(core: Arc<Core>) {
    std::thread::Builder::new().name("wheel".into()).spawn(move || {
        if let Err(e) = run(core.clone()) {
            *core.hotkey_problem.lock().unwrap() = Some(format!("The wheel could not start: {e}"));
        }
    }).expect("threads work");
}

fn quit(core: &Core) -> ! {
    core.cancel_all();
    // Cancelling deletes the unfinished files, which takes a moment.
    std::thread::sleep(Duration::from_millis(300));
    std::process::exit(0)
}

fn run(core: Arc<Core>) -> windows::core::Result<()> {
    draw::warm_up();
    unsafe {
        let class = WNDCLASSW {
            lpfnWndProc: Some(proc),
            hInstance: GetModuleHandleW(None)?.into(),
            lpszClassName: CLASS,
            hCursor: LoadCursorW(None, IDC_ARROW)?,
            ..Default::default()
        };
        RegisterClassW(&class);
    }
    let wheel_window = Layer::new()?;
    let pill_window = Layer::new()?;
    WINDOW.store(wheel_window.hwnd.0 as isize, Relaxed);

    // Asking other programs about their content can be slow, so that has a thread of its own.
    let (ask, asked) = mpsc::channel::<(u64, POINT)>();
    let (tell, news) = mpsc::channel();
    let answer = tell.clone();
    std::thread::spawn(move || {
        let finder = Finder::new().ok();
        while let Ok((mut round, mut p)) = asked.recv() {
            while let Ok(newer) = asked.try_recv() {
                (round, p) = newer;
            }
            let _ = answer.send((round, News::Found(finder.as_ref().and_then(|f| f.at(p.x, p.y)))));
            post(NEWS);
        }
    });

    let menu = Menu::new();
    let _ = menu.append(&MenuItem::with_id("open", "Open Swoop", true, None));
    let _ = menu.append(&MenuItem::with_id("folder", "Open downloads folder", true, None));
    let _ = menu.append(&MenuItem::with_id("quit", "Quit", true, None));
    let c = core.clone();
    MenuEvent::set_event_handler(Some(Arc::new(move |e: MenuEvent| match e.id.0.as_str() {
        "open" => win::show_main(),
        "folder" => win::open(&c.settings().folder),
        _ => {
            quit(&c);
        }
    })));
    TrayIconEvent::set_event_handler(Some(|e| {
        if let TrayIconEvent::Click { button: MouseButton::Left, button_state: MouseButtonState::Up, .. } = e {
            win::show_main();
        }
    }));
    let icon = tray_icon::Icon::from_rgba(draw::icon(32), 32, 32).ok();
    let mut tray = TrayIconBuilder::new().with_menu(Box::new(menu)).with_menu_on_left_click(false).with_tooltip("Swoop");
    if let Some(i) = icon {
        tray = tray.with_icon(i);
    }
    let _tray = tray.build().ok();

    let mut o = Overlay { core, wheel_window, pill_window, ask, news, tell, press: None, wheel: None, last_bind: Instant::now(), round: 0, hotkey: None, pill: None, down: None, offer: None };
    o.bind();
    win::watch_clipboard(o.pill_window.hwnd);
    loop {
        // Nothing to animate means sleeping, with a look at the queue a few times a second.
        let nap = if o.press.is_some() { 8 } else { 250 };
        unsafe {
            MsgWaitForMultipleObjects(None, false, nap, QS_ALLINPUT);
            let mut m = MSG::default();
            while PeekMessageW(&mut m, None, 0, 0, PM_REMOVE).as_bool() {
                let _ = TranslateMessage(&m);
                DispatchMessageW(&m);
            }
        }
        for e in EVENTS.take() {
            o.handle(e);
        }
        while let Ok((round, n)) = o.news.try_recv() {
            o.hear(round, n);
        }
        o.step();
        o.retry_bind();
        o.update_pill();
    }
}

impl Overlay {
    fn unbind(&mut self) {
        if self.hotkey.take().is_some() {
            let _ = unsafe { UnregisterHotKey(Some(self.wheel_window.hwnd), HOTKEY_ID) };
        }
    }

    fn bind(&mut self) {
        self.unbind();
        let k = self.core.settings().hotkey;
        let mut mods = MOD_NOREPEAT;
        for (on, m) in [(k.ctrl, MOD_CONTROL), (k.alt, MOD_ALT), (k.shift, MOD_SHIFT)] {
            if on {
                mods |= m;
            }
        }
        let ok = unsafe { RegisterHotKey(Some(self.wheel_window.hwnd), HOTKEY_ID, mods, k.key) }.is_ok();
        *self.core.hotkey_problem.lock().unwrap() =
            (!ok).then(|| format!("Another app already uses {}. Choose a different one in Settings.", k.label()));
        self.hotkey = ok.then_some(k);
        self.last_bind = Instant::now();
        self.core.repaint();
    }

    /// The app that had the hotkey may be closed by now.
    fn retry_bind(&mut self) {
        if self.hotkey.is_none() && self.core.hotkey_problem.lock().unwrap().is_some() && self.last_bind.elapsed() > Duration::from_secs(2) {
            self.bind();
        }
    }

    fn handle(&mut self, e: Event) {
        match e {
            Event::Hotkey => self.press(),
            Event::Rebind => self.bind(),
            Event::Suspend => {
                self.unbind();
                *self.core.hotkey_problem.lock().unwrap() = None;
            }
            Event::ShowMain => win::show_main(),
            Event::Quit => quit(&self.core),
            Event::Scroll(d) => {
                if let Some(w) = &mut self.wheel {
                    if let Some(i) = w.hover.filter(|i| w.items[*i].len() > 1) {
                        let n = w.items[i].len();
                        w.chosen[i] = if d < 0 { (w.chosen[i] + 1) % n } else { (w.chosen[i] + n - 1) % n };
                        w.drawn = None;
                        w.resting = Some(Instant::now());
                    }
                }
            }
            // A button counts only if it was the same one when the mouse went down, because rows can change meanwhile.
            Event::Down(h, x, y) if h == self.pill_window.hwnd => self.down = self.in_pill(x, y),
            Event::Click(h, x, y) if h == self.pill_window.hwnd => {
                let (down, up) = (self.down.take(), self.in_pill(x, y));
                if let Some((ids, act)) = up.filter(|u| down.as_ref() == Some(u)) {
                    self.act(&ids, act);
                }
            }
            Event::Down(..) => {}
            Event::Copied => {
                // Only links that are certainly videos, and not those copied in our own window.
                if self.core.settings().watch_clipboard && !win::main_in_front() {
                    let text = win::clipboard().filter(|t| t.len() < 2000).unwrap_or_default();
                    if odds(text.trim()) == Odds::Sure {
                        self.offer = Some((text.trim().to_string(), Instant::now()));
                    }
                }
            }
            Event::Click(..) => {
                // Clicking a piece works as well. The key is still down, so this press stays.
                let p = self.press.take();
                self.release();
                self.press = p;
            }
        }
    }

    fn press(&mut self) {
        // While the key is held the keyboard repeats it, and Windows reports some of that as new presses.
        if self.press.is_some() {
            return;
        }
        if self.hotkey.as_ref().is_some_and(|k| k.alt) {
            mask_alt();
        }
        self.round += 1;
        let start = pointer();
        self.press = Some(Press { round: self.round, start, began: Instant::now(), up: None });
        let _ = self.ask.send((self.round, start));
        self.core.warm_up();
    }

    fn tell(&self, round: u64) -> impl FnOnce(News) + Send + 'static {
        let tell = self.tell.clone();
        move |n| {
            let _ = tell.send((round, n));
            post(NEWS);
        }
    }

    fn hear(&mut self, round: u64, n: News) {
        if !self.press.as_ref().is_some_and(|p| p.round == round) {
            return;
        }
        match n {
            News::Found(None) | News::Checked(_, false) => {}
            News::Found(Some(Found::Maybe(u))) => {
                let tell = self.tell(round);
                self.core.check(u.clone(), move |yes| tell(News::Checked(u, yes)));
            }
            News::Found(Some(Found::Sure(u))) | News::Checked(u, true) => self.open(round, u),
            News::Info(r) => self.fill(r),
        }
    }

    /// There is a video, so show the wheel.
    fn open(&mut self, round: u64, url: String) {
        let Some(p) = &self.press else { return };
        // Opening where the key was pressed lets a quick hand be ahead of the wheel. After a longer check
        // the pointer may be anywhere, and the wheel has to start in the middle.
        let center = if p.began.elapsed() < Duration::from_millis(450) { p.start } else { pointer() };
        // Near an edge the wheel moves inwards, and takes the pointer along so that directions stay right.
        let (scale, area) = screen(center);
        let half = (draw::WHEEL / 2.0 * scale) as i32;
        let into = |at: i32, from: i32, to: i32| at.max(from + half).min((to - half).max(from + half));
        let center = {
            let c = POINT { x: into(center.x, area.left, area.right), y: into(center.y, area.top, area.bottom) };
            if c != center {
                let p = pointer();
                let _ = unsafe { SetCursorPos(p.x + c.x - center.x, p.y + c.y - center.y) };
            }
            c
        };
        let tell = self.tell(round);
        self.core.look_up(url.clone(), move |r| tell(News::Info(r)));
        self.wheel_window.raise();
        self.wheel = Some(Wheel {
            center,
            scale,
            items: draw::items(Some(&url), None),
            link: Link::Loading(url.clone()),
            url,
            chosen: [0; 8],
            hover: None,
            resting: None,
            opened: Instant::now(),
            drawn: None,
        });
    }

    fn fill(&mut self, r: Result<Arc<Resolved>, String>) {
        let Some(w) = &mut self.wheel else { return };
        w.drawn = None;
        match r {
            Ok(r) => {
                let (before, chosen) = (w.items.clone(), w.chosen);
                w.items = draw::items(Some(&w.url), Some(&r));
                // Stay on what the user had scrolled to.
                for i in 0..8 {
                    let had = before[i].get(chosen[i]).map(|x| x.action);
                    w.chosen[i] = w.items[i].iter().position(|x| Some(x.action) == had).unwrap_or(0);
                }
                w.link = Link::Ready(r);
                w.resting = Some(Instant::now());
            }
            Err(e) => w.link = Link::Failed(e.lines().next().unwrap_or("").trim_start_matches('[').replacen(']', ":", 1)),
        }
    }

    /// The key was let go: take what the pointer is on.
    fn release(&mut self) {
        self.press = None;
        let Some(w) = self.wheel.take() else { return };
        self.wheel_window.hide();
        let choice = w.hover.and_then(|i| w.items[i].get(w.chosen[i])).map(|i| i.action);
        match choice.filter(|_| !matches!(w.link, Link::Failed(_))) {
            None => {}
            Some(Action::Save(q)) => self.core.download(&w.url, q, true),
            Some(Action::Playlist(q)) => {
                if let Some(id) = list_id(&w.url) {
                    self.core.download(&format!("https://www.youtube.com/playlist?list={id}"), q, true);
                }
            }
            Some(Action::OpenApp) => {
                *self.core.inbox.lock().unwrap() = Some(w.url);
                win::show_main();
                self.core.repaint();
            }
        }
    }

    fn step(&mut self) {
        let Some(p) = &mut self.press else { return };
        if self.hotkey.as_ref().is_some_and(|k| held(k.key)) {
            p.up = None;
        } else if p.up.get_or_insert_with(Instant::now).elapsed() > Duration::from_millis(25) {
            return self.release();
        }
        let Some(w) = &mut self.wheel else { return };
        if held(VK_ESCAPE.0 as u32) {
            // The press goes on until the key is up, so that its repeats do not open the wheel again.
            self.wheel = None;
            return self.wheel_window.hide();
        }

        let p = pointer();
        let hover = draw::segment_at((p.x - w.center.x) as f32 / w.scale, (p.y - w.center.y) as f32 / w.scale);
        if hover != w.hover {
            w.hover = hover;
            w.drawn = None;
            w.resting = Some(Instant::now());
        }
        if let Link::Ready(r) = &w.link {
            if w.resting.is_some_and(|t| t.elapsed() > Duration::from_millis(90)) {
                w.resting = None;
                if let Some(Action::Save(q)) = w.hover.and_then(|i| w.items[i].get(w.chosen[i])).map(|i| i.action) {
                    self.core.prepare(r, q);
                }
            }
        }
        let cover = match &w.link {
            Link::Ready(r) => r.entries.first().and_then(|e| e.thumb.clone()).map(|t| self.core.thumb(&t)),
            _ => None,
        };
        let cover = match cover {
            Some(Thumb::Ready(i)) => Some(i),
            _ => None,
        };
        let alpha = (w.opened.elapsed().as_millis() * 255 / 70).min(255) as u8;
        if w.drawn == Some((alpha, cover.is_some())) {
            return;
        }
        w.drawn = Some((alpha, cover.is_some()));
        let v = View { link: &w.link, items: &w.items, chosen: w.chosen, hover: w.hover, cover: cover.as_deref() };
        let pic = draw::wheel(&v, w.scale);
        let half = (pic.width() / 2) as i32;
        self.wheel_window.show(&pic, w.center.x - half, w.center.y - half, alpha);
    }

    fn in_pill(&self, x: i32, y: i32) -> Option<(Vec<u64>, Option<Act>)> {
        let p = self.pill.as_ref()?;
        let (i, act) = p.at(x, y)?;
        Some((p.jobs[i].clone(), act))
    }

    /// A click in the pill, on a button or next to them.
    fn act(&mut self, ids: &[u64], act: Option<Act>) {
        let offer = if ids.is_empty() { self.offer.take() } else { None };
        match (act, offer) {
            (None, offer) => {
                if let Some((url, _)) = offer {
                    *self.core.inbox.lock().unwrap() = Some(url);
                    self.core.repaint();
                }
                return win::show_main();
            }
            (Some(Act::Save), Some((url, _))) => return self.core.download(&url, self.core.settings().quality, true),
            _ => {}
        }
        for j in self.core.jobs().iter().filter(|j| ids.contains(&j.id)) {
            let state = j.state();
            match act {
                Some(Act::Pause) if !state.is_over() => j.pause(true),
                Some(Act::Resume) if !state.is_over() => j.pause(false),
                Some(Act::Stop) if !state.is_over() => self.core.cancel(j),
                Some(Act::Retry) if matches!(state, State::Failed(_) | State::Cancelled) => self.core.retry(j),
                Some(Act::Hide) => j.hidden.store(true, Relaxed),
                Some(Act::Open | Act::Folder) => {
                    if let State::Done(p) = &state {
                        if act == Some(Act::Open) { win::open(p) } else { win::reveal(p) }
                        j.hidden.store(true, Relaxed);
                    }
                }
                _ => {}
            }
        }
        self.core.repaint();
    }

    /// Progress of downloads started from the wheel, for when the main window is not in sight.
    fn update_pill(&mut self) {
        const LINGER: Duration = Duration::from_secs(6);
        const LINGER_FAILED: Duration = Duration::from_secs(12);
        const MOST: usize = 3;
        let p = pointer();
        let on = self.pill.as_ref().and_then(|w| w.at(p.x - w.x, p.y - w.y));
        // Nothing goes away under the pointer.
        let kept: Vec<u64> = self.pill.iter().filter(|_| on.is_some()).flat_map(|w| w.jobs.concat()).collect();
        let recent = |j: &&Arc<Job>| {
            let stay = if matches!(j.state(), State::Failed(_)) { LINGER_FAILED } else { LINGER };
            let fresh = j.ended.lock().unwrap().is_none_or(|t| t.elapsed() < stay);
            j.from_wheel && !j.hidden.load(Relaxed) && (fresh || kept.contains(&j.id))
        };
        let all = self.core.jobs();
        let shown: Vec<_> = all.iter().filter(recent).collect();
        if on.is_none() {
            self.offer.take_if(|(_, t)| t.elapsed() > Duration::from_secs(7));
        }

        let mut rows: Vec<(Row, Vec<u64>)> = vec![];
        if !win::main_in_front() {
            if self.offer.is_some() {
                let (title, detail) = ("Video link copied".into(), "Click here to choose a format".into());
                rows.push((Row { title, detail, acts: vec![Act::Save, Act::Hide], ..Default::default() }, vec![]));
            }
            if shown.len() > MOST {
                rows.push((summary(&shown), shown.iter().map(|j| j.id).collect()));
            } else {
                rows.extend(shown.iter().map(|j| (row(j), vec![j.id])));
            }
        }
        if rows.is_empty() {
            if self.pill.take().is_some() {
                self.pill_window.hide();
            }
            return;
        }
        let (rows, jobs): (Vec<_>, Vec<_>) = rows.into_iter().unzip();
        // New rows come in above, so the pointer may be on another one now. The next look finds out.
        let hover = on.and_then(|(i, a)| Some((i, a?))).filter(|(i, a)| rows.get(*i).is_some_and(|r| r.acts.contains(a)));
        if self.pill.as_ref().is_some_and(|w| w.rows == rows && w.jobs == jobs && w.hover == hover) {
            return;
        }
        let (scale, area) = screen(p);
        let pic = draw::pill(&rows, hover, scale);
        let edge = (16.0 * scale) as i32;
        let (x, y) = (area.right - pic.width() as i32 - edge, area.bottom - pic.height() as i32 - edge);
        self.pill_window.show(&pic, x, y, 255);
        self.pill = Some(Pill { rows, jobs, hover, x, y, scale });
    }
}

/// One download in the pill.
fn row(j: &Job) -> Row {
    let state = j.state();
    let percent = j.fraction() * 100.0;
    let rate = if j.speed() > 0 { format!(", {}/s", size_text(j.speed())) } else { String::new() };
    let detail = match &state {
        State::Failed(e) => e.lines().next().unwrap_or("").to_string(),
        State::Cancelled => "Stopped".into(),
        State::Done(_) => format!("Saved, {}", size_text(j.bytes().0)),
        _ if j.is_paused() => format!("Paused at {percent:.0}%"),
        State::Finishing => "Finishing".into(),
        State::Downloading => format!("{percent:.0}%{rate}"),
        _ => format!("{}, starting", j.quality.label()),
    };
    let acts = match &state {
        State::Done(_) => vec![Act::Open, Act::Folder, Act::Hide],
        State::Failed(_) | State::Cancelled => vec![Act::Retry, Act::Hide],
        _ if j.is_paused() => vec![Act::Resume, Act::Stop, Act::Hide],
        _ if j.can_pause() => vec![Act::Pause, Act::Stop, Act::Hide],
        _ => vec![Act::Stop, Act::Hide],
    };
    let progress = (state != State::Cancelled).then_some((j.fraction() * 1000.0) as u32);
    Row { title: j.title(), detail, progress, failed: matches!(state, State::Failed(_)), acts }
}

/// Many downloads in one row, with buttons for all of them.
fn summary(jobs: &[&Arc<Job>]) -> Row {
    let count = |f: fn(&State) -> bool| jobs.iter().filter(|j| f(&j.state())).count();
    let (running, saved) = (count(|s| !s.is_over()), count(|s| matches!(s, State::Done(_))));
    let fraction = jobs.iter().map(|j| j.fraction()).sum::<f32>() / jobs.len() as f32;
    if running == 0 {
        let other = jobs.len() - saved;
        let detail = if other > 0 { format!("{other} did not finish") } else { "All done".into() };
        let acts = if other > 0 { vec![Act::Retry, Act::Hide] } else { vec![Act::Hide] };
        return Row { title: format!("{saved} items saved"), detail, progress: None, failed: other > 0, acts };
    }
    let speed: u64 = jobs.iter().filter(|j| !j.state().is_over()).map(|j| j.speed()).sum();
    let rate = if speed > 0 { format!(", {}/s", size_text(speed)) } else { String::new() };
    let paused = jobs.iter().filter(|j| !j.state().is_over()).all(|j| j.is_paused());
    let percent = fraction * 100.0;
    Row {
        title: format!("Downloading {running} items"),
        detail: if paused { format!("Paused at {percent:.0}%") } else { format!("{percent:.0}%{rate}") },
        progress: Some((fraction * 1000.0) as u32),
        failed: false,
        acts: vec![if paused { Act::Resume } else { Act::Pause }, Act::Stop, Act::Hide],
    }
}
