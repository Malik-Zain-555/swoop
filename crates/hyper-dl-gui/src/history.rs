//! Finished downloads, remembered between starts.

use crate::settings::{Quality, Settings};
use serde::{Deserialize, Serialize};
use std::path::PathBuf;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Past {
    pub url: String,
    pub title: String,
    pub thumb: Option<String>,
    pub quality: Quality,
    pub file: PathBuf,
    pub size: u64,
}

const MOST: usize = 500;

fn path() -> Option<PathBuf> {
    Some(Settings::path()?.with_file_name("history.json"))
}

/// Oldest first, without files that are gone.
pub fn load() -> Vec<Past> {
    path().and_then(|p| std::fs::read(p).ok()).map(|b| read(&b)).unwrap_or_default()
}

fn read(json: &[u8]) -> Vec<Past> {
    let all: Vec<Past> = serde_json::from_slice(json).unwrap_or_default();
    all.into_iter().filter(|p| p.file.exists()).collect()
}

pub fn save(all: &[Past]) {
    let Some(p) = path() else { return };
    let all = &all[all.len().saturating_sub(MOST)..];
    // Written next to it first, so that a crash cannot leave half a file.
    let part = p.with_extension("part");
    if let Ok(b) = serde_json::to_vec(all) {
        let _ = p.parent().map(std::fs::create_dir_all);
        if std::fs::write(&part, b).is_ok() {
            let _ = std::fs::rename(&part, &p);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_files_that_still_exist_come_back() {
        let here = std::env::current_exe().unwrap();
        let past = |file: PathBuf| Past { url: "u".into(), title: "t".into(), thumb: None, quality: Quality::Height(720), file, size: 7 };
        let json = serde_json::to_vec(&[past(here.clone()), past("no/such/file".into())]).unwrap();
        assert_eq!(read(&json), [past(here)]);
        assert!(read(b"broken").is_empty());
    }
}
