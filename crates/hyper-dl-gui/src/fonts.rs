//! The fonts of the system, mapped instead of read: they take no memory of their own beyond the parts in use,
//! and those are shared with every other program.

use eframe::egui::{self, FontFamily};
use memmap2::Mmap;
use std::{
    collections::HashMap,
    path::{Path, PathBuf},
    sync::{Arc, LazyLock, Mutex},
};

/// File and, for collections, the number of the font in it. The first one that is there is used.
type Choice = &'static [(&'static str, u32)];

#[cfg(windows)]
const REGULAR: Choice = &[("segoeui.ttf", 0)];
#[cfg(windows)]
const STRONG: Choice = &[("seguisb.ttf", 0)];
/// For other scripts and symbols, in the order in which they are tried.
#[cfg(windows)]
pub const OTHERS: &[&str] = &["seguisym.ttf", "Nirmala.ttc", "malgun.ttf", "msyh.ttc", "YuGothR.ttc"];

#[cfg(target_os = "macos")]
const REGULAR: Choice = &[("HelveticaNeue.ttc", 0), ("Supplemental/Arial.ttf", 0)];
#[cfg(target_os = "macos")]
const STRONG: Choice = &[("HelveticaNeue.ttc", 1), ("Supplemental/Arial Bold.ttf", 0)];
#[cfg(target_os = "macos")]
pub const OTHERS: &[&str] = &["Supplemental/Arial Unicode.ttf", "Supplemental/Devanagari Sangam MN.ttc"];

// Debian, Fedora and Arch each have a folder of their own for the same fonts.
#[cfg(not(any(windows, target_os = "macos")))]
const REGULAR: Choice = &[
    ("truetype/noto/NotoSans-Regular.ttf", 0),
    ("google-noto/NotoSans-Regular.ttf", 0),
    ("noto/NotoSans-Regular.ttf", 0),
    ("truetype/dejavu/DejaVuSans.ttf", 0),
    ("dejavu-sans-fonts/DejaVuSans.ttf", 0),
    ("TTF/DejaVuSans.ttf", 0),
];
#[cfg(not(any(windows, target_os = "macos")))]
const STRONG: Choice = &[
    ("truetype/noto/NotoSans-Bold.ttf", 0),
    ("google-noto/NotoSans-Bold.ttf", 0),
    ("noto/NotoSans-Bold.ttf", 0),
    ("truetype/dejavu/DejaVuSans-Bold.ttf", 0),
    ("dejavu-sans-fonts/DejaVuSans-Bold.ttf", 0),
    ("TTF/DejaVuSans-Bold.ttf", 0),
];
#[cfg(not(any(windows, target_os = "macos")))]
pub const OTHERS: &[&str] = &[
    "truetype/dejavu/DejaVuSans.ttf",
    "truetype/noto/NotoNaskhArabic-Regular.ttf",
    "noto/NotoNaskhArabic-Regular.ttf",
    "truetype/noto/NotoSansDevanagari-Regular.ttf",
    "noto/NotoSansDevanagari-Regular.ttf",
    "opentype/noto/NotoSansCJK-Regular.ttc",
    "google-noto-cjk/NotoSansCJK-Regular.ttc",
    "noto-cjk/NotoSansCJK-Regular.ttc",
];

fn folder() -> PathBuf {
    if cfg!(windows) {
        std::env::var_os("WINDIR").map(PathBuf::from).unwrap_or("C:\\Windows".into()).join("Fonts")
    } else if cfg!(target_os = "macos") {
        "/System/Library/Fonts".into()
    } else {
        Path::new("/usr/share/fonts").into()
    }
}

pub fn get(name: &str) -> Option<&'static [u8]> {
    static OPEN: LazyLock<Mutex<HashMap<String, Option<&'static Mmap>>>> = LazyLock::new(Mutex::default);
    let mut open = OPEN.lock().unwrap();
    let map = open.entry(name.into()).or_insert_with(|| {
        let file = std::fs::File::open(folder().join(name)).ok()?;
        // Safe as long as nobody changes the file. Windows does not allow that for a mapped one, and elsewhere
        // updates put a new file in its place.
        let map = unsafe { Mmap::map(&file) }.ok()?;
        Some(Box::leak(Box::new(map)))
    });
    map.map(|m| &m[..])
}

/// The family for headings and buttons.
pub fn strong() -> FontFamily {
    FontFamily::Name("strong".into())
}

pub fn install(ctx: &egui::Context) {
    ctx.set_fonts(definitions());
}

fn definitions() -> egui::FontDefinitions {
    let mut fonts = egui::FontDefinitions::default();
    let standard = fonts.families[&FontFamily::Proportional].clone();
    let mut add = |name: &str, index: u32| {
        let key = format!("{name}#{index}");
        fonts.font_data.insert(key.clone(), Arc::new(egui::FontData { index, ..egui::FontData::from_static(get(name)?) }));
        Some(key)
    };
    let others: Vec<String> = OTHERS.iter().filter_map(|f| add(f, 0)).collect();
    let mut first = |all: Choice| all.iter().find_map(|(name, index)| add(name, *index));
    let (regular, semibold) = (first(REGULAR), first(STRONG));
    // The icon font has letters too, empty ones for its ligatures. So there must always be another font before it.
    let family = |main: Option<String>| -> Vec<String> {
        let main = main.or_else(|| standard.first().cloned());
        main.into_iter().chain(Some("phosphor".to_string())).chain(others.clone()).chain(standard.clone()).collect()
    };
    let families = [(FontFamily::Proportional, family(regular)), (strong(), family(semibold))];
    fonts.font_data.insert("phosphor".into(), Arc::new(egui_phosphor::Variant::Regular.font_data()));
    fonts.families.extend(families);
    fonts
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn letters_never_come_from_the_icon_font() {
        let f = definitions();
        for family in [FontFamily::Proportional, strong()] {
            let names = &f.families[&family];
            assert_ne!(names[0], "phosphor");
            assert!(names.iter().all(|n| f.font_data.contains_key(n)));
        }
        // Every file can be read, or the window could not open.
        let ctx = egui::Context::default();
        install(&ctx);
        let mut out = ctx.run_ui(Default::default(), |ui| {
            let width = |t: &str| ui.fonts_mut(|f| f.layout_no_wrap(t.into(), egui::FontId::new(20.0, strong()), egui::Color32::WHITE).size().x);
            assert!(width("Download") > 4.0 * width("D"));
        });
        out.textures_delta.clear();
    }
}
