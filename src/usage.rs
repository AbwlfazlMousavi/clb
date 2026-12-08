//! Each account's plan usage, read from the files a status-line script of the user's writes
//! (`<usage_dir>/<account>/<session>.json`). clb only reads them; it never asks Anthropic for
//! usage and never touches a login.

use crate::util::fmt_dur;
use serde_json::Value;
use std::path::Path;

#[derive(Clone, Debug, PartialEq)]
pub struct Window {
    pub pct: f64,
    pub resets_at: u64,
    /// When this number last changed (epoch seconds; 0 when nobody said): of two readings of the
    /// same limit, the newer one counts (see `limits::with_screen`).
    pub changed: u64,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Usage {
    pub five_hour: Option<Window>,
    pub seven_day: Option<Window>,
    /// When a session of this account last reported (epoch seconds). 0 = never.
    pub seen: u64,
}

fn num(v: Option<&Value>) -> Option<f64> {
    match v? {
        Value::Number(n) => n.as_f64(),
        Value::String(s) => s.parse().ok(),
        _ => None,
    }
}

/// One view from many session files. A window comes from the session whose reading of it changed
/// last (an idle session keeps repeating old numbers); a window that has already reset is left out.
pub fn merge(entries: &[Value], now: u64) -> Usage {
    let mut usage = Usage::default();
    let mut best: [Option<((f64, f64), Window)>; 2] = [None, None];
    for entry in entries {
        if let Some(seen) = num(entry.get("seen")) {
            usage.seen = usage.seen.max(seen as u64);
        }
        for (i, key) in ["five_hour", "seven_day"].iter().enumerate() {
            let Some(window) = entry.get(*key).filter(|w| w.is_object()) else { continue };
            let (Some(pct), Some(resets_at)) = (num(window.get("pct")), num(window.get("resets_at"))) else { continue };
            if resets_at <= now as f64 {
                continue;
            }
            let changed = num(window.get("changed")).unwrap_or(0.0);
            let rank = (changed, pct);
            if best[i].as_ref().map_or(true, |(r, _)| rank > *r) {
                best[i] = Some((rank, Window { pct, resets_at: resets_at as u64, changed: changed.max(0.0) as u64 }));
            }
        }
    }
    let [five, seven] = best;
    usage.five_hour = five.map(|(_, w)| w);
    usage.seven_day = seven.map(|(_, w)| w);
    usage
}

/// The usage of one account. `usage_dir` is the feed's `sessions` folder.
pub fn read(usage_dir: &Path, usage_key: &str, now: u64) -> Usage {
    let mut entries = Vec::new();
    if let Ok(dir) = std::fs::read_dir(usage_dir.join(usage_key)) {
        for file in dir.flatten() {
            let path = file.path();
            if path.extension().and_then(|e| e.to_str()) != Some("json") {
                continue;
            }
            if let Ok(text) = std::fs::read_to_string(&path) {
                if let Ok(value) = serde_json::from_str::<Value>(&text) {
                    entries.push(value);
                }
            }
        }
    }
    merge(&entries, now)
}

fn window_text(label: &str, w: &Option<Window>, now: u64) -> String {
    match w {
        Some(w) => format!("{label} {:.0}% (resets in {})", w.pct, fmt_dur(w.resets_at.saturating_sub(now))),
        None => format!("{label} –"),
    }
}

impl Usage {
    /// `5h 32% (resets in 31m) · 7d 6% (resets in 6d 14h) · seen 1m ago`
    pub fn line(&self, now: u64) -> String {
        if self.seen == 0 {
            return "no usage data yet".to_string();
        }
        format!(
            "{} · {} · seen {} ago",
            window_text("5h", &self.five_hour, now),
            window_text("7d", &self.seven_day, now),
            fmt_dur(now.saturating_sub(self.seen))
        )
    }

    /// `5h 32% · 7d 6%`, for buttons and narrow columns.
    pub fn short(&self) -> String {
        if self.seen == 0 {
            return "no data".to_string();
        }
        let part = |label: &str, w: &Option<Window>| match w {
            Some(w) => format!("{label} {:.0}%", w.pct),
            None => format!("{label} –"),
        };
        format!("{} · {}", part("5h", &self.five_hour), part("7d", &self.seven_day))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn newest_change_wins_and_ended_windows_are_dropped() {
        let now = 1_000_000;
        let entries = vec![
            // An idle session that still repeats an old 5h number.
            json!({"seen": now - 5, "five_hour": {"pct": 10.0, "resets_at": now + 600, "changed": now - 3000},
                   "seven_day": {"pct": 40.0, "resets_at": now + 90000, "changed": now - 3000}}),
            // The session that changed last.
            json!({"seen": now - 50, "five_hour": {"pct": 32.4, "resets_at": now + 600, "changed": now - 60}}),
            // A window whose reset time has passed.
            json!({"seen": now - 20, "seven_day": {"pct": 99.0, "resets_at": now - 1, "changed": now - 10}}),
            json!("not an object"),
        ];
        let u = merge(&entries, now);
        assert_eq!(u.five_hour, Some(Window { pct: 32.4, resets_at: now + 600, changed: now - 60 }));
        assert_eq!(u.seven_day, Some(Window { pct: 40.0, resets_at: now + 90000, changed: now - 3000 }));
        assert_eq!(u.seen, now - 5);
        assert_eq!(u.line(now), "5h 32% (resets in 10m) · 7d 40% (resets in 1d 1h) · seen 5s ago");
        assert_eq!(u.short(), "5h 32% · 7d 40%");
    }

    #[test]
    fn missing_account_folder_means_no_data() {
        let dir = tempfile::tempdir().unwrap();
        let u = read(dir.path(), "claude-account-9", 100);
        assert_eq!(u, Usage::default());
        assert_eq!(u.line(100), "no usage data yet");
    }

    #[test]
    fn reads_the_feed_files() {
        let dir = tempfile::tempdir().unwrap();
        let folder = dir.path().join("claude");
        std::fs::create_dir(&folder).unwrap();
        std::fs::write(
            folder.join("abc.json"),
            r#"{"account":"claude","session":"abc","seen":990,"seven_day":{"pct":7,"resets_at":5000,"changed":900}}"#,
        )
        .unwrap();
        std::fs::write(folder.join("broken.json"), "{").unwrap();
        std::fs::write(folder.join("note.txt"), "x").unwrap();
        let u = read(dir.path(), "claude", 1000);
        assert_eq!(u.five_hour, None);
        assert_eq!(u.seven_day, Some(Window { pct: 7.0, resets_at: 5000, changed: 900 }));
        assert_eq!(u.short(), "5h – · 7d 7%");
    }
}
