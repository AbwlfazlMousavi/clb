//! What an API account spent, and how much of its credit is left.
//!
//! Claude's /usage screen shows no limits for an account that pays per use (an API key, or a
//! Console login): only what the session it is opened in has cost so far. What the account spent
//! comes from its headless sessions instead: Claude reports at the end of every turn what its
//! process has cost so far (`total_cost_usd`), and clb's runner writes that down (`Result` events,
//! see `headless`). Each process counts from nothing, so a session's cost is the sum over its
//! processes (an `Init` event starts one) of the last number each reported.
//!
//! The credit itself is not reported anywhere Claude Code can see. The user says what the Console
//! shows left (`clb accounts credit <name> <usd>`, or the page's card), and clb counts down from
//! that moment. A session that is forgotten leaves what it spent here first (`keep`), so the
//! count does not go back up.

use crate::config::Ctx;
use crate::journal::{self, Event};
use crate::util::now_secs;
use anyhow::{bail, Result};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

/// What the user said is left of an account's credit, and when.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Credit {
    pub usd: f64,
    /// Epoch seconds.
    pub set_at: u64,
}

/// Spending of a session that was forgotten since: kept so that it still counts.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Spend {
    pub account: String,
    /// When it was spent (epoch seconds).
    pub at: u64,
    pub usd: f64,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
struct Book {
    #[serde(default)]
    credit: BTreeMap<String, Credit>,
    #[serde(default)]
    forgotten: Vec<Spend>,
}

fn file(ctx: &Ctx) -> PathBuf {
    ctx.paths.home.join("credit.json")
}

fn load(ctx: &Ctx) -> Book {
    std::fs::read_to_string(file(ctx)).ok().and_then(|text| serde_json::from_str(&text).ok()).unwrap_or_default()
}

fn save(ctx: &Ctx, book: &Book) -> Result<()> {
    crate::config::write_private(&file(ctx), &serde_json::to_string_pretty(book)?)
}

/// What a session's events say it spent: (when, how much) per turn, in dollars.
pub fn spends(events: &[Event]) -> Vec<(u64, f64)> {
    let mut out = Vec::new();
    // What this process had reported so far.
    let mut so_far = 0.0_f64;
    for e in events.iter().filter(|e| e.src == crate::headless::SRC) {
        match e.event.as_str() {
            "Init" => so_far = 0.0,
            "Result" => {
                let Some(total) = e.payload.get("cost_usd").and_then(Value::as_f64) else { continue };
                // Less than before: a new process that started without an Init (one that failed
                // before it said hello).
                let more = if total + 1e-9 < so_far { total } else { total - so_far };
                so_far = total;
                if more > 0.0 {
                    out.push((e.ts / 1000, more));
                }
            }
            _ => {}
        }
    }
    out
}

/// A session's spending. Its event file is read again only when it has grown (the page asks
/// every few seconds).
fn session_spends(dir: &Path) -> Vec<(u64, f64)> {
    static READ: std::sync::Mutex<BTreeMap<PathBuf, (u64, Vec<(u64, f64)>)>> = std::sync::Mutex::new(BTreeMap::new());
    let size = std::fs::metadata(journal::file(dir)).map(|m| m.len()).unwrap_or(0);
    let mut read = READ.lock().unwrap_or_else(|p| p.into_inner());
    if let Some((seen, turns)) = read.get(dir) {
        if *seen == size {
            return turns.clone();
        }
    }
    let turns = spends(&journal::read_from(dir, 0).0);
    read.insert(dir.to_path_buf(), (size, turns.clone()));
    turns
}

/// An account's spending as clb knows it.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Spent {
    /// In every session clb ran for it (forgotten ones too).
    pub total: f64,
    /// The sessions with any spending that are still listed.
    pub sessions: usize,
    /// What the user said was left, and when.
    pub credit: Option<Credit>,
    /// Spent since then.
    pub since_credit: f64,
}

impl Spent {
    /// What is left of the credit: what the user said, less what was spent since.
    pub fn left(&self) -> Option<f64> {
        self.credit.as_ref().map(|c| c.usd - self.since_credit)
    }

    /// One line: `spent $12.34 in 3 sessions · $87.66 of $100.00 left`.
    pub fn line(&self) -> String {
        let mut line = format!("spent ${:.2}", self.total);
        if self.sessions > 0 {
            line.push_str(&format!(" in {} session{}", self.sessions, if self.sessions == 1 { "" } else { "s" }));
        }
        if let (Some(credit), Some(left)) = (&self.credit, self.left()) {
            line.push_str(&format!(" · ${:.2} of ${:.2} left", left, credit.usd));
        }
        line
    }
}

fn add(spent: &mut Spent, at: u64, usd: f64) {
    spent.total += usd;
    if spent.credit.as_ref().map_or(false, |c| at >= c.set_at) {
        spent.since_credit += usd;
    }
}

/// What an account spent in clb's sessions, and what is left of its credit.
pub fn spent(ctx: &Ctx, account: &str) -> Spent {
    spent_of(ctx, account, &crate::registry::list(ctx, true))
}

/// The same, with the sessions (ended ones too) listed already.
pub fn spent_of(ctx: &Ctx, account: &str, views: &[crate::state::SessionView]) -> Spent {
    let book = load(ctx);
    let mut spent = Spent { credit: book.credit.get(account).cloned(), ..Spent::default() };
    for kept in book.forgotten.iter().filter(|s| s.account == account) {
        add(&mut spent, kept.at, kept.usd);
    }
    for view in views.iter().filter(|v| v.meta.account == account && v.meta.headless) {
        let turns = session_spends(&ctx.paths.session_dir(&view.meta.id));
        if !turns.is_empty() {
            spent.sessions += 1;
        }
        for (at, usd) in turns {
            add(&mut spent, at, usd);
        }
    }
    spent
}

/// Say what is left of an account's credit now (the Console shows it), or forget it (None).
pub fn set_credit(ctx: &Ctx, account: &str, usd: Option<f64>) -> Result<()> {
    if let Some(usd) = usd {
        if !usd.is_finite() || usd < 0.0 || usd > 1_000_000.0 {
            bail!("{usd}: say how many dollars are left, as the Console shows it (for example 87.50)");
        }
    }
    let mut book = load(ctx);
    match usd {
        Some(usd) => {
            book.credit.insert(account.to_string(), Credit { usd, set_at: now_secs() });
        }
        None => {
            book.credit.remove(account);
        }
    }
    save(ctx, &book)
}

/// `87.50`, `$87.50`, `87,5`: dollars; `off`, `none`: no credit.
pub fn parse_amount(text: &str) -> Result<Option<f64>> {
    let text = text.trim();
    if matches!(text.to_ascii_lowercase().as_str(), "off" | "none" | "no" | "-") {
        return Ok(None);
    }
    let number = text.trim_start_matches('$').trim().replace(',', ".");
    match number.parse::<f64>() {
        Ok(usd) if usd.is_finite() && usd >= 0.0 => Ok(Some(usd)),
        _ => bail!("{text:?}: say how many dollars are left, as the Console shows it (for example 87.50), or off"),
    }
}

/// Before a session's folder is removed: keep what it spent, so that it still counts.
pub fn keep(ctx: &Ctx, account: &str, dir: &Path) {
    let turns = session_spends(dir);
    if turns.is_empty() {
        return;
    }
    let mut book = load(ctx);
    book.forgotten.extend(turns.into_iter().map(|(at, usd)| Spend { account: account.to_string(), at, usd }));
    let _ = save(ctx, &book);
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn event(ts_secs: u64, event: &str, payload: Value) -> Event {
        Event { ts: ts_secs * 1000, src: "run".into(), event: event.into(), payload }
    }

    #[test]
    fn what_each_turn_cost_from_the_running_totals() {
        let events = vec![
            event(100, "Init", json!({})),
            event(110, "Result", json!({"cost_usd": 1.5})),
            event(120, "Result", json!({"cost_usd": 4.0})),
            // Nothing said: nothing counted.
            event(125, "Result", json!({"cost_usd": null})),
            Event { ts: 126_000, src: "hook".into(), event: "Result".into(), payload: json!({"cost_usd": 99.0}) },
            // A new process (resumed): its numbers start again.
            event(200, "Init", json!({})),
            event(210, "Result", json!({"cost_usd": 0.25})),
            // One that started again without an Init.
            event(300, "Result", json!({"cost_usd": 0.1})),
        ];
        let got = spends(&events);
        let want = [(110, 1.5), (120, 2.5), (210, 0.25), (300, 0.1)];
        assert_eq!(got.len(), want.len(), "{got:?}");
        for ((at, usd), (want_at, want_usd)) in got.iter().zip(want) {
            assert_eq!(*at, want_at);
            assert!((usd - want_usd).abs() < 1e-9, "{usd} {want_usd}");
        }
    }

    #[test]
    fn what_is_left_counts_from_when_it_was_said() {
        let mut s = Spent { credit: Some(Credit { usd: 100.0, set_at: 1000 }), ..Spent::default() };
        add(&mut s, 999, 30.0);
        add(&mut s, 1000, 12.5);
        add(&mut s, 2000, 0.25);
        s.sessions = 2;
        assert_eq!(s.total, 42.75);
        assert_eq!(s.left(), Some(87.25));
        assert_eq!(s.line(), "spent $42.75 in 2 sessions · $87.25 of $100.00 left");
        assert_eq!(Spent::default().line(), "spent $0.00");
        assert_eq!(Spent::default().left(), None);
    }

    #[test]
    fn amounts_as_people_write_them() {
        assert_eq!(parse_amount("87.50").unwrap(), Some(87.5));
        assert_eq!(parse_amount(" $12 ").unwrap(), Some(12.0));
        assert_eq!(parse_amount("87,5").unwrap(), Some(87.5));
        assert_eq!(parse_amount("off").unwrap(), None);
        assert!(parse_amount("-3").is_err());
        assert!(parse_amount("lots").is_err());
        assert!(parse_amount("NaN").is_err());
    }
}
