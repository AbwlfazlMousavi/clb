//! The suggestions Claude itself shows while a `/command` or an `@file` is being typed.
//!
//! clb does not keep a list of its own. It types the text into the session's input box, reads the
//! list the CLI draws above the box, and takes the text out again. So the hints are exactly the
//! CLI's: its own commands, the user's commands and skills, and the files it finds.

use crate::config::Ctx;
use crate::util::sleep_ms;
use crate::{input, registry};
use anyhow::{bail, Result};

#[derive(Clone, Debug, PartialEq)]
pub struct Hint {
    /// What to write: `/model`, or a path such as `src/main.rs` (to be written as `@src/main.rs`).
    pub value: String,
    pub description: String,
    /// `command`, `path` or `other` (something else Claude can mention, shown but not a file).
    pub kind: &'static str,
}

/// What can be asked about: one word that starts with `/` or `@`.
pub fn valid_token(token: &str) -> bool {
    (token.starts_with('/') || token.starts_with('@'))
        && token.chars().count() <= 200
        && !token.chars().any(|c| c.is_whitespace() || c.is_control())
}

/// A border of the input box. The top one carries the session's name near its right end
/// (`────────── my session ─`), so it is not all line characters.
fn is_border(line: &str) -> bool {
    let t = line.trim();
    t.starts_with('─') && t.ends_with('─') && (t.chars().all(|c| c == '─') || t.starts_with("────"))
}

/// A row of the list for `@`: a sign, a space, then the name. `+` is a file or a folder; other
/// signs are other things Claude can mention (`◇` something of a plugin, `*` an agent).
fn marker(row: &str) -> Option<char> {
    let mut chars = row.chars();
    let sign = chars.next()?;
    (chars.next() == Some(' ') && !sign.is_alphanumeric() && !"-•⏺⎿>#│|/…↓↑".contains(sign)).then_some(sign)
}

/// Where a description starts in a command row: after the name and at least two spaces.
fn split_columns(text: &str) -> (&str, &str) {
    match text.find("  ") {
        Some(at) => (&text[..at], text[at..].trim()),
        None => (text.trim_end(), ""),
    }
}

/// The suggestion list on a screen: the rows the CLI draws next to its input box.
pub fn parse(screen: &str) -> Vec<Hint> {
    parse_marked(screen).0
}

/// The list, and what the row with the CLI's cursor (`❯`) says, when a row has it.
///
/// Newer CLIs draw the list under the input box, in place of the status line; older ones drew it
/// right above the box. Under the box comes first; what the status line says there (`◆ Opus …`)
/// is no list, so only a list with a command or a file in it counts.
fn parse_marked(screen: &str) -> (Vec<Hint>, Option<String>) {
    let lines: Vec<&str> = screen.lines().collect();
    // The input box: a line that starts with `❯`, with a border line right above it. The last one.
    let Some(input) = (1..lines.len()).rev().find(|i| lines[*i].starts_with('❯') && is_border(lines[*i - 1])) else {
        return (Vec::new(), None);
    };
    // What is being typed is an @file when the last word in the box starts with `@`: the rows are
    // then files, also one that starts with `/` (a whole path) and one without a sign (see `read_rows`).
    let files = lines[input].split_whitespace().last().map_or(false, |word| word.starts_with('@'));
    if input + 1 < lines.len() && is_border(lines[input + 1]) {
        let below = read_rows(lines[input + 2..].iter().copied().collect(), false, files);
        if below.0.iter().any(|h| h.kind != "other") {
            return below;
        }
    }
    read_rows(lines[..input - 1].iter().rev().copied().collect(), true, files)
}

/// A row that is only a path, as the CLI lists what is in a folder outside the project
/// (`@../` gives `../Dex/`, `../notes.md`: no `+` in front, no description).
fn bare_path(row: &str) -> bool {
    !row.is_empty() && !row.chars().any(char::is_whitespace) && (row.contains('/') || row.contains('.')) && !row.starts_with('@')
}

/// The rows of a list, read from the row next to the input box outwards (`upwards`: the rows
/// above it, nearest first). `files`: the list is for an `@file`.
fn read_rows(rows: Vec<&str>, upwards: bool, files: bool) -> (Vec<Hint>, Option<String>) {
    let mut marked: Option<String> = None;
    let mut hints: Vec<Hint> = Vec::new();
    // A description that runs on to a second row belongs to the row it continues.
    let mut carried = String::new();
    for line in rows.into_iter().take(if upwards { 12 } else { 40 }) {
        let indent = line.len() - line.trim_start().len();
        let text = line.trim();
        let row = text.strip_prefix('❯').map(str::trim_start).unwrap_or(text);
        // (A command whose name is too long for its column is drawn cut short from the left: `…:name`.)
        let hint = if files && !upwards && indent <= 6 && bare_path(row) {
            Some(Hint { value: row.to_string(), description: String::new(), kind: "path" })
        } else if !files && indent <= 4 && (row.starts_with('/') || row.starts_with('…')) {
            let (name, description) = split_columns(row);
            Some(Hint { value: name.to_string(), description: description.to_string(), kind: "command" })
        } else if indent <= 6 && marker(row).is_some() {
            let (name, description) = split_columns(&row[row.char_indices().nth(2).map_or(0, |(i, _)| i)..]);
            Some(Hint { value: name.to_string(), description: description.to_string(), kind: if row.starts_with('+') { "path" } else { "other" } })
        } else {
            None
        };
        match hint {
            Some(mut hint) => {
                if text.starts_with('❯') {
                    marked = Some(hint.value.clone());
                }
                if upwards && !carried.is_empty() {
                    hint.description = format!("{} {}", hint.description.trim_end_matches('…'), carried).trim().to_string();
                    carried.clear();
                }
                hints.push(hint);
            }
            // Far to the right and not a row of its own: the rest of a description.
            None if indent >= 16 && !text.is_empty() && !is_border(line) => {
                if upwards {
                    carried = format!("{text} {carried}").trim().to_string();
                } else if let Some(last) = hints.last_mut() {
                    last.description = format!("{} {}", last.description.trim_end_matches('…'), text).trim().to_string();
                }
            }
            // "↓ 12 more": the CLI scrolls the rest into view with ↓.
            None if !upwards && (text.starts_with('↓') || text.starts_with('↑')) => continue,
            None => break,
        }
    }
    if upwards {
        hints.reverse();
    }
    // A name the CLI had to cut short (`…`) cannot be written, so it is not offered.
    hints.retain(|h| !h.value.contains('…') && !h.value.is_empty());
    (hints, marked)
}

/// `../` for `@..`, `../../` for `@../..`: the folder that a word made only of `..` steps names.
fn folder_above(token: &str) -> Option<String> {
    let path = token.strip_prefix('@')?;
    (!path.is_empty() && path.split('/').all(|step| step == "..")).then(|| format!("{path}/"))
}

/// With `more`: at most this many suggestions, and at most this many presses of ↓ to find them.
/// (Newer CLIs show about twenty rows at a time, so ↓ has to go through those first.)
const MORE: usize = 60;
const MORE_STEPS: usize = 60;

/// Ask Claude what it suggests for a `/…` or `@…` that is being typed in a session.
///
/// The CLI shows a few rows at a time and scrolls with ↓. Without `more` the answer is what it
/// shows first; with `more`, ↓ is pressed to read further down the same list.
pub fn fetch(ctx: &Ctx, id: &str, token: &str, origin: &str, more: bool) -> Result<Vec<Hint>> {
    if !valid_token(token) {
        bail!("hints are for one word that starts with / or @");
    }
    let view = registry::get(ctx, id)?;
    if !view.alive {
        bail!("session {id} is not running");
    }
    if view.meta.headless {
        bail!("session {id} runs headless: it has no input box to suggest /commands or @files in");
    }
    if view.status.blocks_text() {
        return Err(input::DialogOpen("a dialog is open in the session, so nothing can be typed to ask for hints".into()).into());
    }
    let _lock = input::InputLock::take(&ctx.paths.session_dir(id))?;
    let tmux = ctx.tmux();
    let name = view.meta.tmux_name();
    // One of Claude's own lists is a dialog too, and no hook reports it: the screen shows it.
    if tmux.capture(&name, 0).map_or(false, |screen| crate::dialog::looks_open(&crate::screen::clean(&screen))) {
        return Err(input::DialogOpen("a dialog is open in the session, so nothing can be typed to ask for hints".into()).into());
    }
    tmux.send_literal(&name, token)?;
    // The list appears a moment after the last character; files can take a little longer.
    let mut found = Vec::new();
    let mut same = 0;
    for _ in 0..12 {
        sleep_ms(110);
        let now = tmux.capture(&name, 0).map(|screen| parse(&screen)).unwrap_or_default();
        same = if !now.is_empty() && now == found { same + 1 } else { 0 };
        found = now;
        // Three readings that say the same: files are found a little after the first rows show,
        // and a list that is still changing is not the answer.
        if same >= 2 {
            break;
        }
    }
    if more && !found.is_empty() {
        // ↓ only ever moves through an open list. It is pressed only while the screen shows one:
        // in an empty input box the same key would bring back an earlier prompt.
        // (A list of commands starts with its first row marked; a list of files with none.)
        let mut seen: Vec<String> = tmux.capture(&name, 0).ok().and_then(|screen| parse_marked(&screen).1).into_iter().collect();
        for _ in 0..MORE_STEPS {
            if found.len() >= MORE {
                break;
            }
            tmux.send_keys(&name, &["Down"])?;
            let mut marked = None;
            let mut rows = Vec::new();
            for _ in 0..4 {
                sleep_ms(70);
                (rows, marked) = tmux.capture(&name, 0).map(|screen| parse_marked(&screen)).unwrap_or_default();
                if marked.as_ref().map_or(false, |m| seen.last() != Some(m)) {
                    break;
                }
            }
            // The list is gone, the cursor did not move, or it is back on the first row: the end.
            // (A window whose rows all have names the CLI cut short gives no rows; that is not the end.)
            let Some(marked) = marked else { break };
            if seen.first() == Some(&marked) || seen.last() == Some(&marked) {
                break;
            }
            seen.push(marked);
            for row in rows {
                if !found.contains(&row) {
                    found.push(row);
                }
            }
        }
        found.truncate(MORE);
    }
    // `@..` (and `@../..`): Claude looks for files with those dots in their names; the folder above
    // is what is usually meant, so it is offered first.
    if let Some(up) = folder_above(token) {
        if !found.iter().any(|h| h.value == up) {
            found.insert(0, Hint { value: up, description: "the folder above".to_string(), kind: "path" });
        }
    }
    // Take the typed text out again, one Backspace per character.
    let erase: Vec<&str> = std::iter::repeat("BSpace").take(token.chars().count()).collect();
    tmux.send_keys(&name, &erase)?;
    let _ = origin;
    Ok(found)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_commands_the_cli_lists() {
        let screen = "\
⏺ earlier answer

  ❯ /model                          Switch model (currently Opus 5.5)
    /mobile                         Show QR code to download the Claude mobile
                                    app
    /morning                        Render the user's morning brief as a
                                    styled HTML artifact, or set it up as a r…
────────────────────────────────────────
❯ /mo
────────────────────────────────────────
  ◆ Opus 5.5 │ ctx 0%
  ⏵⏵ auto mode on (shift+tab to cycle)";
        let hints = parse(screen);
        let values: Vec<&str> = hints.iter().map(|h| h.value.as_str()).collect();
        assert_eq!(values, ["/model", "/mobile", "/morning"]);
        assert_eq!(hints[0].description, "Switch model (currently Opus 5.5)");
        assert_eq!(hints[1].description, "Show QR code to download the Claude mobile app");
        assert!(hints[2].description.starts_with("Render the user's morning brief as a styled HTML artifact"));
        assert!(hints.iter().all(|h| h.kind == "command"));
    }

    #[test]
    fn the_list_under_the_input_box() {
        // Newer CLIs: the list in place of the status line, with "↓ N more" under it.
        let screen = "\
✻ Brewed for 19m 9s · done 3:09 PM

─────────────────────────────────────────────────────────────────────── QA PWA ─
❯ /mo
────────────────────────────────────────────────────────────────────────────────
  ❯ /model                          Switch model (currently Opus 5.5)
    /mobile                         Show QR code to download the Claude mobil…
    /morning                        Render the user's morning brief as a styl…
    ↓ 12 more
";
        let (hints, marked) = parse_marked(screen);
        let values: Vec<&str> = hints.iter().map(|h| h.value.as_str()).collect();
        assert_eq!(values, ["/model", "/mobile", "/morning"]);
        assert_eq!(marked.as_deref(), Some("/model"));
        assert_eq!(hints[0].description, "Switch model (currently Opus 5.5)");
        let files = "\
─────────────────────────────────────────────────────────────────────── QA PWA ─
❯ @src
────────────────────────────────────────────────────────────────────────────────
    + ../../../sdk/typescript/src/
    + src/main.rs
    ↓ 3 more


";
        let values: Vec<String> = parse(files).into_iter().map(|h| h.value).collect();
        assert_eq!(values, ["../../../sdk/typescript/src/", "src/main.rs"]);
        assert!(parse(files).iter().all(|h| h.kind == "path"));
        // Only the status line under the box: no list.
        let idle = "────────────────\n❯ \n────────────────\n  ◆ Opus 5.5 │ ctx 0%\n  ⏵⏵ auto mode on";
        assert!(parse(idle).is_empty());
    }

    #[test]
    fn a_folder_outside_the_project() {
        // `@../`: the rows are only paths, with no `+` in front; the first one is marked.
        let screen = "\
─────────────────────────────────────────────────────── fix-chart-candle-holes ─
❯ @../
────────────────────────────────────────────────────────────────────────────────
  ❯ ../aff-mobile-design/
    ../Amnezia-Panel/
    ../notes.md
    ↓ 9 more
";
        let (hints, marked) = parse_marked(screen);
        let values: Vec<&str> = hints.iter().map(|h| h.value.as_str()).collect();
        assert_eq!(values, ["../aff-mobile-design/", "../Amnezia-Panel/", "../notes.md"]);
        assert!(hints.iter().all(|h| h.kind == "path"));
        assert_eq!(marked.as_deref(), Some("../aff-mobile-design/"));
        // A whole path is a file there, not a command; one the CLI cut short is left out.
        let whole = "────────\n❯ look at @../..\n────────\n    + /Users/me/notes.md\n    + /Users/me/a…/b.md\n";
        let hints = parse(whole);
        assert_eq!(hints.len(), 1);
        assert_eq!((hints[0].value.as_str(), hints[0].kind), ("/Users/me/notes.md", "path"));
        assert_eq!(folder_above("@..").as_deref(), Some("../"));
        assert_eq!(folder_above("@../..").as_deref(), Some("../../"));
        assert_eq!((folder_above("@../"), folder_above("@.."), folder_above("@src/.."), folder_above("/..")), (None, Some("../".to_string()), None, None));
        // Another session Claude can mention is no file, and the status line is no list.
        let other = "────────\n❯ @doc\n────────\n  ❯ @\"Docker dev staging prod\"   message session · on this machine\n";
        assert!(parse(other).is_empty());
        let none = "────────\n❯ @zzzz\n────────\n  ◆ Opus 5.5 │ ctx 0%\n  5h ███░░ 36% ⏳3h 6m │ 7d ██░ 92%\n  ⏵⏵ auto mode on (shift+tab to cycle)\n";
        assert!(parse(none).is_empty());
    }

    #[test]
    fn the_input_box_of_a_named_session() {
        // The top border carries the session's name; the status line under the box has several rows.
        let screen = "\
  ❯ /model                          Switch model (currently Opus 5.5)
    /mobile                         Show QR code to download the Claude mobile
                                    app
───────────────────────────────────────────────────────────────────── rc-check ─
❯ /mo
────────────────────────────────────────────────────────────────────────────────
  ◆ Opus 5.5 │ ctx 0% / 1M │ $0.00 │ 0m58s
  7d ██████░░░░ 63% ⏳2d 23h
  ⏵⏵ auto mode on (shift+tab to cycle)";
        let values: Vec<String> = parse(screen).into_iter().map(|h| h.value).collect();
        assert_eq!(values, ["/model", "/mobile"]);
        let files = "\
    + model-notes.txt
    + src/
    ◇ plugin:acme-tools:billing…     Create and send invoices with the billing …
──────────────────────────────────────────── a name with spaces · and signs ─
❯ @
────────────────────────────────────────────────────────────────────────────────";
        let values: Vec<String> = parse(files).into_iter().map(|h| h.value).collect();
        assert_eq!(values, ["model-notes.txt", "src/"], "a name the CLI cut short is left out");
        // Text that only looks like a border is not one.
        assert!(parse("    /model   Switch model\n─ not a border\n❯ /mo\n────").is_empty());
    }

    #[test]
    fn a_command_name_the_cli_cut_short() {
        // It cannot be written, so it is not offered; the rows around it still are, and the
        // cursor on it is still seen (that is how reading further down the list knows it moved).
        let screen = "\
    /docs                           docs (editable docs people share and
                                    comment on; the default for any do…
  ❯ …:android-emulator-qa-guidance  (claude-android-qa-plugin) This skill
                                    should be used when validating And…
    /access                         View the verification programs your
────────────────────────────────────────────────────────────────────── named ─
❯ /
──────────────────────────────────────────────────────────────────────────────";
        let (hints, marked) = parse_marked(screen);
        let values: Vec<&str> = hints.iter().map(|h| h.value.as_str()).collect();
        assert_eq!(values, ["/docs", "/access"]);
        assert_eq!(marked.as_deref(), Some("…:android-emulator-qa-guidance"));
        assert!(hints[0].description.starts_with("docs (editable docs people share and comment on"));
    }

    #[test]
    fn the_files_the_cli_lists() {
        let screen = "\
    + src/
    + src/main.rs
    + src/utils/
    + src/utils/helpers.rs
    + /Users/x/.claude-account-3/skills/notes-1aa2-4…/
────────────────
❯ @src/
────────────────";
        let hints = parse(screen);
        let values: Vec<&str> = hints.iter().map(|h| h.value.as_str()).collect();
        assert_eq!(values, ["src/", "src/main.rs", "src/utils/", "src/utils/helpers.rs"], "a name cut short with … is left out");
        assert!(hints.iter().all(|h| h.kind == "path"));

        let mixed = "\
    + docs/
    + README.md
    ◇ plugin:acme-tools:billing     Create and send invoices with the billing
────
❯ @
────";
        let hints = parse(mixed);
        assert_eq!(hints.len(), 3);
        assert_eq!((hints[2].kind, hints[2].value.as_str()), ("other", "plugin:acme-tools:billing"));
        assert_eq!(hints[2].description, "Create and send invoices with the billing");
    }

    #[test]
    fn a_row_for_an_agent_does_not_cut_the_list() {
        // What the CLI showed for `fix @do please`: the best match is above the agent's row.
        let screen = "\
    + docs/
    * writing:document-review (agent)   Reviews documents for tone and cl…
  ❯ + docs/guide.md
    + /Users/x/.claude-account-3/
──────────────────────────────────────────────────────────────── a name ─
❯ fix @do please
──────────────────────────────────────────────────────────────────────────";
        let (hints, marked) = parse_marked(screen);
        let rows: Vec<(&str, &str)> = hints.iter().map(|h| (h.kind, h.value.as_str())).collect();
        assert_eq!(rows, [("path", "docs/"), ("other", "writing:document-review (agent)"), ("path", "docs/guide.md"), ("path", "/Users/x/.claude-account-3/")]);
        assert_eq!(marked.as_deref(), Some("docs/guide.md"));
        // A list in Claude's answer, right above the input box, is not a list of suggestions.
        assert!(parse("  - one\n  - two\n  • three\n────\n❯ \n────").is_empty());
    }

    #[test]
    fn nothing_when_no_list_is_shown() {
        // An empty input box, with text right above it that is not a list.
        assert!(parse("⏺ /model is a command\n────\n❯ \n────").is_empty());
        // A list-looking row that is not right above the box.
        assert!(parse("    /model   Switch model\n\nsome text\n────\n❯ hello\n────").is_empty());
        assert!(parse("no input box here").is_empty());
        assert!(parse("").is_empty());
    }

    #[test]
    fn only_one_word_can_be_asked_about() {
        for good in ["/", "/mo", "@", "@src/ma", "@پوشه/"] {
            assert!(valid_token(good), "{good}");
        }
        for bad in ["", "mo", "/two words", "@a\nb", "hello /x", &format!("/{}", "x".repeat(200))] {
            assert!(!valid_token(bad), "{bad}");
        }
    }
}
