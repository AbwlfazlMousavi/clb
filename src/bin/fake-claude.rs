//! A stand-in for the real `claude` binary, for tests only. It behaves like the parts of the CLI
//! that clb depends on, so the tests never start a real session or use any plan usage:
//!
//! - it draws an input box, reads keys in raw mode and asks the terminal for bracketed paste;
//! - it writes every byte it receives to `.fake-claude.log` in its working folder;
//! - it reads `--settings` and really runs the hook commands in it, with payloads shaped like the
//!   CLI's;
//! - a submitted line is answered with `echo: <line>`; these lines do something special:
//!   `perm` (a permission dialog: 1 allows, 2 or Esc refuses), `ask` (a question dialog),
//!   `slow` (a turn that runs until Esc), `fail` (a failed turn), `/clear`, `/exit`;
//! - it sets the terminal title the way the CLI does: `✳ Claude Code` at first, then a name after
//!   the first prompt (as if Claude had picked one), or the name from `--name` or `/rename <name>`;
//! - while a `/command` or an `@file` is being typed it draws the CLI's suggestion list above its
//!   input box (commands from a small list, files from its working folder), Backspace takes a
//!   character out and Ctrl+U clears the box;
//! - `ask` asks a question the way the CLI does: the choices, then "Type something." and "Chat
//!   about this". A digit picks a choice; the digit of "Type something." moves the cursor there,
//!   and what is typed next, then Enter, is the answer;
//! - Shift+Tab goes round the permission modes and prints the line the CLI shows for each;
//!   `/model <name>` changes the model (and runs the PostModelSwitch hook), `/model` alone shows a
//!   list to pick from (1, 2 or Esc);
//! - `--resume <id>` and `--continue` report the conversation as resumed; `--resume` alone first
//!   shows a list to pick from (Enter);
//! - `auth status`, `agents --json` and `--version` answer like the CLI. `auth status` says the
//!   account is logged in as `FAKE_CLAUDE_EMAIL` (Max 20x) when that is set, and logged out when
//!   `FAKE_CLAUDE_LOGGED_OUT` is set or the config folder has a file `logged-out` in it;
//! - `auth login` writes the config folder it was given into `FAKE_CLAUDE_LOGINS` (when set) and
//!   takes the `logged-out` file away;
//! - a paste that is only the path of a picture becomes `[Image #N]` in its input box, as in the
//!   CLI (a picture dropped into its terminal arrives that way).
//!
//! - with `CLAUDE_CONFIG_DIR` set to a folder that exists, it keeps each conversation where the
//!   CLI does (`projects/<working folder>/<id>.jsonl`, first line: the account that started it)
//!   and says so in its hooks (`transcript_path`). A conversation that another account started
//!   (another config folder) is not simply opened: after `SessionStart` it asks as the CLI does,
//!   "This session belongs to another account" (Exit Claude Code / Change login / Copy to … and
//!   continue), then "Copy this session to …?" (Continue / Go Back, the cursor on Go Back).
//!   Continue goes on in a copy of its own under a new id (`SessionEnd` with reason `resume`,
//!   then `SessionStart` with source `fork`); Exit ends it.
//!
//! `FAKE_CLAUDE_TRUST=1` shows a trust question first; no hook runs until it is answered.
//!
//! With `-p` it is headless Claude instead, in its streaming mode: see `print`.

use serde_json::{json, Value};
use std::io::Write;
use std::process::{Command, Stdio};

/// The permission modes in the order Shift+Tab goes through them, with the line the CLI shows.
const MODES: &[(&str, &str)] = &[
    ("auto", "  ⏵⏵ auto mode on (shift+tab to cycle)"),
    ("default", "  ⏸ manual mode on"),
    ("acceptEdits", "  ⏵⏵ accept edits on (shift+tab to cycle)"),
    ("plan", "  ⏸ plan mode on (shift+tab to cycle)"),
];

/// The commands the suggestion list knows, with their descriptions.
const COMMANDS: &[(&str, &str)] = &[
    ("/clear", "Clear conversation history and free up context"),
    ("/compact", "Clear conversation history but keep a summary in context"),
    ("/mobile", "Show QR code to download the Claude mobile app"),
    ("/model", "Switch model (currently Opus 5.5)"),
    ("/morning", "Render the user's morning brief as a styled HTML artifact, or set it up as a routine"),
    ("/rename", "Rename the current conversation"),
    ("/usage", "Show session cost, plan usage limits, and activity stats"),
];

/// Set the terminal title, as the real CLI does for its session name.
fn title(name: &str) {
    let mut stdout = std::io::stdout();
    let _ = stdout.write_all(format!("\x1b]0;✳ {name}\x07").as_bytes());
    let _ = stdout.flush();
}

struct Fake {
    settings: Value,
    /// The session already has a name (given, or picked after the first prompt).
    named: bool,
    /// The permission mode (a position in MODES) and the model.
    mode: usize,
    model: String,
    session: String,
    log: std::fs::File,
    line: Vec<u8>,
    pasting: bool,
    /// Where the paste that is coming in started in `line`.
    paste_start: usize,
    /// How many pictures were attached (`[Image #N]`).
    images: usize,
    /// The row of the suggestion list the cursor is on. A list of commands starts with its first
    /// row marked; a list of files starts with none (the first ↓ marks the first).
    marked: Option<usize>,
    /// The next prompt that is suggested, dimmed, in the empty input box after a turn.
    suggestion: Option<String>,
    /// A byte that was read but belongs to whatever comes next.
    unread: Option<u8>,
    /// Draw the input box with its status line under it, as the real CLI does, and say there how
    /// many shells run in the background.
    boxed: bool,
    shells: u32,
    /// Where this conversation is kept (see `transcript_of`).
    transcript: Option<std::path::PathBuf>,
}

/// Where the CLI keeps a conversation: `<config folder>/projects/<the working folder, with every
/// character that is not a letter or a digit as ->/<id>.jsonl`. Only with `CLAUDE_CONFIG_DIR` set
/// to a folder that exists, so the fake never writes into a real `~/.claude`.
fn transcript_of(session: &str) -> Option<std::path::PathBuf> {
    let config = std::env::var("CLAUDE_CONFIG_DIR").ok().filter(|d| std::path::Path::new(d).is_dir())?;
    let cwd = std::env::current_dir().ok()?.display().to_string();
    let project: String = cwd.chars().map(|c| if c.is_ascii_alphanumeric() { c } else { '-' }).collect();
    Some(std::path::Path::new(&config).join("projects").join(project).join(format!("{session}.jsonl")))
}

/// The account this CLI runs under: its config folder stands for it.
fn own_account() -> String {
    std::env::var("CLAUDE_CONFIG_DIR").unwrap_or_default()
}

/// The account that started a conversation: the first line of its file says.
fn owner_of(path: &std::path::Path) -> Option<String> {
    let text = std::fs::read_to_string(path).ok()?;
    let first: Value = serde_json::from_str(text.lines().next()?).ok()?;
    first.get("accountUuid").and_then(Value::as_str).map(str::to_string)
}

/// A new conversation's file, started by this account.
fn start_transcript(path: &std::path::Path, session: &str, rest: &str) {
    if let Some(dir) = path.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    let first = json!({"type": "start", "sessionId": session, "accountUuid": own_account()});
    let _ = std::fs::write(path, format!("{first}\n{rest}"));
}

fn raw_mode(on: bool, saved: &mut libc::termios) {
    unsafe {
        if on {
            libc::tcgetattr(0, saved);
            let mut raw = *saved;
            libc::cfmakeraw(&mut raw);
            libc::tcsetattr(0, libc::TCSANOW, &raw);
        } else {
            libc::tcsetattr(0, libc::TCSANOW, saved);
        }
    }
}

fn out(text: &str) {
    let mut stdout = std::io::stdout();
    let _ = stdout.write_all(text.replace('\n', "\r\n").as_bytes());
    let _ = stdout.flush();
}

/// One byte from the keyboard, or None after `wait_ms` with nothing typed.
fn read_byte(wait_ms: i32) -> Option<u8> {
    let mut fds = libc::pollfd { fd: 0, events: libc::POLLIN, revents: 0 };
    if unsafe { libc::poll(&mut fds, 1, wait_ms) } <= 0 {
        return None;
    }
    // Straight from the terminal, one byte at a time. (Rust's own stdin keeps a buffer, and bytes
    // waiting in that buffer would be invisible to `poll`.)
    let mut byte = [0u8; 1];
    match unsafe { libc::read(0, byte.as_mut_ptr().cast(), 1) } {
        1 => Some(byte[0]),
        _ => std::process::exit(0),
    }
}

impl Fake {
    fn note(&mut self, bytes: &[u8]) {
        let _ = self.log.write_all(bytes);
        let _ = self.log.flush();
    }

    fn hook(&self, event: &str, tool: Option<&str>, mut payload: Value) {
        if let Some(path) = &self.transcript {
            payload["transcript_path"] = json!(path.display().to_string());
        }
        run_hook(&self.settings, &self.session, event, tool, payload);
    }

    /// A prompt, written into the conversation's file.
    fn record(&self, text: &str) {
        if let Some(path) = &self.transcript {
            let line = json!({"type": "user", "sessionId": self.session, "accountUuid": own_account(), "message": text});
            if let Ok(mut file) = std::fs::OpenOptions::new().append(true).open(path) {
                let _ = writeln!(file, "{line}");
            }
        }
    }

    /// The conversation was started by another account: the CLI asks before it goes on with it.
    fn account_question(&mut self) {
        let email = std::env::var("FAKE_CLAUDE_EMAIL").unwrap_or_else(|_| "you@example.com".to_string());
        loop {
            let first = self.plain_dialog(
                &format!(" This session belongs to another account\n\n Started as    another account\n Logged in as  {email}"),
                &["Exit Claude Code", "Change login", &format!("Copy to {email} and continue")],
                "Enter to confirm · Esc to exit",
            );
            match first {
                Some(2) => {
                    let sure = self.plain_dialog_from(
                        1,
                        &format!(" Copy this session to {email}?\n\n Continuing this conversation in a new account shares its history, including the files that Claude read, with that account."),
                        &["Continue", "Go Back"],
                        "Enter to confirm · Esc to cancel",
                    );
                    if sure == Some(0) {
                        self.fork(&email);
                        return;
                    }
                }
                // Another login is not part of the fake: it asks again.
                Some(1) => {}
                _ => {
                    self.hook("SessionEnd", None, json!({"reason": "prompt_input_exit"}));
                    out("\nbye\n");
                    std::process::exit(0);
                }
            }
        }
    }

    /// Go on in a copy of the conversation that belongs to this account, under a new id. The
    /// account that started it keeps the original.
    fn fork(&mut self, email: &str) {
        self.hook("SessionEnd", None, json!({"reason": "resume"}));
        let before = self.transcript.as_ref().and_then(|p| std::fs::read_to_string(p).ok()).unwrap_or_default();
        self.session = uuid::Uuid::new_v4().to_string();
        self.transcript = transcript_of(&self.session);
        if let Some(path) = &self.transcript {
            let rest: String = before.lines().skip(1).map(|l| format!("{l}\n")).collect();
            start_transcript(path, &self.session, &rest);
        }
        self.hook("SessionStart", None, json!({"source": "fork"}));
        out(&format!("\nCopied to {email}. The original stays with the account that started it."));
    }

    /// A paste that is only the path of a picture (spaces escaped, as a terminal pastes a dropped
    /// file) is attached, as the CLI does: `[Image #N]` takes its place in the input box.
    fn attach_pasted_image(&mut self) {
        let start = self.paste_start.min(self.line.len());
        let pasted = String::from_utf8_lossy(&self.line[start..]).replace("\\ ", " ");
        let path = std::path::Path::new(pasted.trim());
        let picture = matches!(path.extension().and_then(|e| e.to_str()).map(str::to_ascii_lowercase).as_deref(), Some("png" | "jpg" | "jpeg" | "gif" | "webp"));
        if path.is_absolute() && picture && path.is_file() {
            self.images += 1;
            self.line.truncate(start);
            self.line.extend_from_slice(format!("[Image #{}]", self.images).as_bytes());
        }
    }

    fn prompt(&self) {
        if let Some(suggestion) = &self.suggestion {
            // As the CLI draws it some seconds after a turn: dimmed, in its empty input box.
            let border = "─".repeat(60);
            out(&format!("\n{border}\n\u{1b}[39m❯\u{a0}\u{1b}[2m{suggestion}\u{1b}[0m\n{border}\n{}", MODES[self.mode].1));
            return;
        }
        if self.boxed {
            out(&format!("\n{}", self.input_box(false)));
            return;
        }
        out(&format!("\n> {}", String::from_utf8_lossy(&self.line)));
    }

    /// The input box and the status line under it, as the real CLI draws them: the mode, how many
    /// shells run in the background, and `esc to interrupt` while it works.
    fn input_box(&self, working: bool) -> String {
        let border = "─".repeat(60);
        let mode = MODES[self.mode].1.split(" (").next().unwrap_or("");
        let mut line = match self.shells {
            0 => MODES[self.mode].1.to_string(),
            1 => format!("{mode} · 1 shell"),
            n => format!("{mode} · {n} shells"),
        };
        if working {
            line.push_str(" · esc to interrupt");
        }
        if self.shells > 0 {
            line.push_str(" · ↓ to manage");
        }
        format!("{border}\n❯ {}\n{border}\n  ◆ Opus │ ctx 6%\n{line}", String::from_utf8_lossy(&self.line))
    }

    /// A turn that keeps working. Meanwhile text can be typed: Enter queues it, Ctrl+X Ctrl+S
    /// sends what is queued and what is typed right away, a lone Esc interrupts the turn.
    /// Returns the messages to take now.
    fn work(&mut self) -> Vec<String> {
        let mut queued: Vec<String> = Vec::new();
        let mut draft: Vec<u8> = Vec::new();
        let mut escape: Vec<u8> = Vec::new();
        let mut pasting = false;
        let mut ctrl_x = false;
        loop {
            let Some(b) = read_byte(200) else {
                if escape == [0x1b] {
                    // Like the real CLI: an interrupted turn fires no Stop hook.
                    out("\nInterrupted");
                    return Vec::new();
                }
                continue;
            };
            self.note(&[b]);
            if escape == [0x1b] && b == 0x1b {
                // Esc, and right behind it the start of the next key's code (a paste, say): the
                // turn is interrupted, and that next key is for the input box.
                out("\nInterrupted");
                self.unread = Some(b);
                return Vec::new();
            }
            if !escape.is_empty() || b == 0x1b {
                escape.push(b);
                if escape.as_slice() == b"\x1b[200~" {
                    pasting = true;
                    escape.clear();
                } else if escape.as_slice() == b"\x1b[201~" {
                    pasting = false;
                    escape.clear();
                } else if escape.len() >= 2 && (escape[1] != b'[' || (escape.len() > 2 && (0x40..=0x7e).contains(&b))) {
                    escape.clear();
                }
                continue;
            }
            match b {
                0x18 => ctrl_x = true,
                0x13 if ctrl_x => {
                    if !draft.is_empty() {
                        queued.push(String::from_utf8_lossy(&draft).to_string());
                    }
                    out("\n(sent now)");
                    return queued;
                }
                b'\r' | b'\n' if pasting => draft.push(b'\n'),
                b'\r' | b'\n' => {
                    if !draft.is_empty() {
                        let text = String::from_utf8_lossy(&draft).to_string();
                        out(&format!("\n❯ {text}\n  ⎿  Queued · ctrl+x ctrl+s to send now"));
                        queued.push(text);
                        draft.clear();
                    }
                }
                _ => {
                    ctrl_x = false;
                    draft.push(b);
                }
            }
        }
    }

    /// Draw the input box again, with the suggestion list above it when a `/command` (the whole
    /// input, no space yet) or an `@file` (the last word) is being typed. At most five rows, the
    /// first one marked, a long description continued on a second row: as the CLI does.
    /// Every row the suggestion list has for what is typed: (the row's text, a second row for a long
    /// description). Commands for a `/word` that is the whole input, files for a last word `@…`.
    fn suggestions(&self) -> Vec<(String, String)> {
        let line = String::from_utf8_lossy(&self.line).to_string();
        if line.starts_with('/') && !line.contains(' ') {
            return COMMANDS
                .iter()
                .filter(|(name, _)| name.starts_with(&line))
                .map(|(name, description)| {
                    // A long description goes on to a second row, broken between words.
                    let cut = if description.chars().count() > 44 { description[..44].rfind(' ').unwrap_or(44) } else { description.len() };
                    let (first, rest) = description.split_at(cut);
                    (format!("{name:<31} {first}"), rest.trim().to_string())
                })
                .collect();
        }
        let Some(word) = line.rsplit(' ').next().and_then(|w| w.strip_prefix('@')) else { return Vec::new() };
        // The folder part that is typed already, and the start of the next name.
        let (folder, start) = match word.rfind('/') {
            Some(at) => (&word[..=at], &word[at + 1..]),
            None => ("", word),
        };
        let mut names: Vec<String> = std::fs::read_dir(if folder.is_empty() { "." } else { folder })
            .map(|entries| {
                entries
                    .flatten()
                    .map(|e| (e.file_name().to_string_lossy().to_string(), e.path().is_dir()))
                    .filter(|(name, _)| name.starts_with(start) && !name.starts_with('.'))
                    .map(|(name, is_dir)| format!("{folder}{name}{}", if is_dir { "/" } else { "" }))
                    .collect()
            })
            .unwrap_or_default();
        names.sort();
        names.into_iter().map(|name| (format!("+ {name}"), String::new())).collect()
    }

    /// Draw the input box again, with the suggestion list above it. As the CLI does: at most five
    /// rows at a time, the marked one kept in view (↓ scrolls), a long description continued on a
    /// second row, and the session's name in the top border of the box.
    fn suggest(&self) {
        let line = String::from_utf8_lossy(&self.line).to_string();
        let all = self.suggestions();
        let first = self.marked.map_or(0, |m| m.saturating_sub(4)).min(all.len().saturating_sub(5));
        let mut rows: Vec<String> = Vec::new();
        for (i, (text, more)) in all.iter().enumerate().skip(first).take(5) {
            let mark = if self.marked == Some(i) { "❯" } else { " " };
            rows.push(format!("  {mark} {text}"));
            if !more.is_empty() {
                rows.push(format!("{:36}{more}", ""));
            }
        }
        let border = "─".repeat(60);
        let top = if self.named { format!("{} a name ─", "─".repeat(51)) } else { border.clone() };
        out(&format!("\n{}{top}\n❯ {line}\n{border}\n{}", rows.iter().map(|r| format!("{r}\n")).collect::<String>(), MODES[self.mode].1));
    }

    /// What was typed changed: the cursor of the list goes back to where a new list starts.
    fn reset_mark(&mut self) {
        self.marked = self.line.starts_with(b"/").then_some(0);
    }

    /// ↓ or ↑ while the list is shown.
    fn move_mark(&mut self, down: bool) {
        let count = self.suggestions().len();
        if count == 0 {
            return;
        }
        self.marked = Some(match (self.marked, down) {
            (None, true) => 0,
            (None, false) => count - 1,
            (Some(at), true) => (at + 1) % count,
            (Some(at), false) => (at + count - 1) % count,
        });
        self.suggest();
    }

    /// Whether what is in the input box now makes the CLI show its suggestion list.
    fn wants_suggestions(&self) -> bool {
        let line = String::from_utf8_lossy(&self.line);
        (line.starts_with('/') && !line.contains(' ')) || line.rsplit(' ').next().map_or(false, |w| w.starts_with('@'))
    }

    /// What is typed into the "Type something." row of a question, up to Enter.
    /// `None` when Esc was pressed instead.
    fn typed_answer(&mut self) -> Option<String> {
        let mut text: Vec<u8> = Vec::new();
        let mut escape: Vec<u8> = Vec::new();
        let mut pasting = false;
        loop {
            let Some(b) = read_byte(200) else {
                if escape == [0x1b] {
                    return None;
                }
                continue;
            };
            self.note(&[b]);
            if !escape.is_empty() || b == 0x1b {
                escape.push(b);
                if escape.as_slice() == b"\x1b[200~" {
                    pasting = true;
                    escape.clear();
                } else if escape.as_slice() == b"\x1b[201~" {
                    pasting = false;
                    escape.clear();
                } else if escape.len() >= 2 && (escape[1] != b'[' || (escape.len() > 2 && (0x40..=0x7e).contains(&b))) {
                    escape.clear();
                }
                continue;
            }
            match b {
                b'\r' | b'\n' if pasting => text.push(b'\n'),
                b'\r' | b'\n' => return Some(String::from_utf8_lossy(&text).to_string()),
                0x7f => {
                    text.pop();
                }
                _ => text.push(b),
            }
        }
    }

    /// A dialog whose choices have no numbers: ↑ and ↓ move the cursor, Enter takes the marked
    /// choice (its position is returned), Esc leaves (`None`).
    fn plain_dialog(&mut self, above: &str, choices: &[&str], below: &str) -> Option<usize> {
        self.plain_dialog_from(0, above, choices, below)
    }

    /// The same, with the cursor on another choice first.
    fn plain_dialog_from(&mut self, start: usize, above: &str, choices: &[&str], below: &str) -> Option<usize> {
        let mut at = start;
        let mut escape: Vec<u8> = Vec::new();
        loop {
            if escape.is_empty() {
                let rows: String = choices.iter().enumerate().map(|(i, c)| format!(" {} {c}\n", if i == at { "❯" } else { " " })).collect();
                out(&format!("\n{above}\n\n{rows}\n {below}\n"));
            }
            let b = loop {
                match read_byte(200) {
                    Some(b) => break b,
                    // A lone Esc: nothing followed it.
                    None if escape == [0x1b] => return None,
                    None => {}
                }
            };
            self.note(&[b]);
            if !escape.is_empty() || b == 0x1b {
                escape.push(b);
                if escape.as_slice() == b"\x1b[B" {
                    at = (at + 1).min(choices.len() - 1);
                    escape.clear();
                } else if escape.as_slice() == b"\x1b[A" {
                    at = at.saturating_sub(1);
                    escape.clear();
                } else if escape.len() >= 3 {
                    escape.clear();
                }
                continue;
            }
            if b == b'\r' || b == b'\n' {
                return Some(at);
            }
        }
    }

    /// Wait for one of `keys`; everything typed is logged.
    fn wait_key(&mut self, keys: &[u8]) -> u8 {
        loop {
            if let Some(b) = read_byte(200) {
                self.note(&[b]);
                if keys.contains(&b) {
                    return b;
                }
            }
        }
    }

    fn submit(&mut self, text: String) {
        // Claude's own rename: no hook runs for it; the title changes.
        if text == "/model" || text.starts_with("/model ") {
            let wanted = text.strip_prefix("/model").unwrap_or("").trim().to_string();
            let to = if wanted.is_empty() {
                out("\nSelect model\n  1. Default (recommended)\n  2. Sonnet\nEnter to confirm · Esc to exit\n");
                match self.wait_key(b"12\x1b") {
                    b'1' => "claude-opus-5-5".to_string(),
                    b'2' => "claude-sonnet-5-5".to_string(),
                    _ => {
                        out("\n(model unchanged)");
                        return;
                    }
                }
            } else {
                wanted
            };
            let from = std::mem::replace(&mut self.model, to.clone());
            self.hook("PostModelSwitch", None, json!({"from_model": from, "to_model": to, "source": "command"}));
            out(&format!("\nSet model to {to}"));
            return;
        }
        if let Some(name) = text.strip_prefix("/rename ") {
            self.named = true;
            title(name.trim());
            out(&format!("\nSession renamed to: {}", name.trim()));
            return;
        }
        match text.as_str() {
            "/exit" => {
                self.hook("SessionEnd", None, json!({"reason": "prompt_input_exit"}));
                out("\nbye\n");
                std::process::exit(0);
            }
            "/clear" => {
                self.session = format!("{}-cleared", self.session);
                self.hook("SessionStart", None, json!({"source": "clear"}));
                out("\n(cleared)");
            }
            "perm" => {
                self.hook("UserPromptSubmit", None, json!({"prompt": text, "permission_mode": MODES[self.mode].0}));
                self.hook("PermissionRequest", None, json!({"tool_name": "Bash", "tool_input": {"command": "echo hi"}}));
                out("\nBash command: echo hi\nDo you want to proceed?\n  1. Yes\n  2. No\n");
                let key = self.wait_key(b"12\x1b");
                if key == b'1' {
                    self.hook("PostToolUse", None, json!({"tool_name": "Bash"}));
                    out("\nran: hi");
                    self.hook("Stop", None, json!({"last_assistant_message": "permission allowed"}));
                } else if key == b'2' {
                    self.hook("PermissionDenied", None, json!({"tool_name": "Bash"}));
                    self.hook("Stop", None, json!({"last_assistant_message": "permission refused"}));
                } else {
                    out("\nInterrupted");
                }
            }
            "ask" => {
                self.hook("UserPromptSubmit", None, json!({"prompt": text, "permission_mode": MODES[self.mode].0}));
                let input = json!({"questions": [{"question": "Which colour?", "header": "Colour", "options": [{"label": "Red"}, {"label": "Blue"}]}]});
                // The real CLI reports a question twice: as a tool about to run, and as a permission request.
                self.hook("PreToolUse", Some("AskUserQuestion"), json!({"tool_name": "AskUserQuestion", "tool_input": input.clone()}));
                self.hook("PermissionRequest", None, json!({"tool_name": "AskUserQuestion", "tool_input": input}));
                let border = "─".repeat(60);
                // The real CLI closes the question with one more line of its frame, which carries
                // the session's name when it has one.
                let last = if self.named { format!("{} a name ─", "─".repeat(51)) } else { border.clone() };
                let draw = |own: bool| {
                    let (first, third) = if own { (" ", "❯") } else { ("❯", " ") };
                    out(&format!(
                        "\n{border}\n ☐ Colour\n\nWhich colour?\n\n{first} 1. Red\n     Make it red.\n  2. Blue\n     Make it blue.\n{third} 3. Type something.\n{border}\n  4. Chat about this\n\nEnter to select · ↑/↓ to navigate · Esc to cancel\n{last}\n"
                    ));
                };
                draw(false);
                let answer = match self.wait_key(b"1234\x1b") {
                    b'1' => Some("you picked Red".to_string()),
                    b'2' => Some("you picked Blue".to_string()),
                    b'3' => {
                        // The cursor moves to the text row; what is typed there is the answer.
                        draw(true);
                        self.typed_answer().map(|typed| format!("you answered: {typed}"))
                    }
                    b'4' => Some("let us chat about it".to_string()),
                    _ => None,
                };
                match answer {
                    Some(message) => {
                        self.hook("PostToolUse", None, json!({"tool_name": "AskUserQuestion"}));
                        self.hook("Stop", None, json!({"last_assistant_message": message}));
                    }
                    None => out("\nInterrupted"),
                }
            }
            "pick" => {
                // Like one of the CLI's own lists: choices without numbers, and no hook reports it.
                match self.plain_dialog(" Keep the old name or change it?", &["Keep it", "Change it"], "Enter to confirm · Esc to cancel") {
                    Some(at) => out(&format!("\nyou chose: {}", ["Keep it", "Change it"][at])),
                    None => out("\n(nothing chosen)"),
                }
            }
            "slow" => {
                self.hook("UserPromptSubmit", None, json!({"prompt": text, "permission_mode": MODES[self.mode].0}));
                out("\n⏺ Bash(sleep 600)\n  ⎿  Running…\n✢ working… (esc to interrupt)");
                // What was sent with "send now" is taken at once, one message after the other.
                for message in self.work() {
                    self.submit(message);
                }
            }
            "bg" => {
                // A shell command that keeps running after the turn. No hook says so; the status
                // line under the input box does (from here on the box is drawn as the CLI draws it).
                self.hook("UserPromptSubmit", None, json!({"prompt": text, "permission_mode": MODES[self.mode].0}));
                out("\n⏺ Bash(npm run dev)\n  ⎿  Running in the background");
                self.hook("Stop", None, json!({"last_assistant_message": "started it in the background"}));
                self.boxed = true;
                self.shells += 1;
            }
            "wake" => {
                // The shell came back and Claude goes on by itself: no hook reports this turn's start.
                self.boxed = true;
                out(&format!("\n⏺ Waited for background work\n{}", self.input_box(true)));
                self.wait_key(b"\x1b");
                self.shells = 0;
                out("\nInterrupted");
            }
            "boxed" => {
                self.boxed = true;
                out("\n(the input box is drawn from now on)");
            }
            "/usage" => {
                // Claude's own usage screen. No hook reports it; Esc closes it.
                out("\n  Current session\n  ██▌                          12% used\n  Resets 3pm (UTC)\n  Current week (all models)\n  ██████████████▌              77% used\n  Resets Dec 5 at 1pm (Europe/London)\n  Current week (Fable)\n  ███████████████████▌         97% used\n  Resets Dec 5 at 1pm (Europe/London)\n  d to show day · w to show week · Esc to close\n");
                self.wait_key(b"\x1b");
                out("\n(usage closed)");
            }
            "lines" => {
                // More than a screen of output: the top of it scrolls into the terminal's earlier lines.
                self.hook("UserPromptSubmit", None, json!({"prompt": text, "permission_mode": MODES[self.mode].0}));
                out(&(1..=120).map(|n| format!("\nline {n}")).collect::<String>());
                self.hook("Stop", None, json!({"last_assistant_message": "printed 120 lines"}));
            }
            "table" => {
                self.hook("UserPromptSubmit", None, json!({"prompt": text, "permission_mode": MODES[self.mode].0}));
                let answer = "Two fruits:\n\n| Fruit | Colour |\n|-------|:------:|\n| Apple | **Red** |\n| Plum | `Purple` |\n\nThat is all.";
                out("\n(a table)");
                self.hook("Stop", None, json!({"last_assistant_message": answer}));
            }
            "suggest" => {
                self.hook("UserPromptSubmit", None, json!({"prompt": text, "permission_mode": MODES[self.mode].0}));
                out("\nI made the change.");
                self.hook("Stop", None, json!({"last_assistant_message": "I made the change."}));
                self.suggestion = Some("run the tests".to_string());
            }
            "fail" => {
                self.hook("UserPromptSubmit", None, json!({"prompt": text, "permission_mode": MODES[self.mode].0}));
                self.hook("StopFailure", None, json!({"error": "rate_limit"}));
                out("\nAPI error");
            }
            _ => {
                self.hook("UserPromptSubmit", None, json!({"prompt": text, "permission_mode": MODES[self.mode].0}));
                self.record(&text);
                // As if Claude named the conversation after its first prompt.
                if !self.named {
                    self.named = true;
                    title(&text.chars().take(40).collect::<String>());
                }
                out(&format!("\necho: {text}"));
                self.hook("Stop", None, json!({"last_assistant_message": format!("echo: {text}")}));
            }
        }
    }

    fn run(&mut self) -> ! {
        match std::env::var("FAKE_CLAUDE_TRUST").as_deref() {
            // As the CLI draws it: choices without numbers, the cursor on "No" first.
            Ok("plain") => {
                if !self.plain_dialog(
                    " Accessing workspace:\n\n /work/folder\n\n Quick safety check: Is this a project you created or one you trust?\n\n Security guide",
                    &["No, exit", "Yes, I trust this folder"],
                    "Enter to confirm · Esc to cancel",
                )
                .map_or(false, |picked| picked == 1)
                {
                    std::process::exit(1);
                }
            }
            Ok(_) => {
                out("Do you trust the files in this folder?\n  1. Yes, proceed\n  2. No, exit\n");
                if self.wait_key(b"12\x1b") != b'1' {
                    std::process::exit(1);
                }
            }
            Err(_) => {}
        }
        let resumed = std::env::args().any(|a| a == "--resume" || a == "--continue");
        self.hook("SessionStart", None, json!({"source": if resumed { "resume" } else { "startup" }, "model": self.model}));
        // Another account's conversation: asked about after SessionStart, as the CLI does.
        if self.transcript.as_deref().and_then(owner_of).map_or(false, |owner| owner != own_account()) {
            self.account_question();
        }
        out(if resumed { "fake claude ready (resumed)" } else { "fake claude ready" });
        out(&format!("\n{}", MODES[self.mode].1));
        self.prompt();
        let mut escape: Vec<u8> = Vec::new();
        loop {
            let unread = self.unread.take();
            let noted = unread.is_some();
            let Some(b) = unread.or_else(|| read_byte(200)) else {
                // A lone Esc (no sequence followed) clears the input.
                if escape == [0x1b] {
                    escape.clear();
                    self.line.clear();
                    self.prompt();
                }
                continue;
            };
            // (A byte that was put back is in the log already.)
            if !noted {
                self.note(&[b]);
            }
            if !escape.is_empty() || b == 0x1b {
                escape.push(b);
                if escape.as_slice() == b"\x1b[Z" {
                    // Shift+Tab: the next permission mode.
                    self.mode = (self.mode + 1) % MODES.len();
                    out(&format!("\n{}", MODES[self.mode].1));
                    escape.clear();
                } else if escape.as_slice() == b"\x1b[B" || escape.as_slice() == b"\x1b[A" {
                    // ↓ / ↑: through the suggestion list, when one is shown.
                    if self.wants_suggestions() {
                        self.move_mark(b == b'B');
                    }
                    escape.clear();
                } else if let Some(mark) = [(&b"\x1b[5~"[..], "[page up]"), (b"\x1b[6~", "[page down]"), (b"\x1b[1;5H", "[start]"), (b"\x1b[1;5F", "[latest]")]
                    .iter()
                    .find(|(keys, _)| escape.as_slice() == *keys)
                    .map(|(_, mark)| *mark)
                {
                    // PgUp, PgDn, Ctrl+Home, Ctrl+End: in its full-screen mode the CLI scrolls itself.
                    out(&format!("\n{mark}"));
                    escape.clear();
                } else if escape.as_slice() == b"\x1b[200~" {
                    self.pasting = true;
                    self.paste_start = self.line.len();
                    escape.clear();
                } else if escape.as_slice() == b"\x1b[201~" {
                    self.pasting = false;
                    escape.clear();
                    self.attach_pasted_image();
                    self.prompt();
                } else if escape.len() >= 2 && (escape[1] != b'[' || (escape.len() > 2 && (0x40..=0x7e).contains(&b))) {
                    escape.clear();
                }
                continue;
            }
            match b {
                b'\r' | b'\n' if self.pasting => self.line.push(b'\n'),
                b'\r' | b'\n' => {
                    let text = String::from_utf8_lossy(&self.line).to_string();
                    self.line.clear();
                    if !text.is_empty() {
                        self.submit(text);
                    }
                    self.prompt();
                }
                0x03 => {
                    // Ctrl+C: the first press clears the input, the second exits.
                    if self.line.is_empty() {
                        self.hook("SessionEnd", None, json!({"reason": "prompt_input_exit"}));
                        std::process::exit(0);
                    }
                    self.line.clear();
                    self.prompt();
                }
                0x7f => {
                    // Backspace. While a suggestion list is (or was) shown, the box is drawn again.
                    let had_list = self.wants_suggestions();
                    self.line.pop();
                    self.reset_mark();
                    if had_list {
                        self.suggest();
                    }
                }
                0x15 => {
                    // Ctrl+U: the whole input goes.
                    self.line.clear();
                    self.reset_mark();
                    self.suggest();
                }
                _ => {
                    self.suggestion = None;
                    self.line.push(b);
                    if self.pasting {
                        continue;
                    }
                    self.reset_mark();
                    if self.wants_suggestions() {
                        self.suggest();
                    } else {
                        let _ = std::io::stdout().write_all(&[b]);
                        let _ = std::io::stdout().flush();
                    }
                }
            }
        }
    }
}

/// Run the hook commands of `--settings` for an event, with a payload shaped like the CLI's.
fn run_hook(settings: &Value, session: &str, event: &str, tool: Option<&str>, mut payload: Value) {
    payload["session_id"] = json!(session);
    payload["hook_event_name"] = json!(event);
    payload["cwd"] = json!(std::env::current_dir().unwrap_or_default().display().to_string());
    let Some(groups) = settings.pointer(&format!("/hooks/{event}")).and_then(Value::as_array) else { return };
    for group in groups {
        if let Some(matcher) = group.get("matcher").and_then(Value::as_str) {
            if tool != Some(matcher) {
                continue;
            }
        }
        for h in group.get("hooks").and_then(Value::as_array).into_iter().flatten() {
            let Some(command) = h.get("command").and_then(Value::as_str) else { continue };
            let child = Command::new("/bin/sh").args(["-c", command]).stdin(Stdio::piped()).stdout(Stdio::null()).stderr(Stdio::null()).spawn();
            if let Ok(mut child) = child {
                if let Some(mut stdin) = child.stdin.take() {
                    let _ = stdin.write_all(payload.to_string().as_bytes());
                }
                let _ = child.wait();
            }
        }
    }
}

/// `-p` with `--input-format stream-json`: Claude without its window, as the Agent SDK runs it.
/// It reads one JSON message a line and writes one a line, shaped like the CLI's:
/// - each turn starts with `system/init`, then the prompt comes back (`isReplay`), then the turn;
/// - `perm` asks permission for `Bash: rm -rf build` (`can_use_tool`, with a rule to keep);
///   allowed it answers `permission allowed`, refused `permission refused` (or the turn stops,
///   when the answer says `interrupt`);
/// - `ask` asks a question (`AskUserQuestion`), and answers `decided myself` when refused;
/// - `slow` runs until it is interrupted; `fail` fails (`is_error`, "Credit balance is too low");
/// - anything else is answered with `echo: <text>`; a picture in it is counted (`[1 image]`);
/// - `set_model`, `set_permission_mode` and `interrupt` are answered; the model `bad` is refused;
/// - every line it reads is written to `.fake-claude.log`; it ends when its input ends.
mod print {
    use super::run_hook;
    use serde_json::{json, Value};
    use std::collections::VecDeque;
    use std::io::{BufRead, Write};
    use std::sync::mpsc;

    struct P {
        settings: Value,
        session: String,
        model: String,
        mode: String,
        rx: mpsc::Receiver<Value>,
        queued: VecDeque<Value>,
        log: std::fs::File,
        cost: f64,
        next: u64,
    }

    fn emit(m: Value) {
        let mut out = std::io::stdout().lock();
        let _ = writeln!(out, "{m}");
        let _ = out.flush();
    }

    impl P {
        fn hook(&self, event: &str, payload: Value) {
            run_hook(&self.settings, &self.session, event, None, payload);
        }

        fn respond(id: &Value, response: Value) {
            emit(json!({"type": "control_response", "response": {"subtype": "success", "request_id": id, "response": response}}));
        }

        /// A control request from the host. Returns true for an interrupt.
        fn control(&mut self, m: &Value) -> bool {
            let id = m.get("request_id").cloned().unwrap_or(Value::Null);
            let r = &m["request"];
            match r["subtype"].as_str().unwrap_or("") {
                "set_model" => {
                    let model = r["model"].as_str().unwrap_or("");
                    if model == "bad" {
                        emit(json!({"type": "control_response", "response": {"subtype": "error", "request_id": id, "error": "unknown model: bad"}}));
                    } else {
                        self.model = format!("claude-{model}-fake");
                        Self::respond(&id, json!({"model": self.model}));
                    }
                }
                "set_permission_mode" => {
                    self.mode = r["mode"].as_str().unwrap_or("default").to_string();
                    Self::respond(&id, json!({"mode": self.mode}));
                    emit(json!({"type": "system", "subtype": "status", "status": null, "permissionMode": self.mode, "session_id": self.session}));
                }
                "interrupt" => {
                    Self::respond(&id, json!({"still_queued": []}));
                    return true;
                }
                other => emit(json!({"type": "control_response", "response": {"subtype": "error", "request_id": id, "error": format!("unknown {other}")}})),
            }
            false
        }

        /// The next message from the host, or None when its input ended.
        fn recv(&mut self) -> Option<Value> {
            self.rx.recv().ok()
        }

        /// Wait for the answer to our request `id`; prompts that come meanwhile wait their turn.
        /// None: the turn was interrupted (or the input ended).
        fn answer(&mut self, id: &str) -> Option<Value> {
            loop {
                let m = self.recv()?;
                match m["type"].as_str() {
                    Some("control_response") if m.pointer("/response/request_id").and_then(Value::as_str) == Some(id) => {
                        return m.pointer("/response/response").cloned();
                    }
                    Some("control_request") => {
                        if self.control(&m) {
                            return None;
                        }
                    }
                    Some("user") => self.queued.push_back(m),
                    _ => {}
                }
            }
        }

        fn result(&mut self, subtype: &str, is_error: bool, result: Option<&str>) {
            self.cost += 0.0125;
            emit(json!({"type": "result", "subtype": subtype, "is_error": is_error, "result": result, "total_cost_usd": self.cost, "num_turns": 1, "session_id": self.session, "stop_reason": null}));
        }

        fn say(&self, text: &str) {
            emit(json!({"type": "assistant", "message": {"role": "assistant", "content": [{"type": "text", "text": text}]}, "session_id": self.session}));
        }

        fn ask(&mut self, tool: &str, input: Value, suggestions: Value) -> Option<Value> {
            self.next += 1;
            let id = format!("fake-perm-{}", self.next);
            emit(json!({"type": "assistant", "message": {"role": "assistant", "content": [{"type": "tool_use", "id": format!("toolu_{}", self.next), "name": tool, "input": input}]}}));
            emit(json!({"type": "control_request", "request_id": id, "request": {"subtype": "can_use_tool", "tool_name": tool, "display_name": tool, "input": input, "permission_suggestions": suggestions, "tool_use_id": format!("toolu_{}", self.next)}}));
            self.answer(&id)
        }

        fn turn(&mut self, m: Value) {
            let content = m.pointer("/message/content").cloned().unwrap_or(Value::Null);
            let (text, images) = match &content {
                Value::String(t) => (t.clone(), 0),
                Value::Array(blocks) => (
                    blocks.iter().filter_map(|b| b["text"].as_str()).collect::<Vec<_>>().join(""),
                    blocks.iter().filter(|b| b["type"] == "image").count(),
                ),
                _ => (String::new(), 0),
            };
            emit(json!({"type": "system", "subtype": "init", "session_id": self.session, "model": self.model, "permissionMode": self.mode, "apiKeySource": "none", "tools": ["Bash"]}));
            let mut replay = m.clone();
            replay["isReplay"] = json!(true);
            emit(replay);
            self.hook("UserPromptSubmit", json!({"prompt": text, "permission_mode": self.mode}));
            match text.trim() {
                "perm" => {
                    let input = json!({"command": "rm -rf build", "description": "Remove the build folder"});
                    let rules = json!([{"type": "addRules", "rules": [{"toolName": "Bash", "ruleContent": "rm -rf build"}], "behavior": "allow", "destination": "localSettings"}]);
                    match self.ask("Bash", input, rules) {
                        None => self.result("error_during_execution", true, None),
                        Some(a) if a["behavior"] == "allow" => {
                            let kept = if a.get("updatedPermissions").map_or(false, |p| p.is_array()) { " (and kept the rule)" } else { "" };
                            self.say(&format!("permission allowed{kept}"));
                            self.result("success", false, Some(&format!("permission allowed{kept}")));
                            self.hook("Stop", json!({"last_assistant_message": "permission allowed"}));
                        }
                        Some(a) => {
                            let message = a["message"].as_str().unwrap_or("refused");
                            emit(json!({"type": "user", "message": {"role": "user", "content": [{"type": "tool_result", "content": message, "is_error": true, "tool_use_id": "toolu"}]}}));
                            if a["interrupt"] == true {
                                self.result("error_during_execution", true, None);
                            } else {
                                self.say("permission refused");
                                self.result("success", false, Some("permission refused"));
                            }
                        }
                    }
                }
                "ask" => {
                    let input = json!({"questions": [{"question": "Which one?", "options": [{"label": "Red"}, {"label": "Blue"}]}]});
                    match self.ask("AskUserQuestion", input, json!([])) {
                        None => self.result("error_during_execution", true, None),
                        Some(a) => {
                            let answer = if a["behavior"] == "deny" { "decided myself" } else { "got an answer" };
                            self.say(answer);
                            self.result("success", false, Some(answer));
                        }
                    }
                }
                "slow" => {
                    emit(json!({"type": "assistant", "message": {"role": "assistant", "content": [{"type": "tool_use", "id": "toolu_slow", "name": "Bash", "input": {"command": "sleep 600"}}]}}));
                    loop {
                        let Some(m) = self.recv() else { return };
                        match m["type"].as_str() {
                            Some("control_request") if self.control(&m) => break,
                            Some("user") => self.queued.push_back(m),
                            _ => {}
                        }
                    }
                    self.result("error_during_execution", true, None);
                }
                "fail" => self.result("success", true, Some("Credit balance is too low")),
                _ => {
                    let reply = if images > 0 { format!("echo: {text} [{images} image{}]", if images == 1 { "" } else { "s" }) } else { format!("echo: {text}") };
                    self.say(&reply);
                    self.result("success", false, Some(&reply));
                    self.hook("Stop", json!({"last_assistant_message": reply}));
                }
            }
        }
    }

    pub fn run(args: &[String], settings: Value, session: String, model: String, resumed: bool) -> ! {
        let log = std::fs::OpenOptions::new().create(true).append(true).open(".fake-claude.log").expect("log file");
        let (tx, rx) = mpsc::channel();
        let mut raw_log = log.try_clone().expect("log file");
        std::thread::spawn(move || {
            for line in std::io::stdin().lock().lines() {
                let Ok(line) = line else { break };
                let _ = writeln!(raw_log, "{line}");
                if let Ok(m) = serde_json::from_str::<Value>(&line) {
                    if tx.send(m).is_err() {
                        break;
                    }
                }
            }
        });
        let mode = args.iter().position(|a| a == "--permission-mode").and_then(|i| args.get(i + 1)).cloned().unwrap_or_else(|| "default".to_string());
        let mut p = P { settings, session, model, mode, rx, queued: VecDeque::new(), log, cost: 0.0, next: 0 };
        let _ = &p.log;
        p.hook("SessionStart", json!({"source": if resumed { "resume" } else { "startup" }, "model": p.model}));
        if let Some(title) = args.iter().position(|a| a == "--name").and_then(|i| args.get(i + 1)) {
            emit(json!({"type": "system", "subtype": "session_title_changed", "title": title, "session_id": p.session}));
        }
        loop {
            let m = match p.queued.pop_front() {
                Some(m) => m,
                None => match p.recv() {
                    Some(m) => m,
                    None => break,
                },
            };
            match m["type"].as_str() {
                Some("user") => p.turn(m),
                Some("control_request") => {
                    p.control(&m);
                }
                _ => {}
            }
        }
        p.hook("SessionEnd", json!({"reason": "other"}));
        std::process::exit(0);
    }
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    match args.iter().map(String::as_str).collect::<Vec<_>>().as_slice() {
        ["--version"] => {
            println!("0.0.0 (fake Claude Code)");
            return;
        }
        ["auth", "status", ..] => {
            let folder = std::env::var("CLAUDE_CONFIG_DIR").unwrap_or_default();
            let out = std::env::var("FAKE_CLAUDE_LOGGED_OUT").is_ok() || (!folder.is_empty() && std::path::Path::new(&folder).join("logged-out").exists());
            if out {
                println!("{{\"loggedIn\":false,\"authMethod\":\"none\"}}");
                std::process::exit(1);
            }
            match std::env::var("FAKE_CLAUDE_EMAIL") {
                Ok(email) => println!("{}", json!({"loggedIn": true, "authMethod": "claude.ai", "email": email, "subscriptionType": "max", "planTier": "max_20x"})),
                Err(_) => println!("{{\"loggedIn\":true,\"authMethod\":\"fake\"}}"),
            }
            return;
        }
        ["auth", "login", ..] => {
            let folder = std::env::var("CLAUDE_CONFIG_DIR").unwrap_or_default();
            if let Ok(log) = std::env::var("FAKE_CLAUDE_LOGINS") {
                let mut file = std::fs::OpenOptions::new().create(true).append(true).open(log).unwrap();
                writeln!(file, "{folder}").unwrap();
            }
            if !folder.is_empty() {
                let _ = std::fs::remove_file(std::path::Path::new(&folder).join("logged-out"));
            }
            println!("fake login done");
            return;
        }
        ["agents", "--json"] => {
            println!("[]");
            return;
        }
        _ => {}
    }
    let value_of = |flag: &str| args.iter().position(|a| a == flag).and_then(|i| args.get(i + 1)).cloned();
    if value_of("--model").as_deref() == Some("broken") {
        eprintln!("fake claude: cannot start");
        std::process::exit(3);
    }
    let settings = value_of("--settings")
        .and_then(|path| std::fs::read_to_string(path).ok())
        .and_then(|text| serde_json::from_str(&text).ok())
        .unwrap_or(Value::Null);
    // Headless (`-p`): no window, JSON lines in and out.
    if args.iter().any(|a| a == "-p" || a == "--print") {
        let started = json!({"args": args, "config_dir": std::env::var("CLAUDE_CONFIG_DIR").ok(), "claudecode": std::env::var("CLAUDECODE").ok(), "clb_session": std::env::var("CLB_SESSION").ok(), "classic": std::env::var("CLAUDE_CODE_DISABLE_ALTERNATE_SCREEN").ok()});
        let _ = std::fs::write(".fake-claude.start", started.to_string());
        let resumed = args.iter().any(|a| a == "--resume" || a == "--continue");
        let session = value_of("--session-id").or_else(|| value_of("--resume")).unwrap_or_else(|| "continued-conversation".to_string());
        print::run(&args, settings, session, value_of("--model").unwrap_or_else(|| "claude-opus-5-5".to_string()), resumed);
    }
    let log = std::fs::OpenOptions::new().create(true).append(true).open(".fake-claude.log").expect("log file");
    let mut saved: libc::termios = unsafe { std::mem::zeroed() };
    raw_mode(true, &mut saved);
    // Ask the terminal to mark pastes, as the real CLI does.
    out("\x1b[?2004h");
    // The CLI's full-screen mode: it draws on the terminal's other screen, which keeps no earlier lines.
    if std::env::var("FAKE_CLAUDE_FULLSCREEN").is_ok() {
        out("\x1b[?1049h");
    }
    // Which conversation: a new one, a given one (`--resume <id>`), the last one (`--continue`), or
    // one picked from a list (`--resume` with no id).
    let resume_id = value_of("--resume").filter(|v| !v.starts_with('-'));
    let picking = args.iter().any(|a| a == "--resume") && resume_id.is_none();
    let session = value_of("--session-id")
        .or(resume_id)
        .unwrap_or_else(|| if picking { "picked-conversation".to_string() } else { "continued-conversation".to_string() });
    let given_name = value_of("--name");
    title(given_name.as_deref().unwrap_or("Claude Code"));
    if picking {
        out("Resume a conversation\n❯ 1. an earlier conversation\n  2. an even earlier one\nEnter to select\n");
        loop {
            match read_byte(200) {
                Some(b'\r') | Some(b'1') => break,
                _ => {}
            }
        }
    }
    let mut fake = Fake {
        settings,
        named: given_name.is_some(),
        mode: 0,
        model: value_of("--model").unwrap_or_else(|| "claude-opus-5-5".to_string()),
        session,
        log,
        line: Vec::new(),
        pasting: false,
        paste_start: 0,
        images: 0,
        marked: None,
        suggestion: None,
        unread: None,
        boxed: false,
        shells: 0,
        transcript: None,
    };
    // Its conversation's file: kept where it is, or started now for a new one.
    fake.transcript = transcript_of(&fake.session);
    if let Some(path) = &fake.transcript {
        if !path.exists() {
            start_transcript(path, &fake.session, "");
        }
    }
    // Record how it was started, for the tests.
    let started = json!({"args": args, "config_dir": std::env::var("CLAUDE_CONFIG_DIR").ok(), "claudecode": std::env::var("CLAUDECODE").ok(), "clb_session": std::env::var("CLB_SESSION").ok(), "classic": std::env::var("CLAUDE_CODE_DISABLE_ALTERNATE_SCREEN").ok()});
    let _ = std::fs::write(".fake-claude.start", started.to_string());
    fake.run();
}
