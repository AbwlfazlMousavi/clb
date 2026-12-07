//! The limits Claude's own `/usage` screen shows, read off that screen on request.
//!
//! The status line reports the 5-hour and the 7-day limit. The limit for one model family
//! ("Current week (Fable)") is only on the `/usage` screen: no hook and no file carries it. So
//! when asked, clb opens `/usage` in a session that waits for a prompt, reads the bars, and closes
//! it again with Esc. What was read is kept per account, with the time it was read.

use crate::config::Ctx;
use crate::state::Status;
use crate::util::{now_secs, sleep_ms};
use crate::{dialog, input, journal, registry, screen};
use anyhow::{bail, Result};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Bar {
    /// As Claude names it: `Current week (Fable)`.
    pub label: String,
    pub pct: f32,
    /// As Claude says it: `Resets Dec 5 at 1pm (Europe/London)`.
    pub resets: String,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct Read {
    /// Epoch seconds.
    pub read_at: u64,
    pub bars: Vec<Bar>,
}

/// The bars on a `/usage` screen: a name, under it a bar that ends in `NN% used`, under that
/// when it starts afresh.
pub fn parse(screen: &str) -> Vec<Bar> {
    let lines: Vec<&str> = screen.lines().map(str::trim).collect();
    let mut bars: Vec<Bar> = Vec::new();
    for (i, line) in lines.iter().enumerate() {
        let Some(before) = line.strip_suffix("% used") else { continue };
        let Some(pct) = before.rsplit(|c: char| !(c.is_ascii_digit() || c == '.')).next().and_then(|n| n.parse::<f32>().ok()) else { continue };
        let Some(label) = lines[..i].iter().rev().find(|l| !l.is_empty()) else { continue };
        if !label.starts_with("Current ") {
            continue;
        }
        let resets = lines.get(i + 1).filter(|l| l.starts_with("Resets")).map(|l| l.to_string()).unwrap_or_default();
        // The screen may be drawn more than once: the last drawing of a bar counts.
        bars.retain(|b| b.label != *label);
        bars.push(Bar { label: label.to_string(), pct, resets });
    }
    bars
}

/// When a bar starts afresh, short: `Resets Dec 5 at 1pm (Europe/London)` gives `Dec 5 1pm`.
pub fn short_reset(text: &str) -> String {
    let text = text.trim().strip_prefix("Resets").unwrap_or(text).trim();
    let text = text.split(" (").next().unwrap_or(text);
    text.replace(" at ", " ")
}

/// The bar for the whole week (all models), when the screen showed one.
pub fn week(bars: &[Bar]) -> Option<&Bar> {
    bars.iter().find(|b| b.label.to_lowercase().contains("all models"))
}

/// The bar for the Fable models, when the account has one.
pub fn fable(bars: &[Bar]) -> Option<&Bar> {
    bars.iter().find(|b| b.label.to_lowercase().contains("fable"))
}

fn file(ctx: &Ctx) -> std::path::PathBuf {
    ctx.paths.home.join("limits.json")
}

/// What was last read, per account.
pub fn load(ctx: &Ctx) -> BTreeMap<String, Read> {
    std::fs::read_to_string(file(ctx)).ok().and_then(|text| serde_json::from_str(&text).ok()).unwrap_or_default()
}

fn store(ctx: &Ctx, account: &str, bars: &[Bar]) -> Result<()> {
    let mut all = load(ctx);
    all.insert(account.to_string(), Read { read_at: now_secs(), bars: bars.to_vec() });
    std::fs::write(file(ctx), serde_json::to_string_pretty(&all)?)?;
    Ok(())
}

/// Open `/usage` in a session, read its bars, close it, and keep what was read for the
/// session's account. Only in a session that waits for a prompt: a running turn or an open
/// dialog is never disturbed.
pub fn read(ctx: &Ctx, id: &str, origin: &str) -> Result<Vec<Bar>> {
    let view = registry::get(ctx, id)?;
    if view.meta.headless {
        bail!("session {id} runs headless: it has no /usage screen to read (Claude's limits are those of its plan or API credit)");
    }
    if !view.alive || !matches!(view.status, Status::Idle | Status::Background(_)) {
        bail!("session {id} is not waiting for a prompt ({}); Claude's usage screen can only be opened in one that is", view.status.label());
    }
    let name = view.meta.tmux_name();
    if dialog::looks_open(&screen::peek(ctx, &name)?) {
        bail!("a dialog is open in session {id}");
    }
    input::send_text(ctx, id, "/usage", origin, false)?;
    // The numbers come from Claude's servers: give them a few seconds.
    let mut bars: Vec<Bar> = Vec::new();
    let mut same = 0;
    for _ in 0..40 {
        sleep_ms(300);
        let now = parse(&screen::peek(ctx, &name).unwrap_or_default());
        same = if !now.is_empty() && now == bars { same + 1 } else { 0 };
        bars = now;
        if same >= 2 {
            break;
        }
    }
    // Close the screen again, whatever it showed.
    ctx.tmux().send_keys(&name, &["Escape"])?;
    journal::append(&ctx.paths.session_dir(id), "clb", "Usage", serde_json::json!({"origin": origin, "bars": bars.len()}))?;
    if bars.is_empty() {
        bail!("Claude's usage screen showed no limits (it may not have loaded); look at the session's screen");
    }
    store(ctx, &view.meta.account, &bars)?;
    Ok(bars)
}

/// A session of an account in which `/usage` can be opened now.
pub fn session_for(ctx: &Ctx, account: &str) -> Option<String> {
    registry::list(ctx, false).into_iter().find(|v| v.alive && !v.meta.headless && v.meta.account == account && matches!(v.status, Status::Idle | Status::Background(_))).map(|v| v.meta.id)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_bars_of_claudes_usage_screen() {
        // As the CLI draws it (the middle of the screen is other things).
        let screen = "\
  Current session
  ███▌                                               7% used
  Resets 3pm (Europe/London)
  Plugin skill-listing footprint
  Total                       ~147 tok/turn
  Current week (all models)
  ██████████████████████████████████████▌            77% used
  Resets Dec 5 at 1pm (Europe/London)
  Current week (Fable)
  ████████████████████████████████████████████████▌  97% used
  Resets Dec 5 at 1pm (Europe/London)
  What's contributing to your usage?
  96%  Start fresh when you switch tasks · run /clear
  f to fix 2 of 4 · d to show day · w to show week · Esc to close";
        let bars = parse(screen);
        let rows: Vec<(&str, f32)> = bars.iter().map(|b| (b.label.as_str(), b.pct)).collect();
        assert_eq!(rows, [("Current session", 7.0), ("Current week (all models)", 77.0), ("Current week (Fable)", 97.0)]);
        assert_eq!(bars[2].resets, "Resets Dec 5 at 1pm (Europe/London)");
        assert_eq!(fable(&bars).map(|b| b.pct), Some(97.0));
        assert_eq!(week(&bars).map(|b| b.pct), Some(77.0));
        assert_eq!(short_reset("Resets Dec 5 at 1pm (Europe/London)"), "Dec 5 1pm");
        assert_eq!(short_reset("Resets 3pm (Europe/London)"), "3pm");
        // Other percentages on the screen are not bars; a screen without bars gives nothing.
        assert!(parse("96%  Start fresh when you switch tasks\n14% used by skills").is_empty());
        assert!(fable(&parse("Current week (all models)\n██ 10% used")).is_none());
    }
}
