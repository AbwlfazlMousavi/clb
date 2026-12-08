//! What a dialog on a session's screen offers: its numbered choices, as the CLI draws them, and
//! whether one of them is the place to write an answer of one's own.
//!
//! This is how a question looks on the screen:
//!
//! ```text
//! ❯ 1. Red
//!      Make the button red.
//!   2. Green
//!   3. Blue
//!   4. Type something.
//! ──────────────────────
//!   5. Chat about this
//! ```
//!
//! Some dialogs (the first one in a new folder: "is this a folder you trust?") draw their choices
//! without numbers. Those are picked by moving the cursor (`❯`) to one and pressing Enter:
//!
//! ```text
//!  ❯ No, exit
//!    Yes, I trust this folder
//!
//!  Enter to confirm · Esc to cancel
//! ```

#[derive(Clone, Debug, PartialEq)]
pub struct Choice {
    /// The digit that picks it; 0 when the dialog draws its choices without numbers.
    pub key: u8,
    pub label: String,
    /// The CLI's cursor (`❯`) is on it.
    pub selected: bool,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Dialog {
    pub choices: Vec<Choice>,
    /// The digit of the choice that takes typed text ("Type something."), when there is one.
    pub own_answer: Option<u8>,
}

/// `  ❯ 2. Green` gives (selected, 2, "Green"). Only one-digit numbers: a dialog never has more.
fn choice_line(line: &str) -> Option<Choice> {
    let text = line.trim_start();
    let (selected, text) = match text.strip_prefix('❯') {
        Some(rest) => (true, rest.trim_start()),
        None => (false, text),
    };
    let mut chars = text.chars();
    let key = chars.next()?.to_digit(10)? as u8;
    let label = chars.as_str().strip_prefix(". ")?.trim();
    (!label.is_empty() && key >= 1).then(|| Choice { key, label: label.to_string(), selected })
}

/// The line a dialog ends with, when the bottom of the screen is a dialog: the CLI ends every
/// dialog with a line that says how to leave it (`Esc to cancel`, `Esc to exit`).
fn footer(lines: &[&str]) -> Option<usize> {
    let mut read = 0;
    for (at, line) in lines.iter().enumerate().rev() {
        let line = line.trim();
        // Empty rows and the lines of a frame say nothing. (The CLI closes a question with a
        // line that carries the session's name: `──────── my session ─`.)
        if line.is_empty() || (line.starts_with('─') && line.ends_with('─')) {
            continue;
        }
        // An input box under it: that dialog is over, only its text is still on the screen.
        if line.starts_with('❯') || line.starts_with('>') {
            return None;
        }
        if line.contains("Esc to ") {
            return Some(at);
        }
        read += 1;
        if read >= 3 {
            break;
        }
    }
    None
}

/// Whether the bottom of the screen is a dialog. Claude's own pickers, such as the list of models
/// or the question about a new folder, are dialogs too, and no hook reports those.
pub fn looks_open(screen: &str) -> bool {
    footer(&screen.lines().collect::<Vec<_>>()).is_some()
}

/// A short number for a label, so a button can say which choice it was made for.
pub fn label_hash(label: &str) -> u16 {
    let mut hash: u32 = 0x811c_9dc5;
    for byte in label.bytes() {
        hash = (hash ^ byte as u32).wrapping_mul(0x0100_0193);
    }
    (hash ^ (hash >> 16)) as u16
}

/// Where a row's text starts (in characters), and the text, with the cursor sign taken off.
fn row_text(line: &str) -> (usize, &str, bool) {
    let indent = line.chars().take_while(|c| *c == ' ').count();
    let text = line.trim_start();
    match text.strip_prefix('❯') {
        Some(rest) => (indent + 1 + rest.chars().take_while(|c| *c == ' ').count(), rest.trim(), true),
        None => (indent, text.trim_end(), false),
    }
}

/// Choices without numbers: the rows right above the dialog's last line, one of them with the
/// cursor on it, all starting in the same column. A row further to the right continues the
/// choice above it. Anything else there means it is not such a list, and nothing is offered.
fn plain_choices(lines: &[&str], footer: usize) -> Vec<Choice> {
    let mut end = footer;
    while end > 0 && lines[end - 1].trim().is_empty() {
        end -= 1;
    }
    let mut start = end;
    while start > 0 && !lines[start - 1].trim().is_empty() {
        start -= 1;
    }
    let rows: Vec<(usize, &str, bool)> = lines[start..end].iter().map(|l| row_text(l)).collect();
    let cursors: Vec<&(usize, &str, bool)> = rows.iter().filter(|r| r.2).collect();
    if cursors.len() != 1 {
        return Vec::new();
    }
    let column = cursors[0].0;
    let mut choices: Vec<Choice> = Vec::new();
    for (at, text, selected) in rows {
        if at == column && !text.is_empty() {
            choices.push(Choice { key: 0, label: text.to_string(), selected });
        } else if at < column || choices.is_empty() {
            return Vec::new();
        }
    }
    if (2..=9).contains(&choices.len()) {
        choices
    } else {
        Vec::new()
    }
}

/// The choices of the dialog that is on the screen now. Call it only while a dialog is open:
/// an ordinary answer with a numbered list in it looks the same.
pub fn read(screen: &str) -> Dialog {
    let lines: Vec<&str> = screen.lines().collect();
    // A clean list right above the dialog's last line, with the cursor on a row of it and no
    // numbers: a dialog that draws its choices without numbers.
    if let Some(footer) = footer(&lines) {
        let plain = plain_choices(&lines, footer);
        if !plain.is_empty() && plain.iter().all(|c| choice_line(&c.label).is_none()) {
            return Dialog { choices: plain, own_answer: None };
        }
    }
    let mut choices: Vec<Choice> = Vec::new();
    for line in screen.lines() {
        let Some(choice) = choice_line(line) else { continue };
        // A "1." starts a list; the last list on the screen is the dialog (it is at the bottom).
        if choice.key == 1 {
            choices.clear();
        } else if choices.last().map_or(true, |last| last.key + 1 != choice.key) {
            // Not the next number: it does not belong to the list.
            continue;
        }
        choices.push(choice);
    }
    let own_answer = choices.iter().find(|c| c.label.to_lowercase().starts_with("type something")).map(|c| c.key);
    Dialog { choices, own_answer }
}

#[cfg(test)]
mod tests {
    use super::*;

    const QUESTION: &str = "\
⏺ Before I start:
  1. this numbered line is part of the answer above
  2. and so is this one
────────────────────────────────────────
 ☐ Colour

Which colour should the button be?

❯ 1. Red
     Make the button red.
  2. Green
     Make the button green.
  3. Blue
     Make the button blue.
  4. Type something.
────────────────────────────────────────
  5. Chat about this

Enter to select · ↑/↓ to navigate · Esc to cancel";

    #[test]
    fn a_question_with_a_place_for_an_own_answer() {
        let dialog = read(QUESTION);
        let labels: Vec<(u8, &str)> = dialog.choices.iter().map(|c| (c.key, c.label.as_str())).collect();
        assert_eq!(labels, [(1, "Red"), (2, "Green"), (3, "Blue"), (4, "Type something."), (5, "Chat about this")]);
        assert!(dialog.choices[0].selected && !dialog.choices[1].selected);
        assert_eq!(dialog.own_answer, Some(4));
    }

    #[test]
    fn a_permission_prompt_has_no_place_for_text() {
        let screen = "\
 touch file.txt
 Do you want to proceed?
 ❯ 1. Yes
   2. Yes, and always allow access to
      /private/tmp/x from this project
   3. Yes, and switch to auto mode · auto mode handles these prompts for you
   4. No

 Esc to cancel · Tab to amend";
        let dialog = read(screen);
        assert_eq!(dialog.choices.len(), 4);
        assert_eq!(dialog.choices[1].label, "Yes, and always allow access to");
        assert_eq!(dialog.choices[3].label, "No");
        assert_eq!(dialog.own_answer, None);
    }

    #[test]
    fn after_the_cursor_moved_to_the_text_row() {
        let dialog = read("  1. Red\n  2. Blue\n❯ 3. Type something.\n──\n  4. Chat about this");
        assert_eq!(dialog.own_answer, Some(3));
        assert!(dialog.choices[2].selected);
    }

    #[test]
    fn a_dialog_is_known_by_its_last_line() {
        assert!(looks_open(QUESTION));
        assert!(looks_open("Select model\n  1. Default\n  2. Sonnet\nEnter to confirm · Esc to exit\n\n"));
        assert!(!looks_open("⏺ Here is a list:\n  1. one\n  2. two\n────\n❯ \n────\n  ⏵⏵ auto mode on"));
        assert!(!looks_open("Press Esc to cancel was mentioned long ago\nline\nline\nline\n❯ "));
        // An answered dialog whose text is still above the input box is not open any more.
        assert!(!looks_open("  2. Blue\nEnter to select · Esc to cancel\n⏺ you picked Blue\n────\n❯ \n────\n  ⏵⏵ auto mode on"));
        assert!(!looks_open("  2. Blue\nEnter to select · Esc to cancel\nyou picked Blue\n> "));
        // The real CLI closes a question with one more line of its frame, with or without the session's name.
        assert!(looks_open(&format!("{QUESTION}\n───────────────────────────────── my session ─\n")));
        assert!(looks_open(&format!("{QUESTION}\n────────────────────────────────────────────────\n")));
        // An idle screen with a status line of several rows under the input box.
        assert!(!looks_open("Esc to cancel was said\n──── name ─\n❯ \n────\n  ◆ Opus │ ctx 0%\n  7d ██ 63%\n  ⏵⏵ auto mode on"));
        // The marked choice of an open dialog starts with the same sign as the input box; it is above the last line.
        assert!(looks_open("Do you want to proceed?\n❯ 1. Yes\n  2. No\n\nEsc to cancel · Tab to amend\n"));
    }

    const TRUST: &str = "\
────────────────────────────────────────────────────────────────────────────────
 Accessing workspace:

 /private/tmp/work

 Quick safety check: Is this a project you created or one you trust? (Like your
 own code, a well-known open source project, or work from your team). If not,
 take a moment to review what's in this folder first.

 Claude Code'll be able to read, edit, and execute files here.

 Security guide

 ❯ No, exit
   Yes, I trust this folder

 Enter to confirm · Esc to cancel
";

    #[test]
    fn choices_without_numbers() {
        let dialog = read(TRUST);
        let rows: Vec<(u8, &str, bool)> = dialog.choices.iter().map(|c| (c.key, c.label.as_str(), c.selected)).collect();
        assert_eq!(rows, [(0, "No, exit", true), (0, "Yes, I trust this folder", false)]);
        assert_eq!(dialog.own_answer, None);
        // After ↓ the cursor is on the second one.
        let moved = TRUST.replace(" ❯ No, exit\n   Yes, I trust", "   No, exit\n ❯ Yes, I trust");
        let rows: Vec<bool> = read(&moved).choices.iter().map(|c| c.selected).collect();
        assert_eq!(rows, [false, true]);
        // A numbered list in an earlier answer, still on the screen, is not this dialog's.
        let with_old_list = format!("⏺ Steps:\n  1. one\n  2. two\n{TRUST}");
        assert_eq!(read(&with_old_list).choices.len(), 2);
        assert_eq!(read(&with_old_list).choices[1].label, "Yes, I trust this folder");
        // The cursor sign of an earlier prompt, further up, does not make a numbered dialog one without numbers.
        let numbered = "❯ pick a model\n\nSelect model\n  1. Default (recommended)\n  2. Sonnet\nEnter to confirm · Esc to exit\n";
        let labels: Vec<(u8, String)> = read(numbered).choices.into_iter().map(|c| (c.key, c.label)).collect();
        assert_eq!(labels, [(1, "Default (recommended)".to_string()), (2, "Sonnet".to_string())]);
        let clean = " Proceed?\n\n ❯ 1. Yes\n   2. No\n\n Esc to cancel";
        assert_eq!(read(clean).choices.iter().map(|c| c.key).collect::<Vec<_>>(), [1, 2]);
        // A second row of a choice (further right) belongs to it.
        let described = " Pick one\n\n ❯ First\n     what the first does\n   Second\n\n Esc to cancel";
        let labels: Vec<String> = read(described).choices.into_iter().map(|c| c.label).collect();
        assert_eq!(labels, ["First", "Second"]);
    }

    #[test]
    fn rows_that_are_not_a_clean_list_offer_nothing() {
        // No cursor, two cursors, one row only, or a row that starts further left.
        for screen in [
            " Title\n\n   One\n   Two\n\n Esc to cancel",
            " ❯ One\n ❯ Two\n\n Esc to cancel",
            " ❯ Only\n\n Esc to cancel",
            " ❯ One\n   Two\n note\n\n Esc to cancel",
        ] {
            assert!(read(screen).choices.is_empty(), "{screen}");
        }
        // Without the last line of a dialog, rows are never read as choices.
        assert!(read(" ❯ One\n   Two\n").choices.is_empty());
    }

    #[test]
    fn a_label_has_a_short_number() {
        assert_eq!(label_hash("Yes, I trust this folder"), label_hash("Yes, I trust this folder"));
        assert_ne!(label_hash("Yes, I trust this folder"), label_hash("No, exit"));
        assert_ne!(label_hash("بله"), label_hash("خیر"));
    }

    #[test]
    fn a_screen_without_a_dialog() {
        assert_eq!(read("❯ Do you trust this folder?\n  No, exit\n  Yes, I trust this folder"), Dialog::default());
        assert_eq!(read(""), Dialog::default());
        // Numbers that do not start at 1, or two digits, are not choices.
        assert!(read("  3. three\n  4. four").choices.is_empty());
        assert!(read("  12. twelve").choices.is_empty());
        assert!(read("1.5 is a number").choices.is_empty());
    }

    /// Claude's question when it opens a conversation that another account started (a session
    /// moved with `clb move`), as the CLI draws it (Claude Code 2.1.339).
    const OTHER_ACCOUNT: &str = "\
❯ Stop now. Write one note on the board, then stop.
  Ran 1 shell command
∷ Interrupted · What should Claude do instead?
▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔
  This session belongs to another account

  Started as    another account
  Logged in as  me@example.com

  ❯ Exit Claude Code
    Change login
    Copy to me@example.com and continue


  Enter to confirm · Esc to exit
";

    const COPY_IT: &str = "\
▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔▔
  Copy this session to me@example.com?

  Continuing this conversation in a new account shares its history, including the files that Claude read, with that account.

    Continue
  ❯ Go Back


  Enter to confirm · Esc to cancel
";

    #[test]
    fn the_question_about_a_conversation_from_another_account() {
        assert!(looks_open(OTHER_ACCOUNT) && looks_open(COPY_IT));
        let rows = |screen: &str| read(screen).choices.iter().map(|c| (c.key, c.label.clone(), c.selected)).collect::<Vec<_>>();
        assert_eq!(
            rows(OTHER_ACCOUNT),
            [(0, "Exit Claude Code".to_string(), true), (0, "Change login".to_string(), false), (0, "Copy to me@example.com and continue".to_string(), false)]
        );
        assert_eq!(rows(COPY_IT), [(0, "Continue".to_string(), false), (0, "Go Back".to_string(), true)]);
    }
}
