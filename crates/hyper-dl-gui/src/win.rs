//! Small pieces of Windows: the main window's visibility, starting with Windows, key names.

use crate::settings::Hotkey;
use std::{
    os::windows::ffi::OsStrExt,
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicIsize, Ordering::Relaxed},
        Condvar, Mutex,
    },
    time::Duration,
};
use windows::{
    core::{w, BOOL, HSTRING, PCWSTR, PWSTR},
    Win32::{
        Foundation::{CloseHandle, GetLastError, ERROR_ALREADY_EXISTS, HGLOBAL, HWND, LPARAM, POINT, WPARAM},
        Globalization::GetUserDefaultLocaleName,
        Graphics::Dwm::*,
        System::{DataExchange::*, Memory::*, Ole::CF_UNICODETEXT, Registry::*, Threading::*},
        UI::{HiDpi::*, Input::KeyboardAndMouse::*, Shell::*, WindowsAndMessaging::*},
    },
};

static MAIN: AtomicIsize = AtomicIsize::new(0);

fn main() -> Option<HWND> {
    Some(MAIN.load(Relaxed)).filter(|h| *h != 0).map(|h| HWND(h as _))
}

pub fn set_main(hwnd: isize) {
    MAIN.store(hwnd, Relaxed);
}

/// Set when someone wants to see the window while there is none.
static WANTED: (Mutex<bool>, Condvar) = (Mutex::new(false), Condvar::new());

/// Bring the window to the front, or have the main thread open it.
pub fn show_main() {
    let Some(h) = main() else {
        *WANTED.0.lock().unwrap() = true;
        WANTED.1.notify_one();
        return;
    };
    unsafe {
        let _ = ShowWindow(h, if IsIconic(h).as_bool() { SW_RESTORE } else { SW_SHOW });
        let _ = SetForegroundWindow(h);
    }
}

/// Sleep until the window is asked for.
pub fn wait_until_wanted() {
    let mut wanted = WANTED.0.lock().unwrap();
    while !*wanted {
        wanted = WANTED.1.wait(wanted).unwrap();
    }
    *wanted = false;
}

/// Match the title bar to the window.
pub fn title_bar(color: [u8; 3], dark: bool) {
    let Some(h) = main() else { return };
    let color = u32::from_le_bytes([color[0], color[1], color[2], 0]);
    let dark = BOOL::from(dark);
    unsafe {
        let _ = DwmSetWindowAttribute(h, DWMWA_USE_IMMERSIVE_DARK_MODE, &dark as *const _ as _, 4);
        let _ = DwmSetWindowAttribute(h, DWMWA_CAPTION_COLOR, &color as *const _ as _, 4);
    }
}

/// Text from the clipboard.
pub fn clipboard() -> Option<String> {
    unsafe fn text() -> Option<String> {
        let h = HGLOBAL(GetClipboardData(CF_UNICODETEXT.0 as u32).ok()?.0);
        let most = GlobalSize(h) / 2;
        let p = GlobalLock(h) as *const u16;
        if p.is_null() {
            return None;
        }
        let all = std::slice::from_raw_parts(p, most);
        let text = String::from_utf16_lossy(&all[..all.iter().position(|c| *c == 0).unwrap_or(most)]);
        let _ = GlobalUnlock(h);
        Some(text)
    }
    unsafe {
        // Other programs read it at the same moment, right after something was copied.
        if !(0..10).any(|n| {
            std::thread::sleep(Duration::from_millis(if n == 0 { 0 } else { 10 }));
            OpenClipboard(None).is_ok()
        }) {
            return None;
        }
        let t = text();
        let _ = CloseClipboard();
        t
    }
}

/// Get a message each time something is copied.
pub fn watch_clipboard(h: HWND) {
    let _ = unsafe { AddClipboardFormatListener(h) };
}

/// Move a file to the recycle bin.
pub fn recycle(p: &Path) -> bool {
    let from: Vec<u16> = p.as_os_str().encode_wide().chain([0, 0]).collect();
    let mut op = SHFILEOPSTRUCTW {
        wFunc: FO_DELETE,
        pFrom: PCWSTR(from.as_ptr()),
        fFlags: (FOF_ALLOWUNDO | FOF_NOCONFIRMATION | FOF_SILENT | FOF_NOERRORUI).0 as u16,
        ..Default::default()
    };
    unsafe { SHFileOperationW(&mut op) == 0 }
}

/// Remove what the browser button of version 0.3 left behind. The extension itself is the browser's to remove.
pub fn forget_browser_button() {
    for b in ["Google\\Chrome", "Microsoft\\Edge", "Chromium"] {
        let key = HSTRING::from(format!("Software\\{b}\\NativeMessagingHosts\\app.swoop.host"));
        let _ = unsafe { RegDeleteKeyW(HKEY_CURRENT_USER, &key) };
    }
    let Some(home) = dirs::config_dir().map(|d| d.join("Swoop")) else { return };
    let _ = std::fs::remove_file(home.join("app.swoop.host.json"));
    let button = home.join("browser-button");
    for f in ["manifest.json", "background.js", "content.js", "popup.html", "popup.js", "icon16.png", "icon32.png", "icon48.png", "icon128.png"] {
        let _ = std::fs::remove_file(button.join(f));
    }
    let _ = std::fs::remove_dir(button);
}

/// Have a running copy end, and give it time for that.
pub fn ask_to_quit() {
    unsafe {
        let Ok(h) = FindWindowW(crate::wheel::CLASS, PCWSTR::null()) else { return };
        let mut pid = 0;
        GetWindowThreadProcessId(h, Some(&mut pid));
        let _ = PostMessageW(Some(h), crate::wheel::QUIT, WPARAM(0), LPARAM(0));
        wait_for_process(pid, Duration::from_secs(5));
    }
}

pub fn wait_for_process(pid: u32, most: Duration) {
    unsafe {
        let Ok(h) = OpenProcess(PROCESS_SYNCHRONIZE, false, pid) else { return };
        WaitForSingleObject(h, most.as_millis() as u32);
        let _ = CloseHandle(h);
    }
}

/// The language of Windows, like "en".
pub fn language() -> Option<String> {
    let mut buf = [0u16; 85];
    let n = unsafe { GetUserDefaultLocaleName(&mut buf) };
    let l = String::from_utf16_lossy(&buf[..(n as usize).checked_sub(1)?]);
    Some(hyper_dl::language::base(&l)).filter(|l| l.len() == 2)
}

pub fn main_in_front() -> bool {
    main().is_some_and(|h| unsafe { GetForegroundWindow() } == h)
}

/// Sharp on every screen, also before the main window exists.
pub fn be_dpi_aware() {
    let _ = unsafe { SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2) };
}

/// Whether another copy is running.
pub fn is_running() -> bool {
    unsafe { FindWindowW(crate::wheel::CLASS, PCWSTR::null()) }.is_ok()
}

/// False if Swoop is running already. That copy then shows its window.
pub fn first_copy() -> bool {
    if crate::settings::Settings::is_separate() {
        return true;
    }
    unsafe {
        let made = CreateMutexW(None, false, w!("swoop-running"));
        if made.is_err() || GetLastError() != ERROR_ALREADY_EXISTS {
            return true; // the handle stays open until the process ends
        }
        if let Ok(h) = FindWindowW(crate::wheel::CLASS, PCWSTR::null()) {
            let _ = AllowSetForegroundWindow(ASFW_ANY);
            let _ = PostMessageW(Some(h), crate::wheel::SHOW_MAIN, WPARAM(0), LPARAM(0));
        }
        false
    }
}

fn is_media(p: &Path) -> bool {
    let kind = p.extension().unwrap_or_default().to_string_lossy().to_ascii_lowercase();
    ["mp4", "mkv", "webm", "mov", "ts", "mp3", "m4a", "opus", "ogg"].contains(&kind.as_str())
}

/// Kinoro, if the user has it (github.com/Malik-Zain-555/kinoro). It was called Swoop Player at first.
fn player() -> Option<PathBuf> {
    let apps = "Software\\Microsoft\\Windows\\CurrentVersion\\App Paths";
    ["Kinoro.exe", "SwoopPlayer.exe"].iter().find_map(|name| installed(&HSTRING::from(format!("{apps}\\{name}"))))
}

fn installed(key: &HSTRING) -> Option<PathBuf> {
    let mut buf = [0u16; 1024];
    let mut n = size_of_val(&buf) as u32;
    let r = unsafe { RegGetValueW(HKEY_CURRENT_USER, key, PCWSTR::null(), RRF_RT_REG_SZ, None, Some(buf.as_mut_ptr() as _), Some(&mut n)) };
    r.is_ok().then(|| PathBuf::from(String::from_utf16_lossy(&buf[..(n as usize / 2).saturating_sub(1)]))).filter(|p| p.is_file())
}

/// Open a file or folder with its usual app, and videos and songs with Kinoro if it is there.
pub fn open(p: &Path) {
    if let Some(player) = Some(p).filter(|p| is_media(p)).and_then(|_| player()) {
        if std::process::Command::new(player).arg(p).spawn().is_ok() {
            return;
        }
    }
    let _ = std::process::Command::new("explorer").arg(p).spawn();
}

/// Open the folder with the file selected.
pub fn reveal(p: &Path) {
    use std::os::windows::process::CommandExt;
    // Explorer wants the quotes around the path only.
    let _ = std::process::Command::new("explorer").raw_arg(format!("/select,\"{}\"", p.display())).spawn();
}

const RUN: PCWSTR = w!("Software\\Microsoft\\Windows\\CurrentVersion\\Run");

pub fn start_with_windows(on: bool) -> bool {
    unsafe {
        // The name this app had at first.
        let _ = RegDeleteKeyValueW(HKEY_CURRENT_USER, RUN, w!("hyper-dl"));
        if !on {
            let _ = RegDeleteKeyValueW(HKEY_CURRENT_USER, RUN, w!("Swoop"));
            return true;
        }
        let Ok(exe) = std::env::current_exe() else { return false };
        let cmd = HSTRING::from(format!("\"{}\" --tray", exe.display()));
        let bytes = (cmd.len() as u32 + 1) * 2;
        RegSetKeyValueW(HKEY_CURRENT_USER, RUN, w!("Swoop"), REG_SZ.0, Some(cmd.as_ptr() as _), bytes).is_ok()
    }
}

const BROWSERS: [&str; 16] = [
    "chrome", "msedge", "firefox", "brave", "opera", "vivaldi", "arc", "zen", "chromium", "librewolf", "waterfox", "floorp", "thorium",
    "duckduckgo", "comet", "browser",
];

/// The browser whose window is at this point.
pub fn browser_at(p: POINT) -> Option<String> {
    unsafe {
        let mut pid = 0;
        GetWindowThreadProcessId(GetAncestor(WindowFromPoint(p), GA_ROOT), Some(&mut pid));
        let process = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid).ok()?;
        let mut buf = [0u16; 1024];
        let mut n = buf.len() as u32;
        let got = QueryFullProcessImageNameW(process, PROCESS_NAME_WIN32, PWSTR(buf.as_mut_ptr()), &mut n);
        let _ = CloseHandle(process);
        got.ok()?;
        let path = String::from_utf16_lossy(&buf[..n as usize]);
        let name = Path::new(&path).file_stem()?.to_string_lossy().to_ascii_lowercase();
        BROWSERS.contains(&name.as_str()).then_some(name)
    }
}

/// Whether Windows lists this browser as playing something, as it does for the media keys.
pub fn is_playing(browser: &str) -> bool {
    use windows::Media::Control::{
        GlobalSystemMediaTransportControlsSessionManager as Manager, GlobalSystemMediaTransportControlsSessionPlaybackStatus as Status,
    };
    let look = || -> windows::core::Result<bool> {
        for s in Manager::RequestAsync()?.join()?.GetSessions()? {
            let app = s.SourceAppUserModelId()?.to_string_lossy().to_ascii_lowercase();
            // Firefox goes by a number.
            let same = app.contains(browser) || (browser == "firefox" && app.starts_with("308046b0af4a39cb"));
            if same && s.GetPlaybackInfo()?.PlaybackStatus()? == Status::Playing {
                return Ok(true);
            }
        }
        Ok(false)
    };
    look().unwrap_or(false)
}

pub enum Press {
    Nothing,
    Cancel,
    Keys(Hotkey),
}

/// The key being pressed right now together with Ctrl, Alt and Shift, for choosing a hotkey.
pub fn pressed() -> Press {
    let down = |k: u16| (unsafe { GetAsyncKeyState(k as i32) } as u16) & 0x8000 != 0;
    if down(VK_ESCAPE.0) {
        return Press::Cancel;
    }
    for key in 0x08u16..=0xFE {
        // Not the modifiers themselves, and nothing unassigned.
        if matches!(key, 0x10..=0x12 | 0x5B..=0x5D | 0xA0..=0xA5 | 0xE8 | 0xFF) || !down(key) {
            continue;
        }
        let name = key_name(key);
        if name.is_empty() {
            continue;
        }
        return Press::Keys(Hotkey { ctrl: down(VK_CONTROL.0), alt: down(VK_MENU.0), shift: down(VK_SHIFT.0), key: key.into(), name });
    }
    Press::Nothing
}

fn key_name(key: u16) -> String {
    let mut buf = [0u16; 40];
    let n = unsafe {
        let code = MapVirtualKeyW(key.into(), MAPVK_VK_TO_VSC_EX);
        // Arrows, Insert and their neighbours share codes with the number pad unless marked.
        let extended = matches!(key, 0x21..=0x2E) || code & 0xFF00 != 0;
        GetKeyNameTextW((((code & 0xFF) << 16) | ((extended as u32) << 24)) as i32, &mut buf)
    };
    let s = String::from_utf16_lossy(&buf[..n.max(0) as usize]);
    if s.len() > 1 && s.is_ascii() && s.chars().all(|c| !c.is_lowercase()) && s.chars().all(char::is_alphabetic) {
        s[..1].to_string() + &s[1..].to_lowercase() // "SPACE" on some layouts
    } else {
        s
    }
}

/// These would be lost for typing if they opened the wheel on their own.
pub fn needs_modifier(k: &Hotkey) -> bool {
    let types = matches!(k.key, 0x08 | 0x09 | 0x0D | 0x20 | 0x30..=0x39 | 0x41..=0x5A | 0x60..=0x6F | 0xBA..=0xC0 | 0xDB..=0xDF | 0xE2);
    types && !k.ctrl && !k.alt
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_videos_and_songs_go_to_the_player() {
        assert!(is_media(Path::new("a b.MP4")) && is_media(Path::new("c.opus")));
        assert!(!is_media(Path::new("cover.jpg")) && !is_media(Path::new("a.srt")) && !is_media(Path::new("folder")));
    }
}
