//! Typing into a session and pressing keys in it, through tmux.

use crate::config::Ctx;
use crate::journal;
use crate::keys::Key;
use crate::registry;
use crate::state::Status;
use crate::util::{now_ms, sleep_ms, truncate};
use anyhow::{bail, Result};
use serde_json::json;
use std::os::unix::io::AsRawFd;
use std::path::{Path, PathBuf};

/// One piece of a message. An image's path is pasted on its own, the way a picture dropped into
/// Claude's terminal arrives: the CLI then attaches the picture and shows `[Image #N]` for it.
#[derive(Debug, Clone, PartialEq)]
pub enum Part {
    Text(String),
    Image(PathBuf),
}

/// Text was not typed because a dialog is (or may be) open in the session. A dialog is answered
/// with keys; typed text followed by Enter could pick an answer by accident.
#[derive(Debug)]
pub struct DialogOpen(pub String);

impl std::fmt::Display for DialogOpen {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}", self.0)
    }
}
impl std::error::Error for DialogOpen {}

#[derive(Debug, PartialEq)]
pub struct Sent {
    /// Claude was busy, so the CLI queued the message.
    pub queued: bool,
    /// A slash command or a `!` shell line, not a prompt.
    pub command: bool,
    /// For a prompt sent to an idle session: whether the CLI reported it as submitted.
    pub confirmed: Option<bool>,
}

/// Remove characters that cannot be seen and only confuse a terminal: text-direction marks and
/// zero-width spaces (Telegram adds them around Persian text). The zero-width joiners that Persian
/// spelling needs are kept.
pub fn sanitize(text: &str) -> String {
    strip(text).trim_matches('\n').to_string()
}

fn strip(text: &str) -> String {
    text.replace("\r\n", "\n")
        .replace('\r', "\n")
        .chars()
        .filter(|c| !matches!(c, '\u{200B}' | '\u{200E}' | '\u{200F}' | '\u{202A}'..='\u{202E}' | '\u{2066}'..='\u{2069}' | '\u{FEFF}'))
        .filter(|c| !c.is_control() || *c == '\n' || *c == '\t')
        .collect()
}

/// The parts of a message, cleaned like `sanitize`: the text between two images keeps its line
/// breaks, the message as a whole has none at its start or end, and no part is empty.
pub fn clean_parts(parts: &[Part]) -> Vec<Part> {
    let mut out: Vec<Part> = Vec::new();
    for part in parts {
        match part {
            Part::Text(text) => {
                let text = strip(text);
                if text.is_empty() {
                    continue;
                }
                if let Some(Part::Text(last)) = out.last_mut() {
                    last.push_str(&text);
                } else {
                    out.push(Part::Text(text));
                }
            }
            Part::Image(path) => out.push(Part::Image(path.clone())),
        }
    }
    if let Some(Part::Text(first)) = out.first_mut() {
        *first = first.trim_start_matches('\n').to_string();
    }
    if let Some(Part::Text(last)) = out.last_mut() {
        *last = last.trim_end_matches('\n').to_string();
    }
    out.retain(|p| !matches!(p, Part::Text(t) if t.is_empty()));
    out
}

/// The message as one text: an image as its path.
pub fn flat(parts: &[Part]) -> String {
    parts
        .iter()
        .map(|p| match p {
            Part::Text(t) => t.clone(),
            Part::Image(path) => path.display().to_string(),
        })
        .collect()
}

/// An image's path the way the terminal pastes a dropped file: a space is escaped.
fn dropped_path(path: &Path) -> String {
    path.display().to_string().replace(' ', "\\ ")
}

/// One writer at a time per session, so two requests cannot interleave their keys.
pub struct InputLock(std::fs::File);

impl InputLock {
    pub fn take(dir: &Path) -> Result<InputLock> {
        let file = std::fs::OpenOptions::new().create(true).write(true).truncate(false).open(dir.join("input.lock"))?;
        unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX) };
        Ok(InputLock(file))
    }
}
impl Drop for InputLock {
    fn drop(&mut self) {
        unsafe { libc::flock(self.0.as_raw_fd(), libc::LOCK_UN) };
    }
}

/// Type `text` into the session and press Enter, as if it was typed at the keyboard.
/// `force` skips the dialog check (for when the user has looked at the screen and wants it anyway).
pub fn send_text(ctx: &Ctx, id: &str, text: &str, origin: &str, force: bool) -> Result<Sent> {
    send(ctx, id, &[Part::Text(text.to_string())], origin, force, false, false)
}

/// A command that clb itself types for a button or a check (`/rename …`, `/model …`, `/usage`):
/// the same as `send_text`, but written down as clb's, so it is not among the prompts the user
/// goes back through (`prompts`).
pub fn send_command(ctx: &Ctx, id: &str, command: &str, origin: &str) -> Result<Sent> {
    send(ctx, id, &[Part::Text(command.to_string())], origin, false, false, true)
}

/// A message with images in it (`Part::Image`), with Enter or, with `now`, Claude's "send now" keys.
pub fn send_parts(ctx: &Ctx, id: &str, parts: &[Part], origin: &str, force: bool, now: bool) -> Result<Sent> {
    send(ctx, id, parts, origin, force, now, false)
}

/// The same, but sent with Claude's "send now" keys (Ctrl+X Ctrl+S) instead of Enter: while Claude
/// is working the text is not queued behind the running step. Claude takes it, and anything that
/// was queued before, right away. When nothing is running it is the same as Enter.
pub fn send_text_now(ctx: &Ctx, id: &str, text: &str, origin: &str, force: bool) -> Result<Sent> {
    send(ctx, id, &[Part::Text(text.to_string())], origin, force, true, false)
}

/// What a send writes down. `by_clb`: a command clb typed itself (see `send_command`).
fn sent_event(ctx: &Ctx, text: &str, origin: &str, now: bool, by_clb: bool) -> serde_json::Value {
    let mut event = json!({"origin": origin, "chars": text.chars().count(), "text": truncate(&crate::snippets::redact(&ctx.paths.home, text), 2000), "now": now});
    if by_clb {
        event["by"] = json!("clb");
    }
    event
}

fn send(ctx: &Ctx, id: &str, parts: &[Part], origin: &str, force: bool, now: bool, by_clb: bool) -> Result<Sent> {
    let dir = ctx.paths.session_dir(id);
    let view = registry::get(ctx, id)?;
    if !view.alive {
        bail!("session {id} is not running");
    }
    let parts = clean_parts(parts);
    let text = flat(&parts);
    if text.is_empty() {
        bail!("there is nothing to send");
    }
    for part in &parts {
        if let Part::Image(path) = part {
            if !path.is_file() {
                bail!("the picture {} is not there any more", path.display());
            }
        }
    }
    let _lock = InputLock::take(&dir)?;
    // Read the state again now that no other writer is in the way.
    let view = registry::get(ctx, id)?;
    if view.status.blocks_text() && !force {
        let why = match &view.status {
            Status::Waiting(kind) => format!("a {kind} dialog is open; answer it with keys first"),
            _ => "the session is still starting (it may be asking a question); look at the screen first".to_string(),
        };
        return Err(DialogOpen(why).into());
    }
    if view.meta.headless {
        return send_headless(ctx, &dir, &view, &parts, &text, origin, now, by_clb);
    }

    let tmux = ctx.tmux();
    let name = view.meta.tmux_name();
    // One of Claude's own lists (models, earlier conversations, …) is a dialog too, and no hook
    // reports it: the screen shows it.
    if !force && crate::screen::peek(ctx, &name).map_or(false, |screen| crate::dialog::looks_open(&screen)) {
        return Err(DialogOpen("a dialog is open on the screen; answer it with its choices or keys first".into()).into());
    }
    let before = journal::len(&dir);
    let started = now_ms();

    // A leading `/` or `!` is pressed as a key, so the CLI switches to command or shell mode the
    // same way it does at the keyboard; the rest is pasted.
    let command = matches!(parts.first(), Some(Part::Text(t)) if t.starts_with('/') || t.starts_with('!'));
    let mut images = 0;
    for (i, part) in parts.iter().enumerate() {
        if i > 0 {
            // Each paste on its own, so that the CLI sees an image's path as a paste of its own.
            sleep_ms(250);
        }
        match part {
            Part::Text(t) => {
                let rest = if i == 0 && command {
                    tmux.send_literal(&name, &t[..1])?;
                    sleep_ms(80);
                    &t[1..]
                } else {
                    t.as_str()
                };
                if !rest.is_empty() {
                    tmux.paste(&name, rest)?;
                }
            }
            Part::Image(path) => {
                tmux.paste(&name, &dropped_path(path))?;
                images += 1;
            }
        }
    }
    // Give the CLI time to take the paste in before Enter; more for a long text, and for each
    // picture, which it reads before it shows `[Image #N]`.
    sleep_ms(250 + (text.len() as u64 / 40).min(1250) + images * 600);

    // A prompt that opened in the meantime must not receive our Enter.
    if !force {
        let (new_events, _) = journal::read_from(&dir, before);
        if new_events.iter().any(|e| e.is_hook("PermissionRequest") || e.is_hook("PreToolUse")) {
            return Err(DialogOpen(
                "a dialog opened while the text was being typed; the text is in the input box and was not sent".into(),
            )
            .into());
        }
    }
    tmux.send_keys(&name, if now && !view.meta.is_codex() { &["C-x", "C-s"] } else { &["Enter"] })?;
    journal::append(&dir, "clb", "Send", sent_event(ctx, &text, origin, now, by_clb))?;

    let queued = !now && view.status == Status::Busy;
    let confirmed = if matches!(view.status, Status::Idle | Status::Background(_)) && !command {
        Some(wait_for_submit(&dir, before, started))
    } else {
        None
    };
    Ok(Sent { queued, command, confirmed })
}

/// Wait a few seconds for the CLI to report the prompt as submitted.
fn wait_for_submit(dir: &Path, offset: u64, started: u64) -> bool {
    wait_for(dir, offset, started, 4000, |e| e.is_hook("UserPromptSubmit") || (e.src == crate::headless::SRC && e.event == "Prompt"))
}

/// Wait up to `ms` (counted from `started`) for an event written after `offset`.
pub fn wait_for(dir: &Path, offset: u64, started: u64, ms: u64, wanted: impl Fn(&journal::Event) -> bool) -> bool {
    loop {
        let (events, _) = journal::read_from(dir, offset);
        if events.iter().any(&wanted) {
            return true;
        }
        if now_ms().saturating_sub(started) >= ms {
            return false;
        }
        sleep_ms(100);
    }
}

/// A message for a headless session: handed to its runner, which gives it to Claude. While Claude
/// is working it waits, and Claude takes it when it can; `now` changes nothing there.
#[allow(clippy::too_many_arguments)]
fn send_headless(ctx: &Ctx, dir: &Path, view: &crate::state::SessionView, parts: &[Part], text: &str, origin: &str, now: bool, by_clb: bool) -> Result<Sent> {
    if text.starts_with('!') {
        bail!("a `!` shell line only works in an interactive session; ask Claude to run the command instead");
    }
    let before = journal::len(dir);
    let started = now_ms();
    crate::headless::post(dir, json!({"prompt": crate::headless::parts_json(parts)}))?;
    journal::append(dir, "clb", "Send", sent_event(ctx, text, origin, now, by_clb))?;
    let command = text.starts_with('/');
    let queued = view.status == Status::Busy || view.status.is_waiting();
    let confirmed = (!queued && !command).then(|| wait_for_submit(dir, before, started));
    Ok(Sent { queued, command, confirmed })
}

/// Hand a request to a headless session's runner and wait for what it reports back.
fn ask_runner(dir: &Path, request: serde_json::Value, reported: &str) -> bool {
    let before = journal::len(dir);
    let started = now_ms();
    if crate::headless::post(dir, request).is_err() {
        return false;
    }
    wait_for(dir, before, started, 3000, |e| e.src == crate::headless::SRC && e.event == reported)
}

/// Give a question an answer of one's own. The CLI adds a "Type something." choice to its
/// questions: this picks it (by its number), types the text into it and presses Enter.
/// A dialog without that choice (a permission prompt) is not touched.
pub fn answer(ctx: &Ctx, id: &str, text: &str, origin: &str) -> Result<()> {
    let dir = ctx.paths.session_dir(id);
    let view = registry::get(ctx, id)?;
    if !view.alive {
        bail!("session {id} is not running");
    }
    if !view.status.is_waiting() {
        bail!("no question is open in session {id}");
    }
    if view.meta.headless {
        return Err(DialogOpen("a headless session only asks permission, and that is answered with a choice (clb choose / clb key)".into()).into());
    }
    let text = sanitize(text);
    if text.trim().is_empty() {
        bail!("there is no answer to send");
    }
    let _lock = InputLock::take(&dir)?;
    let tmux = ctx.tmux();
    let name = view.meta.tmux_name();
    let dialog = crate::dialog::read(&crate::screen::peek(ctx, &name)?);
    let Some(key) = dialog.own_answer else {
        return Err(DialogOpen("this dialog has no place for an answer of your own; pick one of its choices".into()).into());
    };
    let digit = key.to_string();
    tmux.send_keys(&name, &[digit.as_str()])?;
    // The CLI moves its cursor to that row; type only once it is there.
    let mut there = false;
    for _ in 0..10 {
        sleep_ms(120);
        let now = crate::dialog::read(&crate::screen::peek(ctx, &name)?);
        if now.choices.iter().any(|c| c.key == key && c.selected) {
            there = true;
            break;
        }
    }
    if !there {
        bail!("the question did not take the choice for an own answer; look at the screen and answer with the keys");
    }
    tmux.paste(&name, &text)?;
    sleep_ms(250 + (text.len() as u64 / 40).min(1250));
    tmux.send_keys(&name, &["Enter"])?;
    journal::append(&dir, "clb", "Answer", json!({"origin": origin, "chars": text.chars().count(), "text": truncate(&crate::snippets::redact(&ctx.paths.home, &text), 2000)}))?;
    Ok(())
}

/// Pick a choice of the open dialog by its place in the list (1 is the first). A numbered choice
/// is picked with its digit. A dialog that draws its choices without numbers is answered the way
/// it is at the keyboard: the cursor is moved to the choice, and only when the screen shows it
/// there is Enter pressed. `made_for` is the label's short number when the request came from a
/// button, so a button made for another dialog picks nothing.
pub fn choose(ctx: &Ctx, id: &str, number: usize, made_for: Option<u16>, origin: &str) -> Result<String> {
    let dir = ctx.paths.session_dir(id);
    let view = registry::get(ctx, id)?;
    if !view.alive {
        bail!("session {id} is not running");
    }
    let _lock = InputLock::take(&dir)?;
    let tmux = ctx.tmux();
    let name = view.meta.tmux_name();
    let screen = crate::screen::peek(ctx, &name)?;
    if !view.status.blocks_text() && !crate::dialog::looks_open(&screen) {
        bail!("no dialog is open in session {id}");
    }
    let found = crate::dialog::read(&screen);
    let Some(choice) = number.checked_sub(1).and_then(|at| found.choices.get(at)).cloned() else {
        bail!("the dialog on the screen has no choice {number} (it has {}); look at the screen", found.choices.len());
    };
    if made_for.map_or(false, |hash| hash != crate::dialog::label_hash(&choice.label)) {
        bail!("the dialog changed since that button was shown, so nothing was picked; look at the screen again");
    }
    if view.meta.headless {
        if !view.status.is_waiting() {
            bail!("no dialog is open in session {id}");
        }
        if !ask_runner(&dir, json!({"choose": number}), "Answered") {
            bail!("the session did not take the answer; look at the screen");
        }
        journal::append(&dir, "clb", "Choose", json!({"origin": origin, "number": number, "label": truncate(&choice.label, 200)}))?;
        return Ok(choice.label);
    }
    if choice.key != 0 {
        tmux.send_keys(&name, &[choice.key.to_string().as_str()])?;
    } else {
        let Some(from) = found.choices.iter().position(|c| c.selected) else {
            bail!("the cursor of the dialog was not found; look at the screen and use the arrow keys");
        };
        let target = number - 1;
        let (key, steps) = if target >= from { ("Down", target - from) } else { ("Up", from - target) };
        for _ in 0..steps {
            tmux.send_keys(&name, &[key])?;
            sleep_ms(60);
        }
        // Enter only once the screen shows the cursor on that very choice.
        let mut there = false;
        for _ in 0..10 {
            let now = crate::dialog::read(&crate::screen::peek(ctx, &name)?);
            if now.choices.get(target).map_or(false, |c| c.selected && c.label == choice.label) {
                there = true;
                break;
            }
            sleep_ms(100);
        }
        if !there {
            bail!("the cursor did not reach that choice, so Enter was not pressed; look at the screen and use the arrow keys");
        }
        tmux.send_keys(&name, &["Enter"])?;
    }
    journal::append(&dir, "clb", "Choose", json!({"origin": origin, "number": number, "label": truncate(&choice.label, 200)}))?;
    Ok(choice.label)
}

/// Press one key in the session.
pub fn send_key(ctx: &Ctx, id: &str, key: Key, origin: &str) -> Result<()> {
    let dir = ctx.paths.session_dir(id);
    let view = registry::get(ctx, id)?;
    if !view.alive {
        bail!("session {id} is not running");
    }
    if view.meta.headless {
        return key_headless(ctx, id, &view, key, origin);
    }
    let _lock = InputLock::take(&dir)?;
    let presses = key.presses();
    ctx.tmux().send_keys(&view.meta.tmux_name(), &presses.iter().map(String::as_str).collect::<Vec<_>>())?;
    journal::append(&dir, "clb", "Key", json!({"origin": origin, "key": key.code()}))?;
    Ok(())
}

/// Stop the running turn (Esc). Returns false when there was nothing to stop.
pub fn cancel(ctx: &Ctx, id: &str, origin: &str) -> Result<bool> {
    let dir = ctx.paths.session_dir(id);
    let view = registry::get(ctx, id)?;
    if !view.alive {
        bail!("session {id} is not running");
    }
    if !matches!(view.status, Status::Busy | Status::Waiting(_)) {
        return Ok(false);
    }
    let _lock = InputLock::take(&dir)?;
    if view.meta.headless {
        crate::headless::post(&dir, json!({"interrupt": true}))?;
    } else {
        ctx.tmux().send_keys(&view.meta.tmux_name(), &["Escape"])?;
    }
    journal::append(&dir, "clb", "Cancel", json!({"origin": origin}))?;
    Ok(true)
}

/// A key for a headless session, which has no screen to press it on: a digit picks that choice of
/// the open permission prompt, Enter the first one, Esc refuses it (or stops the running turn).
fn key_headless(ctx: &Ctx, id: &str, view: &crate::state::SessionView, key: Key, origin: &str) -> Result<()> {
    let waiting = view.status.is_waiting();
    match key {
        Key::Digit(n) if waiting && n > 0 => choose(ctx, id, n as usize, None, origin).map(|_| ()),
        Key::Enter if waiting => choose(ctx, id, 1, None, origin).map(|_| ()),
        Key::Escape if waiting => {
            let last = crate::dialog::read(&crate::screen::peek(ctx, &view.meta.tmux_name())?).choices.len().max(1);
            choose(ctx, id, last, None, origin).map(|_| ())
        }
        Key::Escape => cancel(ctx, id, origin).map(|_| ()),
        Key::Digit(_) | Key::Enter => bail!("no dialog is open in session {id}"),
        other => bail!(
            "{} does nothing in a headless session: it has no screen to press keys on (use clb send, clb choose, clb cancel, clb mode)",
            other.code()
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn invisible_marks_are_removed_and_persian_joiners_kept() {
        let zwnj = '\u{200C}';
        let typed = format!("\u{200F}می{zwnj}خواهم\u{200E} test\u{200B}\u{FEFF}");
        assert_eq!(sanitize(&typed), format!("می{zwnj}خواهم test"));
    }

    #[test]
    fn line_endings_and_control_characters() {
        assert_eq!(sanitize("a\r\nb\rc\n"), "a\nb\nc");
        assert_eq!(sanitize("x\u{1b}[31my\u{7}"), "x[31my", "escape and bell cannot be sent as text");
        assert_eq!(sanitize("\n\n"), "");
        assert_eq!(sanitize("  keep spaces  "), "  keep spaces  ");
    }

    #[test]
    fn a_message_with_pictures_in_it() {
        let image = |p: &str| Part::Image(PathBuf::from(p));
        let text = |t: &str| Part::Text(t.to_string());
        // Line breaks between the parts stay; the message has none at its ends; empty parts go.
        let parts = clean_parts(&[text("\n\nlook at "), image("/f/a.png"), text(""), text("\nand\r\n"), text("\u{200B}"), image("/f/b.png"), text(" ok\n\n")]);
        assert_eq!(parts, [text("look at "), image("/f/a.png"), text("\nand\n"), image("/f/b.png"), text(" ok")]);
        assert_eq!(flat(&parts), "look at /f/a.png\nand\n/f/b.png ok");
        assert_eq!(clean_parts(&[text("\n"), text("")]), []);
        assert_eq!(dropped_path(Path::new("/a b/c.png")), "/a\\ b/c.png");
    }
}
