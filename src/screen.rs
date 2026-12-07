//! A session's screen as text: exactly what the CLI is showing.

use crate::config::Ctx;
use crate::util::sleep_ms;
use anyhow::Result;

/// Trailing spaces removed, and the empty lines before the first and after the last line of text.
pub fn clean(raw: &str) -> String {
    let lines: Vec<&str> = raw.lines().map(|l| l.trim_end()).collect();
    let Some(start) = lines.iter().position(|l| !l.is_empty()) else { return String::new() };
    let end = lines.iter().rposition(|l| !l.is_empty()).map_or(0, |i| i + 1);
    lines[start..end].join("\n")
}

/// The screen once it has stopped changing (two equal reads), so a half-drawn frame is not shown.
pub fn snapshot(ctx: &Ctx, tmux_name: &str, history: u32) -> Result<String> {
    let tmux = ctx.tmux();
    // When the CLI has exited with an error, tmux adds its own "Pane is dead" line at the bottom,
    // which pushes the error message off the visible screen. Read the lines above it too.
    let dead = tmux.panes().get(tmux_name).map_or(false, |p| p.dead);
    let history = if dead { history.max(200) } else { history };
    let mut last = tmux.capture(tmux_name, history)?;
    for _ in 0..4 {
        sleep_ms(120);
        let next = tmux.capture(tmux_name, history)?;
        if next == last {
            break;
        }
        last = next;
    }
    Ok(clean(&last))
}

/// One quick read of the screen, for a view that asks again every second anyway.
pub fn peek(ctx: &Ctx, tmux_name: &str) -> Result<String> {
    let tmux = ctx.tmux();
    let dead = tmux.panes().get(tmux_name).map_or(false, |p| p.dead);
    Ok(clean(&tmux.capture(tmux_name, if dead { 200 } else { 0 })?))
}

/// A line of a styled read, as (character, dimmed) pairs. Only the dim attribute is followed
/// (`ESC[2m` on, `ESC[22m` or a reset off); every other code is dropped.
fn styled_chars(line: &str) -> Vec<(char, bool)> {
    let mut out = Vec::new();
    let mut dim = false;
    let mut chars = line.chars().peekable();
    while let Some(c) = chars.next() {
        if c != '\u{1b}' {
            out.push((c, dim));
            continue;
        }
        if chars.peek() != Some(&'[') {
            continue;
        }
        chars.next();
        let mut code = String::new();
        let mut last = ' ';
        for c in chars.by_ref() {
            if c.is_ascii_alphabetic() {
                last = c;
                break;
            }
            code.push(c);
        }
        if last != 'm' {
            continue;
        }
        // `38;5;246` and `38;2;r;g;b` are colours: their numbers are not attributes.
        let parts: Vec<&str> = code.split(';').collect();
        let mut i = 0;
        while i < parts.len() {
            match parts[i] {
                "" | "0" | "22" => dim = false,
                "2" => dim = true,
                "38" | "48" => i += if parts.get(i + 1) == Some(&"5") { 2 } else { 4 },
                _ => {}
            }
            i += 1;
        }
    }
    out
}

/// Texts Claude shows dimmed in an empty input box that are not a suggested prompt.
const INPUT_HINTS: &[&str] = &["Press up to edit queued messages"];

/// The next prompt Claude suggests: after a turn it shows one, dimmed, in the empty input box
/// (Tab takes it there). No hook reports it, so it is read off a styled screen. Typed text is not
/// dimmed, and the example of a new session (`Try "…"`) is not a suggestion for this conversation.
pub fn suggestion(styled: &str) -> Option<String> {
    let lines: Vec<Vec<(char, bool)>> = styled.lines().map(styled_chars).collect();
    let plain = |line: &Vec<(char, bool)>| line.iter().map(|(c, _)| *c).collect::<String>();
    let is_border = |line: &Vec<(char, bool)>| {
        let text = plain(line);
        let text = text.trim();
        text.starts_with("──") && text.ends_with('─')
    };
    // The input box: the last line that starts with `❯` and has a border line right above it.
    let at = (1..lines.len()).rev().find(|i| lines[*i].first().map(|(c, _)| *c) == Some('❯') && is_border(&lines[*i - 1]))?;
    // It is the box at the bottom of the screen: under it are only its border and Claude's status
    // lines, nothing of a conversation that went on.
    let below: Vec<String> = lines[at + 1..].iter().map(plain).filter(|l| !l.trim().is_empty()).collect();
    if below.iter().skip(1).any(|l| l.starts_with('❯') || l.starts_with('>') || l.starts_with('⏺')) {
        return None;
    }
    let rest: Vec<(char, bool)> = lines[at].iter().skip(1).cloned().collect();
    let text = rest.iter().map(|(c, _)| *c).collect::<String>().replace('\u{a0}', " ").trim().to_string();
    let dimmed = rest.iter().filter(|(c, _)| !c.is_whitespace() && *c != '\u{a0}').all(|(_, dim)| *dim);
    if text.is_empty() || !dimmed || text.starts_with("Try \"") || INPUT_HINTS.contains(&text.as_str()) {
        return None;
    }
    Some(text)
}

/// The suggestion of a session that is waiting for its next prompt, when it shows one.
pub fn suggested(ctx: &Ctx, view: &crate::state::SessionView) -> Option<String> {
    if view.meta.headless || !view.alive || !matches!(view.status, crate::state::Status::Idle | crate::state::Status::Background(_)) {
        return None;
    }
    suggestion(&ctx.tmux().capture_styled(&view.meta.tmux_name()).ok()?)
}

/// What Claude's own lines under its input box say about work that is going on. No hook reports
/// any of it: Claude working (`· esc to interrupt`), also when it went on by itself after work in
/// the background came back, and what still runs in the background after a turn (`· 1 shell ·`,
/// `· 2 background tasks ·`, `· ← 1 agent ·`).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Seen {
    pub working: bool,
    /// What runs in the background, in words that follow "waiting for": `shell response`,
    /// `2 shell responses`, `2 background tasks`, `1 agent`. Empty when nothing does.
    pub background: String,
}

/// `None` when the screen has no input box at its bottom (a dialog is open, or Claude has not started).
pub fn seen(screen: &str) -> Option<Seen> {
    let lines: Vec<&str> = screen.lines().collect();
    let border = |l: &str| l.trim().starts_with("──") && l.trim().ends_with('─');
    let at = (1..lines.len()).rev().find(|i| lines[*i].starts_with('❯') && border(lines[*i - 1]))?;
    let below: Vec<&str> = lines[at + 1..].iter().filter(|l| !l.trim().is_empty()).cloned().collect();
    // Only the box at the bottom counts: under it are its border, Claude's status lines and, while
    // agents run, a list of them (indented). A conversation that went on under it starts at the
    // left edge.
    if below.iter().skip(1).any(|l| l.starts_with('❯') || l.starts_with('>') || l.starts_with('⏺')) {
        return None;
    }
    let mut parts: Vec<String> = Vec::new();
    for part in below.iter().flat_map(|line| line.split('·')).map(|p| p.trim().trim_start_matches('←').trim()) {
        let Some((count, what)) = part.split_once(' ') else { continue };
        let Ok(n) = count.parse::<u32>() else { continue };
        match what {
            "shell" | "shells" if n == 1 => parts.push("shell response".into()),
            "shell" | "shells" => parts.push(format!("{n} shell responses")),
            "background task" | "background tasks" => parts.push(format!("{n} background task{}", if n == 1 { "" } else { "s" })),
            "agent" | "agents" => parts.push(format!("{n} agent{}", if n == 1 { "" } else { "s" })),
            _ => {}
        }
    }
    Some(Seen { working: below.iter().any(|line| line.contains("esc to interrupt")), background: parts.join(" and ") })
}

/// What Claude is doing: the last lines of the screen above its input box (the box, the status
/// line and the mode line under it say nothing about the work).
pub fn activity(screen: &str, max_lines: usize, max_chars: usize) -> String {
    let lines: Vec<&str> = screen.lines().collect();
    let border = |l: &str| l.trim().starts_with("──") && l.trim().ends_with('─');
    let end = (1..lines.len()).rev().find(|i| lines[*i].starts_with('❯') && border(lines[*i - 1])).map_or(lines.len(), |i| i - 1);
    let kept: Vec<&str> = lines[..end].iter().rev().filter(|l| !l.trim().is_empty()).take(max_lines).cloned().collect();
    let text = kept.into_iter().rev().collect::<Vec<_>>().join("\n");
    tail(&text, max_chars)
}

/// The screen as it was `back` lines further up in the terminal's scrollback: the page of `rows`
/// lines that ends `back` lines above the bottom. `back` 0 is the screen itself.
pub fn page(ctx: &Ctx, tmux_name: &str, back: u32, rows: usize) -> Result<String> {
    if back == 0 {
        return snapshot(ctx, tmux_name, 0);
    }
    let raw = ctx.tmux().capture(tmux_name, back)?;
    Ok(clean(&raw.lines().take(rows).collect::<Vec<_>>().join("\n")))
}

/// The bottom of a text: as many whole lines as fit in `max_chars`.
pub fn tail(text: &str, max_chars: usize) -> String {
    let mut kept: Vec<&str> = Vec::new();
    let mut used = 0;
    for line in text.lines().rev() {
        let cost = line.chars().count() + 1;
        if used + cost > max_chars && !kept.is_empty() {
            break;
        }
        used += cost;
        kept.push(line);
    }
    kept.reverse();
    let out = kept.join("\n");
    if out.chars().count() > max_chars {
        // One very long line: keep its end.
        let skip = out.chars().count() - max_chars;
        return out.chars().skip(skip).collect();
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cleaning_keeps_inner_blank_lines() {
        assert_eq!(clean("a  \n\n b \n   \n\n"), "a\n\n b");
        assert_eq!(clean("\n  \n top\n\nbottom\n\n"), " top\n\nbottom");
        assert_eq!(clean("\n\n"), "");
        assert_eq!(clean(""), "");
    }

    #[test]
    fn the_suggested_next_prompt_is_the_dimmed_text_in_the_input_box() {
        let border = "\u{1b}[38;5;244m────────────────────────── a name ─\u{1b}[39m";
        let screen = |input: &str| format!("⏺ Done.\n{border}\n{input}\n{border}\n  \u{1b}[2m⏵⏵ auto mode on\u{1b}[0m");
        // As the CLI draws it about 15 seconds after a turn.
        assert_eq!(suggestion(&screen("\u{1b}[39m❯\u{a0}\u{1b}[2mrun it\u{1b}[0m")).as_deref(), Some("run it"));
        assert_eq!(suggestion(&screen("❯\u{a0}\u{1b}[2;38;5;246mcommit this and push\u{1b}[22;39m")).as_deref(), Some("commit this and push"));
        // An empty box, typed text, the example of a new session, and a hint are not suggestions.
        assert_eq!(suggestion(&screen("\u{1b}[39m❯\u{a0}")), None);
        assert_eq!(suggestion(&screen("\u{1b}[39m❯\u{a0}run it")), None);
        assert_eq!(suggestion(&screen("❯\u{a0}\u{1b}[38;5;2mrun it\u{1b}[39m")), None, "a colour whose number is 2 is not the dim attribute");
        assert_eq!(suggestion(&screen("❯\u{a0}\u{1b}[2mTry \"write a test for <filepath>\"\u{1b}[0m")), None);
        assert_eq!(suggestion(&screen("❯\u{a0}\u{1b}[2mPress up to edit queued messages\u{1b}[0m")), None);
        assert_eq!(suggestion("no input box here\n\u{1b}[2mdim text\u{1b}[0m"), None);
        // A box further up, with the conversation gone on under it, is not the input box any more.
        let old = format!("{}\n> typed since\necho: typed since\n> ", screen("❯\u{a0}\u{1b}[2mrun it\u{1b}[0m"));
        assert_eq!(suggestion(&old), None);
    }

    #[test]
    fn work_that_goes_on_is_read_under_the_input_box() {
        let screen = |under: &str| format!("⏺ 1 shell is mentioned here · esc to interrupt\n──────── a name ─\n❯ \n────────────────\n  ◆ Opus │ ctx 6% │ $0.34\n  7d ███ 70%\n{under}");
        let read = |under: &str| seen(&screen(under)).unwrap();
        let says = |working: bool, background: &str| Seen { working, background: background.to_string() };
        // As the CLI draws them (taken from running sessions).
        assert_eq!(read("  ⏵⏵ auto mode on (shift+tab to cycle)"), says(false, ""));
        assert_eq!(read("  ⏵⏵ auto mode on · 1 shell · ↓ to manage"), says(false, "shell response"));
        assert_eq!(read("  ⏵⏵ auto mode on · 2 shells · ↓ to manage\n  ✘ Auto-update failed · Run claude doctor"), says(false, "2 shell responses"));
        assert_eq!(read("  ⏵⏵ auto mode on (shift+tab to cycle) · esc to interrupt"), says(true, ""));
        assert_eq!(read("  ⏵⏵ auto mode on (shift+tab to cycle) · esc to interrupt · ← 1 agent"), says(true, "1 agent"));
        assert_eq!(read("  ⏵⏵ auto mode on · 2 shells · esc to interrupt · ← 1 agent · ↓ to manage"), says(true, "2 shell responses and 1 agent"));
        assert_eq!(read("  ⏵⏵ auto mode on · 2 background tasks · esc to interrupt · ← 1 agent · ↓ to manage"), says(true, "2 background tasks and 1 agent"));
        assert_eq!(read("  ⏵⏵ auto mode on · 1 background task · ↓ to manage"), says(false, "1 background task"));
        // While agents run, Claude lists them under its status line (taken from a running session).
        let agents = "  ⏵⏵ auto mode on (shift+tab to cycle) · esc to interrupt · ↓ to manage\n                                        ✔ Update installed · Restart to update\n\n  ⏺ main\n  ◯ Explore  Reading trading/events.py market sweep … 3m 45s · ↓ 183.0k tokens\n  ◯ Explore  Grepping _assert_shaping in orders.py    3m 45s · ↓ 203.1k tokens\n  ◯ Explore  Reading trading/services/matching.py     3m 45s · ↓ 192.9k tokens";
        assert_eq!(read(agents), says(true, ""));
        // A hint is not a count.
        assert_eq!(read("  ⏵⏵ auto mode on (shift+tab to cycle) · ← for agents"), says(false, ""));
        // Only under the input box at the bottom; without one nothing is said.
        assert_eq!(seen("  ⏵⏵ auto mode on · 1 shell · ↓ to manage\nDo you want to proceed?\n❯ 1. Yes\n  2. No"), None);
        assert_eq!(seen(&format!("{}\n> typed since\necho: typed since\n> ", screen("  ⏵⏵ auto mode on · 1 shell · ↓ to manage"))), None);
        assert_eq!(seen(""), None);
    }

    #[test]
    fn what_claude_is_doing_is_above_the_input_box() {
        let screen = "❯ do the thing\n\n⏺ Bash(sleep 25)\n  ⎿  Running…\n\n✢ Frolicking… (8s · ↓ 322 tokens)\n──────── a name ─\n❯ \n────────────────\n  ◆ Opus │ ctx 6%\n  ⏵⏵ auto mode on · esc to interrupt";
        assert_eq!(activity(screen, 3, 500), "⏺ Bash(sleep 25)\n  ⎿  Running…\n✢ Frolicking… (8s · ↓ 322 tokens)");
        assert_eq!(activity(screen, 1, 500), "✢ Frolicking… (8s · ↓ 322 tokens)");
        // Without an input box (a dialog is open) it is the bottom of the screen.
        assert_eq!(activity("one\ntwo\nthree", 2, 500), "two\nthree");
    }

    #[test]
    fn tail_keeps_whole_lines_from_the_bottom() {
        let text = "one\ntwo\nthree\nfour";
        assert_eq!(tail(text, 100), text);
        assert_eq!(tail(text, 11), "three\nfour");
        assert_eq!(tail(text, 5), "four");
        assert_eq!(tail("abcdefghij", 4), "ghij");
    }
}
