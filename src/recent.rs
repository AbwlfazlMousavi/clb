//! The folders sessions were started in most recently, offered again when starting a new one.

use crate::config::{write_private, Ctx};
use std::path::PathBuf;

const KEEP: usize = 8;

fn file(ctx: &Ctx) -> PathBuf {
    ctx.paths.home.join("recent.json")
}

pub fn load(ctx: &Ctx) -> Vec<String> {
    std::fs::read_to_string(file(ctx)).ok().and_then(|text| serde_json::from_str(&text).ok()).unwrap_or_default()
}

/// Put a folder at the front of the list.
pub fn note(ctx: &Ctx, path: &str) {
    let mut list = load(ctx);
    list.retain(|p| p != path);
    list.insert(0, path.to_string());
    list.truncate(KEEP);
    if let Ok(text) = serde_json::to_string(&list) {
        let _ = write_private(&file(ctx), &text);
    }
}
