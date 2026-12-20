//! The limits Claude's own `/usage` screen shows, read off that screen on request.
//!
//! The status line reports the 5-hour and the 7-day limit. The limit for one model family
//! ("Current week (Fable)") is only on the `/usage` screen: no hook and no file carries it. So
//! when asked, clb opens `/usage` in a session that waits for a prompt, reads the bars, and closes
//! it again with Esc. What was read is kept per account, with the time it was read.
//!
//! The screen also shows the 5-hour and the weekly limit. Those count too: for each of them the
//! newer reading wins, the status line's or the screen's (`with_screen`), so a click on the
//! page's ⟳ brings every ring of the account up to date.

use crate::config::Ctx;
use crate::state::Status;
use crate::usage::{Usage, Window};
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
    /// The same as a moment (epoch seconds), worked out when it was read (`reset_moment`). None
    /// when Claude's words could not be read as one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resets_at: Option<u64>,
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
        bars.push(Bar { label: label.to_string(), pct, resets, resets_at: None });
    }
    bars
}

/// When a bar starts afresh, short: `Resets Dec 5 at 1pm (Europe/London)` gives `Dec 5 1pm`.
pub fn short_reset(text: &str) -> String {
    let text = text.trim().strip_prefix("Resets").unwrap_or(text).trim();
    let text = text.split(" (").next().unwrap_or(text);
    text.replace(" at ", " ")
}

/// The bar for the 5-hour limit ("Current session"), when the screen showed one.
pub fn session(bars: &[Bar]) -> Option<&Bar> {
    bars.iter().find(|b| b.label.to_lowercase().starts_with("current session"))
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
    let mut all: BTreeMap<String, Read> = std::fs::read_to_string(file(ctx)).ok().and_then(|text| serde_json::from_str(&text).ok()).unwrap_or_default();
    // Read before clb kept the moments (0.1.5 and older): worked out now.
    for read in all.values_mut() {
        for bar in read.bars.iter_mut().filter(|b| b.resets_at.is_none()) {
            bar.resets_at = reset_moment(&bar.resets, read.read_at);
        }
    }
    all
}

fn store(ctx: &Ctx, account: &str, read_at: u64, bars: &[Bar]) -> Result<()> {
    let mut all = load(ctx);
    all.insert(account.to_string(), Read { read_at, bars: bars.to_vec() });
    std::fs::write(file(ctx), serde_json::to_string_pretty(&all)?)?;
    Ok(())
}

/// Open `/usage` in a session, read its bars, close it, and keep what was read for the
/// session's account. Only in a session that waits for a prompt: a running turn or an open
/// dialog is never disturbed.
pub fn read(ctx: &Ctx, id: &str, origin: &str) -> Result<Vec<Bar>> {
    let view = registry::get(ctx, id)?;
    if view.meta.is_codex() { bail!("use /status in Codex to check usage"); }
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
    input::send_command(ctx, id, "/usage", origin)?;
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
    let read_at = now_secs();
    for bar in &mut bars {
        bar.resets_at = reset_moment(&bar.resets, read_at);
    }
    store(ctx, &view.meta.account, read_at, &bars)?;
    Ok(bars)
}

/// Which of an account's two limits came from Claude's /usage screen (not the status line).
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct FromScreen {
    pub five_hour: bool,
    pub seven_day: bool,
}

/// An account's 5-hour and weekly limit: for each, the newer of what its sessions' status lines
/// reported (`usage`) and what Claude's /usage screen showed when it was last read (`read`).
/// A screen reading counts only while its limit has not started afresh since.
pub fn with_screen(mut usage: Usage, read: Option<&Read>, now: u64) -> (Usage, FromScreen) {
    let mut from = FromScreen::default();
    let Some(read) = read else { return (usage, from) };
    for (slot, bar, taken) in [(&mut usage.five_hour, session(&read.bars), &mut from.five_hour), (&mut usage.seven_day, week(&read.bars), &mut from.seven_day)] {
        let Some((bar, resets_at)) = bar.and_then(|b| b.resets_at.filter(|&at| at > now).map(|at| (b, at))) else { continue };
        if slot.as_ref().map_or(true, |w| read.read_at > w.changed) {
            *slot = Some(Window { pct: f64::from(bar.pct), resets_at, changed: read.read_at });
            *taken = true;
        }
    }
    if from.five_hour || from.seven_day {
        usage.seen = usage.seen.max(read.read_at);
    }
    (usage, from)
}

/// An account's usage as every view shows it: the status lines' numbers, brought up to date by
/// the last /usage reading where that is newer.
pub fn usage_of(ctx: &Ctx, account: &crate::config::Account, now: u64) -> Usage {
    // An account whose status line something took out of the feed reports nothing: put it back.
    crate::feed::keep_wired(&ctx.cfg);
    let files = crate::usage::read(std::path::Path::new(&ctx.cfg.usage_dir), &account.usage_key, now);
    with_screen(files, load(ctx).get(&account.name), now).0
}

// ---- when a limit starts afresh, from Claude's words ------------------------------------------------

/// A date and a time of day on a clock (a time zone).
#[derive(Clone, Copy, Debug, PartialEq)]
struct Civil {
    year: i64,
    month: i64,
    day: i64,
    hour: i64,
    minute: i64,
}

trait Clock {
    /// The date and time at a moment (epoch seconds).
    fn civil(&self, at: i64) -> Option<Civil>;
    /// The moment of a date and time. A day past the month's end is in the next month.
    fn epoch(&self, c: &Civil) -> Option<i64>;
}

/// The Mac's own time zone.
struct Local;

impl Clock for Local {
    fn civil(&self, at: i64) -> Option<Civil> {
        let t = at as _;
        // SAFETY: localtime_r writes only into `tm`, which lives on this stack frame.
        let mut tm: libc::tm = unsafe { std::mem::zeroed() };
        if unsafe { libc::localtime_r(&t, &mut tm) }.is_null() {
            return None;
        }
        Some(Civil { year: i64::from(tm.tm_year) + 1900, month: i64::from(tm.tm_mon) + 1, day: i64::from(tm.tm_mday), hour: i64::from(tm.tm_hour), minute: i64::from(tm.tm_min) })
    }

    fn epoch(&self, c: &Civil) -> Option<i64> {
        // SAFETY: mktime reads and normalises only `tm`.
        let mut tm: libc::tm = unsafe { std::mem::zeroed() };
        tm.tm_year = i32::try_from(c.year - 1900).ok()?;
        tm.tm_mon = i32::try_from(c.month - 1).ok()?;
        tm.tm_mday = i32::try_from(c.day).ok()?;
        tm.tm_hour = i32::try_from(c.hour).ok()?;
        tm.tm_min = i32::try_from(c.minute).ok()?;
        // Summer time or not: whichever is in force on that day.
        tm.tm_isdst = -1;
        let t = unsafe { libc::mktime(&mut tm) };
        (t != -1).then_some(t as i64)
    }
}

/// A clock a fixed number of seconds east of UTC (UTC itself, and the tests).
struct Fixed(i64);

impl Clock for Fixed {
    fn civil(&self, at: i64) -> Option<Civil> {
        let local = at + self.0;
        let (year, month, day) = civil_from_days(local.div_euclid(86_400));
        let secs = local.rem_euclid(86_400);
        Some(Civil { year, month, day, hour: secs / 3600, minute: secs % 3600 / 60 })
    }

    fn epoch(&self, c: &Civil) -> Option<i64> {
        Some(days_from_civil(c.year, c.month, c.day) * 86_400 + c.hour * 3600 + c.minute * 60 - self.0)
    }
}

/// Days since 1970-01-01 of a date in the proleptic Gregorian calendar (H. Hinnant's method).
/// `day` may run past the month's end.
fn days_from_civil(year: i64, month: i64, day: i64) -> i64 {
    let y = if month <= 2 { year - 1 } else { year };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let doy = (153 * ((month + 9) % 12) + 2) / 5 + day - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

fn civil_from_days(days: i64) -> (i64, i64, i64) {
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    (yoe + era * 400 + i64::from(month <= 2), month, day)
}

/// The Mac's time zone by name (`Europe/Helsinki`): `TZ`, else where `/etc/localtime` points.
fn local_zone() -> Option<String> {
    if let Ok(tz) = std::env::var("TZ") {
        let tz = tz.trim_start_matches(':');
        if !tz.is_empty() {
            return Some(tz.rsplit("zoneinfo/").next().unwrap_or(tz).to_string());
        }
    }
    let link = std::fs::read_link("/etc/localtime").ok()?;
    link.to_string_lossy().split_once("zoneinfo/").map(|(_, zone)| zone.to_string())
}

/// When Claude's words say a limit starts afresh, as a moment (epoch seconds):
/// `Resets 6:39pm (Europe/Helsinki)` is today at that time, or tomorrow when it has passed;
/// `Resets Dec 14 at 1:59pm (Europe/Helsinki)` that day (next year's when the date has passed).
/// `read_at` is when the screen was read. Claude writes the time in the Mac's own time zone; a
/// time in another one (other than UTC) is not worked out.
pub fn reset_moment(text: &str, read_at: u64) -> Option<u64> {
    let text = text.trim();
    let (words, zone) = match text.strip_suffix(')').and_then(|t| t.rsplit_once(" (")) {
        Some((words, zone)) => (words, Some(zone.trim())),
        None => (text, None),
    };
    let utc = |z: &str| matches!(z, "UTC" | "GMT" | "Etc/UTC" | "Etc/GMT" | "Universal" | "Zulu");
    match zone {
        Some(z) if utc(z) => moment(words, read_at, &Fixed(0)),
        Some(z) if local_zone().as_deref() != Some(z) => None,
        _ => moment(words, read_at, &Local),
    }
}

fn moment(words: &str, read_at: u64, clock: &dyn Clock) -> Option<u64> {
    let words = words.trim();
    let words = words.strip_prefix("Resets").unwrap_or(words).trim();
    let (date, time) = match words.split_once(" at ") {
        Some((date, time)) => (Some(date.trim()), time.trim()),
        None => (None, words),
    };
    let (hour, minute) = time_of_day(time)?;
    let read = i64::try_from(read_at).ok()?;
    let today = clock.civil(read)?;
    let at = match date {
        None => {
            let then = Civil { hour, minute, ..today };
            let at = clock.epoch(&then)?;
            if at + 60 < read {
                clock.epoch(&Civil { day: then.day + 1, ..then })?
            } else {
                at
            }
        }
        Some(date) => {
            let (month, day, year) = month_day(date)?;
            let then = Civil { year: year.unwrap_or(today.year), month, day, hour, minute };
            let at = clock.epoch(&then)?;
            if year.is_none() && at + 86_400 < read {
                clock.epoch(&Civil { year: then.year + 1, ..then })?
            } else {
                at
            }
        }
    };
    u64::try_from(at).ok()
}

/// `6:39pm` gives (18, 39), `11pm` (23, 0), `12am` (0, 0), `23:05` (23, 5).
fn time_of_day(text: &str) -> Option<(i64, i64)> {
    let text = text.to_lowercase().replace(' ', "");
    let (digits, pm) = match (text.strip_suffix("am"), text.strip_suffix("pm")) {
        (Some(d), _) => (d, Some(false)),
        (_, Some(d)) => (d, Some(true)),
        _ => (text.as_str(), None),
    };
    let (hour, minute) = match digits.split_once(':') {
        Some((h, m)) => (h.parse::<i64>().ok()?, m.parse::<i64>().ok()?),
        None => (digits.parse::<i64>().ok()?, 0),
    };
    if !(0..60).contains(&minute) {
        return None;
    }
    let hour = match pm {
        Some(pm) if (1..=12).contains(&hour) => hour % 12 + if pm { 12 } else { 0 },
        None if (0..24).contains(&hour) => hour,
        _ => return None,
    };
    Some((hour, minute))
}

/// `Dec 14` gives (12, 14, None), `Dec 14, 2027` (12, 14, Some(2027)).
fn month_day(text: &str) -> Option<(i64, i64, Option<i64>)> {
    const MONTHS: [&str; 12] = ["jan", "feb", "mar", "apr", "may", "jun", "jul", "aug", "sep", "oct", "nov", "dec"];
    let text = text.replace(',', " ");
    let mut words = text.split_whitespace();
    let name = words.next()?.to_lowercase();
    let month = MONTHS.iter().position(|m| name.len() >= 3 && name.starts_with(m))? as i64 + 1;
    let day = words.next()?.parse::<i64>().ok().filter(|d| (1..=31).contains(d))?;
    let year = match words.next() {
        Some(y) => Some(y.parse::<i64>().ok()?),
        None => None,
    };
    Some((month, day, year))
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
        assert_eq!(session(&bars).map(|b| b.pct), Some(7.0));
    }

    fn at(clock: &dyn Clock, year: i64, month: i64, day: i64, hour: i64, minute: i64) -> u64 {
        clock.epoch(&Civil { year, month, day, hour, minute }).unwrap() as u64
    }

    #[test]
    fn claudes_words_for_when_a_limit_starts_afresh() {
        // Helsinki in winter: two hours east of UTC.
        let clock = Fixed(2 * 3600);
        let noon = at(&clock, 2026, 12, 8, 12, 0);
        let when = |words: &str| moment(words, noon, &clock);
        assert_eq!(when("Resets 6:39pm"), Some(at(&clock, 2026, 12, 8, 18, 39)));
        // A time that has passed today is tomorrow's.
        assert_eq!(when("Resets 11am"), Some(at(&clock, 2026, 12, 9, 11, 0)));
        assert_eq!(when("Resets 12am"), Some(at(&clock, 2026, 12, 9, 0, 0)));
        assert_eq!(when("Resets 12pm"), Some(noon));
        assert_eq!(when("Resets 23:05"), Some(at(&clock, 2026, 12, 8, 23, 5)));
        assert_eq!(when("Resets Dec 14 at 1:59pm"), Some(at(&clock, 2026, 12, 14, 13, 59)));
        assert_eq!(when("Resets Dec 14, 2027 at 9am"), Some(at(&clock, 2027, 12, 14, 9, 0)));
        // A date that has passed is next year's.
        assert_eq!(when("Resets Jan 2 at 9am"), Some(at(&clock, 2027, 1, 2, 9, 0)));
        // Tomorrow past the year's end.
        let late = at(&clock, 2026, 12, 31, 23, 50);
        assert_eq!(moment("Resets 10pm", late, &clock), Some(at(&clock, 2027, 1, 1, 22, 0)));
        assert_eq!(at(&clock, 2027, 1, 1, 22, 0) - at(&clock, 2026, 12, 31, 22, 0), 86_400);
        for nonsense in ["Resets soon", "Resets 25pm", "Resets 13pm", "Resets 9:75am", "Resets Smarch 3 at 1pm", "Resets Dec 40 at 1pm", ""] {
            assert_eq!(when(nonsense), None, "{nonsense}");
        }
        // UTC by name; a zone that is not the Mac's is not guessed at.
        let utc_noon = at(&Fixed(0), 2026, 12, 1, 12, 0);
        assert_eq!(reset_moment("Resets Dec 5 at 1pm (UTC)", utc_noon), Some(at(&Fixed(0), 2026, 12, 5, 13, 0)));
        assert_eq!(reset_moment("Resets Dec 5 at 1pm (Mars/Olympus_Mons)", utc_noon), None);
    }

    #[test]
    fn the_calendar_and_the_macs_clock() {
        for days in [-1_000_000, -1, 0, 1, 365, 10_957, 20_795, 2_932_896] {
            let (y, m, d) = civil_from_days(days);
            assert_eq!(days_from_civil(y, m, d), days, "{y}-{m}-{d}");
        }
        assert_eq!(civil_from_days(0), (1970, 1, 1));
        assert_eq!(civil_from_days(20_795), (2026, 12, 8));
        assert_eq!(days_from_civil(2028, 2, 30), days_from_civil(2028, 3, 1), "2028 is a leap year");
        // The Mac's own clock goes there and back, to the minute.
        let now = now_secs() as i64;
        let c = Local.civil(now).unwrap();
        assert_eq!(Local.epoch(&c), Some(now - now.rem_euclid(60)));
    }

    #[test]
    fn the_newer_reading_of_each_limit_wins() {
        let now = 1_800_000_000;
        let files = Usage {
            five_hour: Some(Window { pct: 30.0, resets_at: now + 3600, changed: now - 600 }),
            seven_day: Some(Window { pct: 50.0, resets_at: now + 300_000, changed: now - 10 }),
            seen: now - 5,
        };
        let bar = |label: &str, pct: f32, resets_at: Option<u64>| Bar { label: label.into(), pct, resets: String::new(), resets_at };
        let read = Read {
            read_at: now - 60,
            bars: vec![bar("Current session", 40.0, Some(now + 3000)), bar("Current week (all models)", 45.0, Some(now + 300_000)), bar("Current week (Fable)", 3.0, Some(now + 300_000))],
        };
        let (u, from) = with_screen(files.clone(), Some(&read), now);
        // The screen was read after the status line's 5-hour number last changed…
        assert_eq!(u.five_hour, Some(Window { pct: 40.0, resets_at: now + 3000, changed: now - 60 }));
        // …and before its weekly number changed.
        assert_eq!(u.seven_day, files.seven_day);
        assert_eq!(from, FromScreen { five_hour: true, seven_day: false });
        assert_eq!(u.seen, now - 5);
        // A limit that has started afresh since the screen was read, or a time that could not be
        // worked out, leaves the status line's number.
        let old = Read { read_at: now - 60, bars: vec![bar("Current session", 90.0, Some(now - 1)), bar("Current week (all models)", 99.0, None)] };
        assert_eq!(with_screen(files.clone(), Some(&old), now), (files.clone(), FromScreen::default()));
        assert_eq!(with_screen(files.clone(), None, now), (files.clone(), FromScreen::default()));
        // An account no status line reports for: the screen's numbers are all there is.
        let (u, from) = with_screen(Usage::default(), Some(&read), now);
        assert_eq!((u.five_hour.as_ref().map(|w| w.pct), u.seven_day.as_ref().map(|w| w.pct), u.seen), (Some(40.0), Some(45.0), now - 60));
        assert_eq!(from, FromScreen { five_hour: true, seven_day: true });
        assert_eq!(u.short(), "5h 40% · 7d 45%");
    }
}
