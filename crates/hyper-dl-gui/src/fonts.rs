//! The Windows fonts, mapped instead of read: they take no memory of their own beyond the parts in use,
//! and those are shared with every other program.

use eframe::egui::{self, FontFamily};
#[cfg(windows)]
use memmap2::Mmap;
use std::sync::Arc;
#[cfg(windows)]
use std::{
    collections::HashMap,
    sync::{LazyLock, Mutex},
};

/// For other scripts and symbols, in the order in which they are tried.
pub const OTHERS: [&str; 5] = ["seguisym.ttf", "Nirmala.ttc", "malgun.ttf", "msyh.ttc", "YuGothR.ttc"];

#[cfg(windows)]
pub fn get(name: &str) -> Option<&'static [u8]> {
    static OPEN: LazyLock<Mutex<HashMap<String, Option<&'static Mmap>>>> = LazyLock::new(Mutex::default);
    let mut open = OPEN.lock().unwrap();
    let map = open.entry(name.into()).or_insert_with(|| {
        let dir = std::env::var_os("WINDIR").map(std::path::PathBuf::from).unwrap_or("C:\\Windows".into()).join("Fonts");
        let file = std::fs::File::open(dir.join(name)).ok()?;
        // Safe as long as nobody changes the file, and Windows does not allow that for a mapped one.
        let map = unsafe { Mmap::map(&file) }.ok()?;
        Some(Box::leak(Box::new(map)))
    });
    map.map(|m| &m[..])
}

/// Elsewhere the fonts that come with the window library have to do.
#[cfg(not(windows))]
pub fn get(_: &str) -> Option<&'static [u8]> {
    None
}

/// The family for headings and buttons.
pub fn strong() -> FontFamily {
    FontFamily::Name("strong".into())
}

pub fn install(ctx: &egui::Context) {
    let mut fonts = egui::FontDefinitions::default();
    let standard = fonts.families[&FontFamily::Proportional].clone();
    let mut add = |name: &str| {
        fonts.font_data.insert(name.into(), Arc::new(egui::FontData::from_static(get(name)?)));
        Some(name.to_string())
    };
    let others: Vec<String> = OTHERS.iter().filter_map(|f| add(f)).collect();
    let (regular, semibold) = (add("segoeui.ttf"), add("seguisb.ttf"));
    let family = |main: Option<String>| -> Vec<String> {
        main.into_iter().chain(Some("phosphor".to_string())).chain(others.clone()).chain(standard.clone()).collect()
    };
    fonts.font_data.insert("phosphor".into(), Arc::new(egui_phosphor::Variant::Regular.font_data()));
    fonts.families.insert(FontFamily::Proportional, family(regular));
    fonts.families.insert(strong(), family(semibold));
    ctx.set_fonts(fonts);
}
