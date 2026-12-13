//! What `win` does on Windows, as far as Linux and macOS have it. There is no wheel and no tray icon here, so
//! the app ends with its window.

use std::path::Path;

pub fn title_bar(_: [u8; 3], _: bool) {}

pub fn clipboard() -> Option<String> {
    arboard::Clipboard::new().ok()?.get_text().ok()
}

pub fn recycle(p: &Path) -> bool {
    trash::delete(p).is_ok()
}

const OPEN: &str = if cfg!(target_os = "macos") { "open" } else { "xdg-open" };

pub fn open(p: &Path) {
    let _ = std::process::Command::new(OPEN).arg(p).spawn();
}

pub fn reveal(p: &Path) {
    if cfg!(target_os = "macos") {
        let _ = std::process::Command::new(OPEN).arg("-R").arg(p).spawn();
    } else if let Some(folder) = p.parent() {
        open(folder);
    }
}

/// Like "en".
pub fn language() -> Option<String> {
    let l = std::env::var("LC_ALL").or_else(|_| std::env::var("LANG")).ok()?;
    Some(hyper_dl::language::base(&l)).filter(|l| l.len() == 2)
}
