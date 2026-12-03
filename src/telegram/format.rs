//! Text and buttons for Telegram messages.

use crate::dialog::{label_hash, Choice};
use crate::keys::Key;
use serde_json::{json, Value};

/// Telegram's limit is 4096; this leaves room for a header and the markup.
pub const TEXT_BUDGET: usize = 3500;

pub fn escape(text: &str) -> String {
    text.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;")
}

fn units(text: &str) -> usize {
    text.encode_utf16().count()
}

/// Split a long text into parts of at most `limit` UTF-16 units (how Telegram counts), breaking
/// between paragraphs when possible, else between lines, else inside a line.
pub fn chunks(text: &str, limit: usize) -> Vec<String> {
    let mut parts: Vec<String> = Vec::new();
    let mut current = String::new();
    for line in text.split_inclusive('\n') {
        if units(&current) + units(line) > limit && !current.is_empty() {
            // Prefer to end the part at the last blank line, if that keeps most of it.
            let cut = current.rfind("\n\n").filter(|i| *i > current.len() / 2).map(|i| i + 2);
            match cut {
                Some(i) => {
                    let rest = current.split_off(i);
                    parts.push(std::mem::replace(&mut current, rest));
                }
                None => parts.push(std::mem::take(&mut current)),
            }
        }
        if units(line) > limit {
            // One line longer than a whole message.
            let mut piece = std::mem::take(&mut current);
            for c in line.chars() {
                if units(&piece) + c.len_utf16() > limit {
                    parts.push(std::mem::take(&mut piece));
                }
                piece.push(c);
            }
            current = piece;
        } else {
            current.push_str(line);
        }
    }
    if !current.trim().is_empty() {
        parts.push(current);
    }
    parts.into_iter().map(|p| p.trim_end_matches('\n').to_string()).filter(|p| !p.is_empty()).collect()
}

/// A screen, as fixed-width text.
pub fn pre(text: &str) -> String {
    format!("<pre>{}</pre>", escape(text))
}

/// In front of a button's data: the button does not call the bot, it copies the rest to the
/// clipboard of whoever taps it (Telegram allows 1 to 256 characters).
pub const COPY: &str = "copy\u{1f}";

/// A button that copies `text`, or nothing when Telegram would not take it.
pub fn copy_button(label: &str, text: &str) -> Option<(String, String)> {
    (1..=256).contains(&text.chars().count()).then(|| (label.to_string(), format!("{COPY}{text}")))
}

/// An inline keyboard from rows of (label, data).
pub fn keyboard(rows: &[Vec<(String, String)>]) -> Value {
    let button = |(label, data): &(String, String)| match data.strip_prefix(COPY) {
        Some(text) => json!({"text": label, "copy_text": {"text": text}}),
        None => json!({"text": label, "callback_data": data}),
    };
    let rows: Vec<Value> = rows.iter().filter(|row| !row.is_empty()).map(|row| Value::Array(row.iter().map(button).collect())).collect();
    json!({"inline_keyboard": rows})
}

/// A text with its Markdown tables drawn as fixed-width blocks, as HTML for an ordinary message
/// (which cannot hold a real table).
pub fn tables_html(text: &str) -> String {
    use crate::table::{parts, Part};
    parts(text)
        .iter()
        .map(|part| match part {
            Part::Text(text) => escape(text),
            Part::Table(table) => pre(&table.drawn()),
        })
        .collect::<Vec<_>>()
        .join("\n")
}

/// A text as plain words inside Markdown: its signs lose their meaning.
pub fn md_escape(text: &str) -> String {
    let mut out = String::new();
    for c in text.chars() {
        if "\\`*_{}[]()#+-.!|<>~".contains(c) {
            out.push('\\');
        }
        out.push(c);
    }
    out
}

/// Where a screen message is in the session's earlier lines, for its scroll buttons.
#[derive(Clone, Copy, Default)]
pub struct Scroll {
    /// Claude's full-screen mode: the conversation is inside Claude and scrolled with its keys.
    pub fullscreen: bool,
    /// How many lines above the bottom the shown page ends.
    pub back: u32,
    /// How many earlier lines the terminal has kept.
    pub kept: u32,
}

/// How far one press of Earlier or Later moves, in lines.
pub const SCROLL_STEP: u32 = 30;

/// What a button carries: an action, the session it is for, the dialog number it was shown for
/// (so a late press cannot answer a newer dialog) and one argument.
#[derive(Debug, PartialEq, Clone)]
pub struct Press {
    pub action: String,
    pub sid: String,
    pub bind: u64,
    pub arg: String,
}

pub fn data(action: &str, sid: &str, bind: u64, arg: &str) -> String {
    format!("{action}|{sid}|{bind}|{arg}")
}

pub fn parse(data: &str) -> Option<Press> {
    let mut parts = data.splitn(4, '|');
    let action = parts.next()?.to_string();
    let sid = parts.next().unwrap_or("").to_string();
    let bind = parts.next().unwrap_or("0").parse().ok()?;
    let arg = parts.next().unwrap_or("").to_string();
    if action.is_empty() || action.len() > 4 || !action.chars().all(|c| c.is_ascii_lowercase()) {
        return None;
    }
    if !sid.is_empty() && !crate::registry::valid_id(&sid) {
        return None;
    }
    Some(Press { action, sid, bind, arg })
}

/// The buttons under a screen. First the dialog's own choices, in Claude's words ("1. Yes"),
/// then the keys that are needed most. With `all`, every key there is.
///
/// A numbered choice presses its digit. A choice without a number carries its place in the list
/// and a short number of its label (`pk`), so it can only pick the choice it was shown for.
pub fn screen_keys(sid: &str, bind: u64, choices: &[Choice], all: bool, scroll: Scroll) -> Vec<Vec<(String, String)>> {
    let key = |k: Key| (k.label(), data("k", sid, bind, &k.code()));
    let mut rows: Vec<Vec<(String, String)>> = choices
        .iter()
        .enumerate()
        .map(|(i, c)| {
            vec![if c.key != 0 {
                (crate::util::truncate(&format!("{}. {}", c.key, c.label), 48), data("k", sid, bind, &c.key.to_string()))
            } else {
                (crate::util::truncate(&c.label, 48), data("pk", sid, bind, &format!("{}.{:04x}", i + 1, label_hash(&c.label))))
            }]
        })
        .collect();
    rows.push(vec![key(Key::Up), key(Key::Down), key(Key::Enter), key(Key::Escape)]);
    if all {
        rows.push((1..=5).map(|d| key(Key::Digit(d))).collect());
        rows.push([6, 7, 8, 9, 0].into_iter().map(|d| key(Key::Digit(d))).collect());
        rows.push(vec![key(Key::Tab), key(Key::ShiftTab), key(Key::Space), key(Key::Backspace)]);
        rows.push(vec![key(Key::Left), key(Key::Right), key(Key::PageUp), key(Key::PageDown)]);
        rows.push(vec![key(Key::Top), key(Key::Bottom), key(Key::SendNow)]);
    }
    // Through the conversation: Claude's own scroll keys in its full-screen mode, else the lines
    // the terminal has kept.
    let go = |label: &str, arg: String| (label.to_string(), data("sc", sid, 0, &arg));
    if scroll.fullscreen {
        rows.push(vec![go("↑ Earlier", "pu".into()), go("↓ Later", "pd".into()), go("Latest", "pl".into())]);
    } else {
        let mut row = Vec::new();
        if scroll.kept > scroll.back {
            row.push(go("↑ Earlier", format!("b{}", (scroll.back + SCROLL_STEP).min(scroll.kept))));
        }
        if scroll.back > 0 {
            let later = scroll.back.saturating_sub(SCROLL_STEP);
            row.push(go("↓ Later", if later == 0 { "e".into() } else { format!("b{later}") }));
            row.push(go("Latest", "e".into()));
        }
        rows.push(row);
    }
    rows.retain(|row| !row.is_empty());
    rows.push(vec![
        (if all { "Fewer keys" } else { "More keys" }.to_string(), data("sc", sid, 0, if all { "e" } else { "f" })),
        ("Refresh".to_string(), data("sc", sid, 0, if all { "f" } else { "e" })),
        ("Session".to_string(), data("s", sid, 0, "")),
    ]);
    rows
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn html_is_escaped_in_the_right_order() {
        assert_eq!(escape("a < b && c > d"), "a &lt; b &amp;&amp; c &gt; d");
        assert_eq!(pre("<script>"), "<pre>&lt;script&gt;</pre>");
    }

    #[test]
    fn short_text_is_one_part() {
        assert_eq!(chunks("hello\nworld", 100), ["hello\nworld"]);
        assert!(chunks("", 100).is_empty());
        assert!(chunks("\n\n", 100).is_empty());
    }

    #[test]
    fn long_text_is_split_between_paragraphs_and_nothing_is_lost() {
        let paragraph = "word ".repeat(30).trim().to_string();
        let text = vec![paragraph.clone(); 10].join("\n\n");
        let parts = chunks(&text, 400);
        assert!(parts.len() > 1);
        for part in &parts {
            assert!(part.encode_utf16().count() <= 400);
            assert!(part.starts_with("word") && part.ends_with("word"), "parts end at paragraph breaks");
        }
        assert_eq!(parts.join("\n\n"), text);
    }

    #[test]
    fn a_single_huge_line_and_non_latin_text_are_split_by_telegrams_count() {
        let line = "x".repeat(1000);
        let parts = chunks(&line, 300);
        assert_eq!(parts.len(), 4);
        assert_eq!(parts.concat(), line);

        // Each of these emoji is two UTF-16 units.
        let emoji = "🙂".repeat(100);
        for part in chunks(&emoji, 50) {
            assert!(part.encode_utf16().count() <= 50);
        }
        let persian = "سلام دنیا\n".repeat(200);
        let parts = chunks(&persian, 500);
        assert!(parts.iter().all(|p| p.encode_utf16().count() <= 500));
        assert_eq!(parts.join("\n") + "\n", persian);
    }

    #[test]
    fn button_data_round_trips_and_fits_telegrams_limit() {
        let d = data("k", "k3f9", 123456, "stab");
        assert!(d.len() <= 64);
        assert_eq!(parse(&d), Some(Press { action: "k".into(), sid: "k3f9".into(), bind: 123456, arg: "stab".into() }));
        assert_eq!(parse("m"), Some(Press { action: "m".into(), sid: "".into(), bind: 0, arg: "".into() }));
        assert_eq!(parse("na||0|2").unwrap().arg, "2");
    }

    #[test]
    fn scroll_buttons_under_a_screen() {
        let row = |scroll: Scroll| -> Vec<(String, String)> {
            screen_keys("k3f9", 7, &[], false, scroll).into_iter().find(|r| r.iter().any(|(l, _)| l.contains("Earlier") || l.contains("Later"))).unwrap_or_default()
        };
        let pairs = |scroll: Scroll| -> Vec<(String, String)> { row(scroll).into_iter().map(|(l, d)| (l, parse(&d).unwrap().arg)).collect() };
        let p = |l: &str, a: &str| (l.to_string(), a.to_string());
        // Nothing kept: no row. At the bottom: only up. Further up: both ways, and to the latest.
        assert!(row(Scroll { fullscreen: false, back: 0, kept: 0 }).is_empty());
        assert_eq!(pairs(Scroll { fullscreen: false, back: 0, kept: 100 }), [p("↑ Earlier", "b30")]);
        assert_eq!(pairs(Scroll { fullscreen: false, back: 30, kept: 100 }), [p("↑ Earlier", "b60"), p("↓ Later", "e"), p("Latest", "e")]);
        assert_eq!(pairs(Scroll { fullscreen: false, back: 90, kept: 100 }), [p("↑ Earlier", "b100"), p("↓ Later", "b60"), p("Latest", "e")]);
        assert_eq!(pairs(Scroll { fullscreen: false, back: 100, kept: 100 }), [p("↓ Later", "b70"), p("Latest", "e")]);
        // Claude's full-screen mode: its own keys.
        assert_eq!(pairs(Scroll { fullscreen: true, back: 0, kept: 0 }), [p("↑ Earlier", "pu"), p("↓ Later", "pd"), p("Latest", "pl")]);
    }

    #[test]
    fn a_copy_button_and_tables_for_an_ordinary_message() {
        let rows = vec![vec![("Send".to_string(), "sg|k3f9|0|".to_string()), copy_button("Copy", "run it").unwrap()]];
        let made = keyboard(&rows);
        assert_eq!(made["inline_keyboard"][0][0]["callback_data"], "sg|k3f9|0|");
        assert_eq!(made["inline_keyboard"][0][1], json!({"text": "Copy", "copy_text": {"text": "run it"}}));
        assert!(copy_button("Copy", "").is_none() && copy_button("Copy", &"x".repeat(257)).is_none());

        let html = tables_html("Fruit <b>\n\n| A | B |\n|---|---|\n| 1 | <2> |\n\nend");
        assert_eq!(html, "Fruit &lt;b&gt;\n\n<pre>A │ B\n──┼────\n1 │ &lt;2&gt;</pre>\n\nend");
        assert_eq!(md_escape("a*b_c [x] 1.5"), "a\\*b\\_c \\[x\\] 1\\.5");
    }

    #[test]
    fn made_up_button_data_is_refused() {
        for bad in ["", "|k3f9|0|", "k|../etc|0|", "k|k3f9|notanumber|1", "KILL|k3f9|0|", "toolong|k3f9|0|"] {
            assert_eq!(parse(bad), None, "{bad}");
        }
    }

    #[test]
    fn every_button_under_a_screen_is_a_known_key_or_action() {
        let choice = |key: u8, label: &str| Choice { key, label: label.to_string(), selected: key == 1 };
        let choices = vec![choice(1, "Yes"), choice(2, "Yes, and always allow access to this very long folder name that goes on"), choice(3, "No")];
        for all in [false, true] {
            let rows = screen_keys("k3f9", 7, &choices, all, Scroll::default());
            for row in &rows {
                for (label, d) in row {
                    assert!(d.len() <= 64 && label.chars().count() <= 48);
                    let press = parse(d).unwrap();
                    if press.action == "k" {
                        assert!(Key::parse(&press.arg).is_some());
                        assert_eq!(press.bind, 7);
                    }
                }
            }
            // The dialog's own words come first.
            assert_eq!(rows[0][0], ("1. Yes".to_string(), "k|k3f9|7|1".to_string()));
            assert!(rows[1][0].0.starts_with("2. Yes, and always allow") && rows[1][0].0.ends_with('…'));
        }
        // With every key shown, each key clb can press has a button.
        let every: Vec<String> = screen_keys("k3f9", 7, &[], true, Scroll::default()).into_iter().flatten().filter_map(|(_, d)| parse(&d)).filter(|p| p.action == "k").map(|p| p.arg).collect();
        for key in Key::all() {
            assert!(every.contains(&key.code()), "no button for {}", key.code());
        }
        assert_eq!(screen_keys("k3f9", 7, &[], false, Scroll::default()).len(), 2, "without a dialog: the four common keys and one row of actions");
        // Choices without numbers: the label alone, and a button that knows which choice it is for.
        let plain = vec![choice(0, "No, exit"), choice(0, "Yes, I trust this folder")];
        let rows = screen_keys("k3f9", 7, &plain, false, Scroll::default());
        assert_eq!(rows[1][0].0, "Yes, I trust this folder");
        let press = parse(&rows[1][0].1).unwrap();
        assert_eq!((press.action.as_str(), press.bind), ("pk", 7));
        assert_eq!(press.arg, format!("2.{:04x}", label_hash("Yes, I trust this folder")));
        assert!(rows[1][0].1.len() <= 64);
    }
}
