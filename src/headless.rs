//! Headless sessions: Claude Code without its interactive window, as `claude -p` in its streaming
//! mode (`--input-format stream-json`), the way the Agent SDK runs it. Some plans pay for that kind
//! of use only (an API credit that covers the Agent SDK and `claude -p` but not the interactive
//! CLI); a headless session is how such an account runs in clb.
//!
//! It lives in a tmux pane like every other session, so it is listed, opened and closed the same
//! way. The pane runs `clb headless --dir <session folder> -- claude -p …`, which:
//! - prints what happens in the pane: the prompts, Claude's text, the tools it uses, each turn's
//!   end and what it cost. `clb screen` and `clb attach` show that, and a line typed into the pane
//!   is sent as a prompt;
//! - takes clb's requests from the session's `inbox/` folder, one JSON file each (`post`): prompts
//!   (with pictures), answers to permission prompts, interrupt, permission mode and model;
//! - asks Claude's permission prompts (`--permission-prompt-tool stdio`) as a dialog drawn the way
//!   Claude draws one, so the page and the bot offer the same choices for it;
//! - writes the session's state into its event file (`src: "run"`, see `state::Fold`): no hook
//!   reports an interrupted turn or a refused tool there.

use crate::journal;
use crate::util::{now_ms, one_line};
use anyhow::{Context, Result};
use serde_json::{json, Value};
use std::collections::{HashMap, VecDeque};
use std::io::{BufRead, Write};
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{ChildStdin, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc, Arc};
use std::time::{Duration, Instant};

/// The source of the events the runner writes.
pub const SRC: &str = "run";

/// The flags a headless session's claude is started with, right after the binary.
pub fn claude_flags() -> Vec<String> {
    [
        "-p",
        "--input-format",
        "stream-json",
        "--output-format",
        "stream-json",
        "--verbose",
        "--replay-user-messages",
        "--permission-prompt-tool",
        "stdio",
    ]
    .iter()
    .map(|s| s.to_string())
    .collect()
}

/// Flags clb sets itself for a headless session; given by hand they would break the runner.
pub const MANAGED: &[&str] = &["--input-format", "--output-format", "--permission-prompt-tool", "--replay-user-messages"];

/// The permission modes in the order `clb mode` goes through them, as Shift+Tab does at the keyboard.
pub const MODES: &[&str] = &["auto", "default", "acceptEdits", "plan"];

/// The mode that follows the one a session is in (by the name clb shows it under).
pub fn next_mode(current: Option<&str>) -> &'static str {
    let at = current.and_then(|shown| MODES.iter().position(|m| crate::control::mode_name(m) == shown));
    match at {
        Some(i) => MODES[(i + 1) % MODES.len()],
        // Not known yet (Claude reports it with the first turn): the CLI starts in manual mode.
        None => MODES[2],
    }
}

fn inbox(dir: &Path) -> PathBuf {
    dir.join("inbox")
}

/// Hand a request to a headless session's runner. Requests are taken in the order they came.
pub fn post(dir: &Path, request: Value) -> Result<()> {
    let inbox = inbox(dir);
    std::fs::create_dir_all(&inbox).with_context(|| format!("cannot make {}", inbox.display()))?;
    let stamp = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_nanos()).unwrap_or(0);
    let name = format!("{stamp:024}-{}", &uuid::Uuid::new_v4().simple().to_string()[..8]);
    let part = inbox.join(format!(".{name}.part"));
    crate::config::write_private(&part, &request.to_string())?;
    std::fs::rename(&part, inbox.join(format!("{name}.json"))).context("cannot hand the request to the session")?;
    Ok(())
}

/// A message's parts as the runner takes them: `{"text": …}` and `{"image": <path>}`.
pub fn parts_json(parts: &[crate::input::Part]) -> Value {
    Value::Array(
        parts
            .iter()
            .map(|p| match p {
                crate::input::Part::Text(t) => json!({"text": t}),
                crate::input::Part::Image(path) => json!({"image": path.display().to_string()}),
            })
            .collect(),
    )
}

const B64: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";

fn base64(data: &[u8]) -> String {
    let mut out = String::with_capacity(data.len().div_ceil(3) * 4);
    for chunk in data.chunks(3) {
        let b = [chunk[0], *chunk.get(1).unwrap_or(&0), *chunk.get(2).unwrap_or(&0)];
        let n = (b[0] as u32) << 16 | (b[1] as u32) << 8 | b[2] as u32;
        for i in 0..4 {
            if i <= chunk.len() {
                out.push(B64[(n >> (18 - 6 * i)) as usize & 63] as char);
            } else {
                out.push('=');
            }
        }
    }
    out
}

fn media_type(path: &Path) -> Option<&'static str> {
    match path.extension()?.to_str()?.to_ascii_lowercase().as_str() {
        "png" => Some("image/png"),
        "jpg" | "jpeg" => Some("image/jpeg"),
        "gif" => Some("image/gif"),
        "webp" => Some("image/webp"),
        _ => None,
    }
}

/// The content of a user message: plain text, or blocks when there are pictures in it.
fn content(parts: &[Value]) -> Result<(Value, String)> {
    let mut blocks = Vec::new();
    let mut shown = String::new();
    let mut pictures = 0;
    for part in parts {
        if let Some(text) = part.get("text").and_then(Value::as_str) {
            blocks.push(json!({"type": "text", "text": text}));
            shown.push_str(text);
        } else if let Some(path) = part.get("image").and_then(Value::as_str) {
            let path = Path::new(path);
            let kind = media_type(path).with_context(|| format!("{} is not a picture Claude can read (png, jpg, gif, webp)", path.display()))?;
            let data = std::fs::read(path).with_context(|| format!("cannot read {}", path.display()))?;
            blocks.push(json!({"type": "image", "source": {"type": "base64", "media_type": kind, "data": base64(&data)}}));
            pictures += 1;
            shown.push_str(&format!("[Image #{pictures}]"));
        }
    }
    if pictures == 0 {
        return Ok((json!(shown), shown));
    }
    Ok((Value::Array(blocks), shown))
}

/// What a tool is about to do, in one line: `Bash: npm test`.
fn describe(tool: &str, input: &Value) -> String {
    let detail = ["command", "file_path", "url", "pattern", "query", "description"].iter().find_map(|k| input.get(*k).and_then(Value::as_str));
    match detail {
        Some(d) => format!("{tool}: {}", one_line(d, 160)),
        None => tool.to_string(),
    }
}

/// The text of a message's content: a string, or the text blocks of a list.
fn text_of(content: &Value) -> String {
    match content {
        Value::String(s) => s.clone(),
        Value::Array(blocks) => blocks
            .iter()
            .filter_map(|b| match b.get("type").and_then(Value::as_str) {
                Some("text") => b.get("text").and_then(Value::as_str).map(str::to_string),
                Some("image") => Some("[Image]".to_string()),
                _ => None,
            })
            .collect::<Vec<_>>()
            .join(""),
        _ => String::new(),
    }
}

#[derive(Clone, Copy, PartialEq, Debug)]
enum Answer {
    Allow,
    AllowAlways,
    Deny,
}

/// A permission prompt that waits for an answer.
struct Ask {
    request_id: String,
    tool: String,
    input: Value,
    suggestions: Value,
    choices: Vec<(String, Answer)>,
}

/// What the "don't ask again" choice would allow, shortly.
fn suggestion_label(suggestions: &Value) -> String {
    let mut parts = Vec::new();
    for s in suggestions.as_array().into_iter().flatten() {
        match s.get("type").and_then(Value::as_str) {
            Some("addRules") => {
                for r in s.get("rules").and_then(Value::as_array).into_iter().flatten() {
                    let tool = r.get("toolName").and_then(Value::as_str).unwrap_or("this tool");
                    parts.push(match r.get("ruleContent").and_then(Value::as_str) {
                        Some(content) => format!("{tool}({})", one_line(content, 40)),
                        None => tool.to_string(),
                    });
                }
            }
            Some("setMode") => parts.push(format!("{} for this session", crate::control::mode_name(s.get("mode").and_then(Value::as_str).unwrap_or("")))),
            _ => {}
        }
    }
    if parts.is_empty() {
        "Yes, and don't ask again for this".to_string()
    } else {
        format!("Yes, and don't ask again: {}", one_line(&parts.join(", "), 60))
    }
}

enum Input {
    /// A line Claude printed.
    Line(String),
    /// Claude's output ended.
    Closed,
    /// A line typed into the pane.
    Typed(String),
}

struct Runner {
    dir: PathBuf,
    home: PathBuf,
    stdin: Option<ChildStdin>,
    /// A turn is running: from the turn's start until its result.
    busy: bool,
    /// Prompts handed to Claude whose turn has not started yet, oldest first.
    sent: VecDeque<String>,
    /// The prompt of the running turn, and whether Claude has shown it back yet.
    started: String,
    replayed: bool,
    pending: VecDeque<Ask>,
    /// What each control request of ours was (by its id).
    requests: HashMap<String, &'static str>,
    next_request: u64,
    /// An interrupt was asked for: the turn that ends now was stopped, it did not fail.
    interrupting: bool,
    last_interrupt: Option<Instant>,
    /// What the last `Init` said (conversation, model, mode), so it is written only when it changes.
    reported: (String, String, String),
    mode: Option<String>,
}

fn say(text: &str) {
    let mut out = std::io::stdout().lock();
    let _ = writeln!(out, "{text}");
    let _ = out.flush();
}

impl Runner {
    fn note(&self, event: &str, payload: Value) {
        let _ = journal::append(&self.dir, SRC, event, payload);
    }

    fn write(&mut self, message: &Value) -> bool {
        let Some(stdin) = self.stdin.as_mut() else { return false };
        let mut line = message.to_string();
        line.push('\n');
        if stdin.write_all(line.as_bytes()).and_then(|_| stdin.flush()).is_err() {
            say("  ✗ Claude does not take input any more");
            self.stdin = None;
            return false;
        }
        true
    }

    fn control(&mut self, kind: &'static str, request: Value) {
        self.next_request += 1;
        let id = format!("clb-{}", self.next_request);
        self.requests.insert(id.clone(), kind);
        self.write(&json!({"type": "control_request", "request_id": id, "request": request}));
    }

    fn respond(&mut self, request_id: &str, response: Value) {
        self.write(&json!({"type": "control_response", "response": {"subtype": "success", "request_id": request_id, "response": response}}));
    }

    fn prompt(&mut self, parts: &[Value]) {
        match content(parts) {
            Ok((content, shown)) => {
                if shown.trim().is_empty() {
                    return;
                }
                if self.write(&json!({"type": "user", "message": {"role": "user", "content": content}, "parent_tool_use_id": null})) {
                    self.sent.push_back(shown);
                }
            }
            Err(e) => say(&format!("  ✗ not sent: {e:#}")),
        }
    }

    fn turn_starts(&mut self, prompt: String) {
        self.busy = true;
        self.replayed = false;
        self.started = prompt.clone();
        let safe = crate::snippets::redact(&self.home, &prompt);
        self.note("Prompt", json!({"prompt": crate::util::truncate(&safe, 60_000)}));
    }

    fn line(&mut self, raw: &str) {
        let Ok(m) = serde_json::from_str::<Value>(raw) else {
            if !raw.trim().is_empty() {
                say(raw);
            }
            return;
        };
        let kind = m.get("type").and_then(Value::as_str).unwrap_or("");
        let sub = m.get("subtype").and_then(Value::as_str).unwrap_or("");
        match (kind, sub) {
            ("system", "init") => {
                if !self.busy {
                    let prompt = self.sent.pop_front().unwrap_or_default();
                    self.turn_starts(prompt);
                }
                let s = |k: &str| m.get(k).and_then(Value::as_str).unwrap_or("").to_string();
                let now = (s("session_id"), s("model"), s("permissionMode"));
                if !now.2.is_empty() {
                    self.mode = Some(now.2.clone());
                }
                if now != self.reported {
                    self.note("Init", json!({"session_id": now.0, "model": now.1, "permission_mode": now.2}));
                    self.reported = now;
                }
            }
            ("system", "status") => {
                if let Some(mode) = m.get("permissionMode").and_then(Value::as_str) {
                    self.mode_is(mode);
                }
            }
            ("system", "session_title_changed") => {
                if let Some(title) = m.get("title").and_then(Value::as_str).filter(|t| !t.trim().is_empty()) {
                    self.note("Title", json!({"title": one_line(title, 200)}));
                }
            }
            ("system", "compact_boundary") => say("  (the conversation was compacted)"),
            ("user", _) => {
                let message = m.get("message").cloned().unwrap_or(Value::Null);
                if m.get("isReplay").and_then(Value::as_bool).unwrap_or(false) {
                    let text = text_of(message.get("content").unwrap_or(&Value::Null));
                    if !self.busy {
                        self.sent.pop_front();
                        self.turn_starts(text.clone());
                    }
                    if !self.replayed {
                        self.replayed = true;
                        say(&format!("\n❯ {text}"));
                    } else {
                        say(&format!("\n❯ {text}\n  (queued: Claude takes it when it can)"));
                    }
                    return;
                }
                for block in message.get("content").and_then(Value::as_array).into_iter().flatten() {
                    if block.get("type").and_then(Value::as_str) == Some("tool_result") && block.get("is_error").and_then(Value::as_bool) == Some(true) {
                        let text = text_of(block.get("content").unwrap_or(&Value::Null));
                        say(&format!("  ✗ {}", one_line(text.lines().next().unwrap_or(""), 200)));
                    }
                }
            }
            ("assistant", _) => {
                for block in m.pointer("/message/content").and_then(Value::as_array).into_iter().flatten() {
                    match block.get("type").and_then(Value::as_str) {
                        Some("text") => {
                            let text = block.get("text").and_then(Value::as_str).unwrap_or("").trim();
                            if !text.is_empty() {
                                say(&format!("\n● {text}"));
                            }
                        }
                        Some("tool_use") => {
                            let tool = block.get("name").and_then(Value::as_str).unwrap_or("tool");
                            say(&format!("  ⎿ {}", describe(tool, block.get("input").unwrap_or(&Value::Null))));
                        }
                        _ => {}
                    }
                }
            }
            ("result", _) => self.result(&m),
            ("control_request", _) => self.request(&m),
            ("control_response", _) => {
                let r = m.get("response").cloned().unwrap_or(Value::Null);
                let id = r.get("request_id").and_then(Value::as_str).unwrap_or("");
                let Some(what) = self.requests.remove(id) else { return };
                if r.get("subtype").and_then(Value::as_str) == Some("error") {
                    let error = r.get("error").and_then(Value::as_str).unwrap_or("refused");
                    say(&format!("  ✗ {what}: {}", one_line(error, 200)));
                    self.note("Refused", json!({"what": what, "error": one_line(error, 200)}));
                    return;
                }
                let answer = r.get("response").cloned().unwrap_or(Value::Null);
                match what {
                    "model" => {
                        if let Some(model) = answer.get("model").and_then(Value::as_str) {
                            say(&format!("  model: {model}"));
                            self.note("Model", json!({"model": model}));
                        }
                    }
                    "mode" => {
                        if let Some(mode) = answer.get("mode").and_then(Value::as_str) {
                            self.mode_is(mode);
                        }
                    }
                    _ => {}
                }
            }
            ("control_cancel_request", _) => {
                let id = m.get("request_id").and_then(Value::as_str).unwrap_or("");
                let before = self.pending.len();
                self.pending.retain(|a| a.request_id != id);
                if self.pending.len() != before {
                    say("> (Claude took the question back)");
                    self.note("Answered", json!({"label": "withdrawn"}));
                    self.show_ask();
                }
            }
            _ => {}
        }
    }

    fn mode_is(&mut self, mode: &str) {
        if self.mode.as_deref() != Some(mode) {
            say(&format!("  permission mode: {}", crate::control::mode_name(mode)));
            self.mode = Some(mode.to_string());
        }
        self.note("Mode", json!({"mode": mode}));
    }

    fn result(&mut self, m: &Value) {
        let failed = m.get("is_error").and_then(Value::as_bool).unwrap_or(false) || m.get("subtype").and_then(Value::as_str).map_or(false, |s| s != "success");
        let text = m.get("result").and_then(Value::as_str).map(str::to_string);
        let cost = m.get("total_cost_usd").and_then(Value::as_f64);
        let turns = m.get("num_turns").and_then(Value::as_u64);
        let spent = match (turns, cost) {
            (Some(n), Some(c)) => format!(" · {n} step{} · ${c:.4} so far", if n == 1 { "" } else { "s" }),
            (None, Some(c)) => format!(" · ${c:.4} so far"),
            _ => String::new(),
        };
        let interrupted = failed && self.interrupting;
        if interrupted {
            say(&format!("■ stopped{spent}"));
            self.note("Result", json!({"result": null, "is_error": false, "interrupted": true, "cost_usd": cost}));
        } else if failed {
            let errors: Vec<String> = m.get("errors").and_then(Value::as_array).into_iter().flatten().filter_map(Value::as_str).map(str::to_string).collect();
            let error = text.clone().filter(|t| !t.trim().is_empty()).or_else(|| (!errors.is_empty()).then(|| errors.join("; "))).unwrap_or_else(|| {
                m.get("subtype").and_then(Value::as_str).unwrap_or("the turn failed").replace('_', " ")
            });
            say(&format!("■ error: {}{spent}", one_line(&error, 300)));
            self.note("Result", json!({"result": text, "is_error": true, "error": one_line(&error, 300), "cost_usd": cost}));
        } else {
            say(&format!("■ done{spent}"));
            self.note("Result", json!({"result": text, "is_error": false, "cost_usd": cost, "turns": turns}));
        }
        if !self.pending.is_empty() {
            say("> (the open question ended with the turn)");
        }
        self.busy = false;
        self.interrupting = false;
        self.started.clear();
        self.pending.clear();
    }

    /// A request from Claude. The only one clb answers is a permission prompt.
    fn request(&mut self, m: &Value) {
        let id = m.get("request_id").and_then(Value::as_str).unwrap_or("").to_string();
        let r = m.get("request").cloned().unwrap_or(Value::Null);
        if r.get("subtype").and_then(Value::as_str) != Some("can_use_tool") {
            let what = r.get("subtype").and_then(Value::as_str).unwrap_or("?").to_string();
            self.write(&json!({"type": "control_response", "response": {"subtype": "error", "request_id": id, "error": format!("clb does not handle {what}")}}));
            return;
        }
        let tool = r.get("tool_name").and_then(Value::as_str).unwrap_or("tool").to_string();
        let input = r.get("input").cloned().unwrap_or_else(|| json!({}));
        if tool == "AskUserQuestion" {
            // There is no dialog to answer a question in; Claude is told to decide itself.
            say("  (Claude wanted to ask a question; this session has no dialog for it, so Claude decides itself)");
            self.respond(
                &id,
                json!({"behavior": "deny", "message": "This session runs headless: nobody can answer a question here. Make the choice yourself, say which one you made and why in your reply, and go on."}),
            );
            return;
        }
        let suggestions = r.get("permission_suggestions").cloned().unwrap_or(Value::Null);
        let mut choices = vec![("Yes".to_string(), Answer::Allow)];
        if suggestions.as_array().map_or(false, |s| !s.is_empty()) {
            choices.push((suggestion_label(&suggestions), Answer::AllowAlways));
        }
        choices.push(("No, and tell Claude what to do differently (esc)".to_string(), Answer::Deny));
        self.pending.push_back(Ask { request_id: id, tool, input, suggestions, choices });
        if self.pending.len() == 1 {
            self.show_ask();
        }
    }

    /// Draw the first waiting permission prompt the way Claude draws one, and report it.
    fn show_ask(&self) {
        let Some(ask) = self.pending.front() else { return };
        let mut lines = vec![String::new(), format!(" {}", ask.tool)];
        for key in ["command", "file_path", "url", "pattern", "query", "description"] {
            if let Some(v) = ask.input.get(key).and_then(Value::as_str) {
                lines.push(format!("   {}", one_line(v, 300)));
            }
        }
        lines.push(" Do you want to proceed?".to_string());
        for (i, (label, _)) in ask.choices.iter().enumerate() {
            lines.push(format!(" {} {}. {label}", if i == 0 { "❯" } else { " " }, i + 1));
        }
        lines.push(String::new());
        lines.push(" Esc to cancel".to_string());
        say(&lines.join("\n"));
        let labels: Vec<&str> = ask.choices.iter().map(|(l, _)| l.as_str()).collect();
        self.note("Ask", json!({"tool": ask.tool, "summary": describe(&ask.tool, &ask.input), "choices": labels}));
    }

    /// Answer the open permission prompt with its choice `key` (1 is the first).
    fn choose(&mut self, key: usize) {
        let Some(ask) = self.pending.front() else {
            say("  (no question is open)");
            return;
        };
        let Some((label, answer)) = key.checked_sub(1).and_then(|i| ask.choices.get(i)).cloned() else {
            say(&format!("  ✗ the question has no choice {key}"));
            return;
        };
        let ask = self.pending.pop_front().expect("there is one");
        let response = match answer {
            Answer::Allow => json!({"behavior": "allow", "updatedInput": ask.input}),
            Answer::AllowAlways => json!({"behavior": "allow", "updatedInput": ask.input, "updatedPermissions": ask.suggestions}),
            // As Esc in Claude's own dialog: the tool is refused and the turn stops there.
            Answer::Deny => {
                self.interrupting = true;
                json!({"behavior": "deny", "message": "The user said no to this. Stop here and wait for what they want instead.", "interrupt": true})
            }
        };
        self.respond(&ask.request_id, response);
        // (A line that starts with `>` under a dialog tells every reader of the screen that the
        // dialog is over, as Claude's input box does: see `dialog::looks_open`.)
        say(&format!("> {label}"));
        self.note("Answered", json!({"label": label, "key": key}));
        self.show_ask();
    }

    /// Stop the running turn. A permission prompt that waits is refused first.
    fn interrupt(&mut self) {
        if !self.busy {
            return;
        }
        let asked = !self.pending.is_empty();
        while let Some(ask) = self.pending.pop_front() {
            self.respond(&ask.request_id, json!({"behavior": "deny", "message": "The user stopped the turn."}));
            self.note("Answered", json!({"label": "stopped"}));
        }
        if asked {
            say("> (refused: the turn is being stopped)");
        }
        self.interrupting = true;
        self.last_interrupt = Some(Instant::now());
        self.control("interrupt", json!({"subtype": "interrupt"}));
        say("  (stopping…)");
    }

    fn handle(&mut self, request: &Value) {
        if let Some(parts) = request.get("prompt").and_then(Value::as_array) {
            self.prompt(parts);
        } else if let Some(key) = request.get("choose").and_then(Value::as_u64) {
            self.choose(key as usize);
        } else if request.get("interrupt").is_some() {
            self.interrupt();
        } else if let Some(mode) = request.get("mode").and_then(Value::as_str) {
            self.control("mode", json!({"subtype": "set_permission_mode", "mode": mode}));
        } else if let Some(model) = request.get("model").and_then(Value::as_str) {
            self.control("model", json!({"subtype": "set_model", "model": model}));
        }
    }

    fn read_inbox(&mut self) {
        let Ok(entries) = std::fs::read_dir(inbox(&self.dir)) else { return };
        let mut files: Vec<PathBuf> = entries.flatten().map(|e| e.path()).filter(|p| p.extension().map_or(false, |x| x == "json")).collect();
        files.sort();
        for path in files {
            let text = std::fs::read_to_string(&path).unwrap_or_default();
            let _ = std::fs::remove_file(&path);
            if let Ok(request) = serde_json::from_str::<Value>(&text) {
                self.handle(&request);
            }
        }
    }

    /// A line typed into the pane: a choice's number while a question is open, Esc (and Enter)
    /// to refuse it or to stop the turn, anything else a prompt.
    fn typed(&mut self, line: &str) {
        let line = line.trim_end_matches(['\r', '\n']);
        let plain = line.trim();
        if !self.pending.is_empty() {
            if let Ok(key) = plain.parse::<usize>() {
                self.choose(key);
            } else if plain == "\u{1b}" {
                let last = self.pending.front().map_or(1, |a| a.choices.len());
                self.choose(last);
            } else if !plain.is_empty() {
                say("  (a question is open: answer it with the number of a choice)");
            }
            return;
        }
        if plain == "\u{1b}" {
            self.interrupt();
        } else if !plain.is_empty() {
            self.prompt(&[json!({"text": crate::input::sanitize(line)})]);
        }
    }
}

/// `clb headless --dir <session folder> -- <claude and its flags>`: run a headless session.
/// Returns the exit code of the pane (claude's own, when it ended by itself).
pub fn run(dir: &Path, argv: &[String]) -> i32 {
    let Some((bin, args)) = argv.split_first() else {
        eprintln!("clb headless: which claude? (clb headless --dir <folder> -- claude …)");
        return 2;
    };
    let home = dir.parent().and_then(Path::parent).map(Path::to_path_buf).unwrap_or_default();
    let spawned = Command::new(bin)
        .args(args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::inherit())
        // Its own process group: Ctrl+C in the pane reaches the runner, which decides what it means.
        .process_group(0)
        .spawn();
    let mut child = match spawned {
        Ok(child) => child,
        Err(e) => {
            say(&format!("clb: cannot start {bin}: {e}"));
            let _ = journal::append(dir, SRC, "Exit", json!({"code": 127}));
            return 127;
        }
    };
    let pid = child.id() as i32;
    let stdout = child.stdout.take().expect("piped");
    let (tx, rx) = mpsc::channel::<Input>();
    {
        let tx = tx.clone();
        std::thread::spawn(move || {
            for line in std::io::BufReader::new(stdout).lines() {
                let Ok(line) = line else { break };
                if tx.send(Input::Line(line)).is_err() {
                    return;
                }
            }
            let _ = tx.send(Input::Closed);
        });
    }
    if unsafe { libc::isatty(0) } == 1 {
        std::thread::spawn(move || {
            let stdin = std::io::stdin();
            for line in stdin.lock().lines() {
                let Ok(line) = line else { break };
                if tx.send(Input::Typed(line)).is_err() {
                    return;
                }
            }
        });
    }
    let interrupt = Arc::new(AtomicBool::new(false));
    let stop = Arc::new(AtomicBool::new(false));
    let _ = signal_hook::flag::register(libc::SIGINT, Arc::clone(&interrupt));
    for signal in [libc::SIGTERM, libc::SIGHUP] {
        let _ = signal_hook::flag::register(signal, Arc::clone(&stop));
    }

    let mut r = Runner {
        dir: dir.to_path_buf(),
        home,
        stdin: child.stdin.take(),
        busy: false,
        sent: VecDeque::new(),
        started: String::new(),
        replayed: false,
        pending: VecDeque::new(),
        requests: HashMap::new(),
        next_request: 0,
        interrupting: false,
        last_interrupt: None,
        reported: Default::default(),
        mode: None,
    };
    say("clb · headless Claude (claude -p): prompts come from clb; a line typed here is sent too");
    r.note("Ready", json!({"pid": pid}));
    let mut ended_by_itself = false;
    loop {
        match rx.recv_timeout(Duration::from_millis(150)) {
            Ok(Input::Line(line)) => r.line(&line),
            Ok(Input::Typed(line)) => r.typed(&line),
            Ok(Input::Closed) | Err(mpsc::RecvTimeoutError::Disconnected) => {
                ended_by_itself = true;
                break;
            }
            Err(mpsc::RecvTimeoutError::Timeout) => {}
        }
        r.read_inbox();
        if interrupt.swap(false, Ordering::SeqCst) {
            // Ctrl+C: the first one stops a running turn, as in Claude itself; another one (or one
            // while nothing runs) ends the session.
            let recent = r.last_interrupt.map_or(false, |at| at.elapsed() < Duration::from_secs(3));
            if r.busy && !recent {
                r.interrupt();
            } else {
                break;
            }
        }
        if stop.load(Ordering::SeqCst) {
            break;
        }
    }
    if !ended_by_itself {
        // Asked to end: Claude leaves by itself when its input closes (and can save); a turn that
        // still runs is not waited for.
        let busy = r.busy;
        r.stdin = None;
        let deadline = Instant::now() + Duration::from_millis(if busy { 300 } else { 3000 });
        while Instant::now() < deadline && matches!(child.try_wait(), Ok(None)) {
            std::thread::sleep(Duration::from_millis(50));
        }
        if matches!(child.try_wait(), Ok(None)) {
            unsafe { libc::kill(pid, libc::SIGTERM) };
            let deadline = Instant::now() + Duration::from_secs(2);
            while Instant::now() < deadline && matches!(child.try_wait(), Ok(None)) {
                std::thread::sleep(Duration::from_millis(50));
            }
            if matches!(child.try_wait(), Ok(None)) {
                unsafe { libc::kill(pid, libc::SIGKILL) };
            }
        }
    }
    let status = child.wait().ok();
    let code = status.and_then(|s| s.code()).unwrap_or(1);
    r.note("Exit", json!({"code": code, "asked": !ended_by_itself, "at": now_ms()}));
    if ended_by_itself {
        say(&format!("■ claude ended (exit code {code})"));
        code
    } else {
        0
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn base64_as_the_api_reads_it() {
        assert_eq!(base64(b""), "");
        assert_eq!(base64(b"f"), "Zg==");
        assert_eq!(base64(b"fo"), "Zm8=");
        assert_eq!(base64(b"foo"), "Zm9v");
        assert_eq!(base64(b"foobar"), "Zm9vYmFy");
        assert_eq!(base64(&[0xff, 0xfe, 0x00]), "//4A");
    }

    #[test]
    fn a_message_with_a_picture_becomes_blocks() {
        let dir = tempfile::tempdir().unwrap();
        let png = dir.path().join("a b.png");
        std::fs::write(&png, b"\x89PNG").unwrap();
        let (plain, shown) = content(&[json!({"text": "hi"})]).unwrap();
        assert_eq!((plain, shown.as_str()), (json!("hi"), "hi"));
        let (blocks, shown) = content(&[json!({"text": "look "}), json!({"image": png.display().to_string()})]).unwrap();
        assert_eq!(shown, "look [Image #1]");
        assert_eq!(blocks[1]["source"]["media_type"], "image/png");
        assert_eq!(blocks[1]["source"]["data"], "iVBORw==");
        assert!(content(&[json!({"image": dir.path().join("x.txt").display().to_string()})]).is_err());
    }

    #[test]
    fn the_modes_go_round() {
        assert_eq!(next_mode(None), "acceptEdits", "unknown: as from manual mode");
        assert_eq!(next_mode(Some("manual mode")), "acceptEdits");
        assert_eq!(next_mode(Some("plan mode")), "auto");
        assert_eq!(next_mode(Some("auto mode")), "default");
    }

    #[test]
    fn the_dont_ask_again_choice_says_what_it_allows() {
        let rules = json!([{"type": "addRules", "rules": [{"toolName": "Bash", "ruleContent": "npm test"}], "behavior": "allow"}]);
        assert_eq!(suggestion_label(&rules), "Yes, and don't ask again: Bash(npm test)");
        assert_eq!(suggestion_label(&json!([{"type": "setMode", "mode": "acceptEdits"}])), "Yes, and don't ask again: accept edits for this session");
        assert_eq!(suggestion_label(&json!([{"type": "other"}])), "Yes, and don't ask again for this");
    }

    #[test]
    fn requests_are_taken_in_order() {
        let dir = tempfile::tempdir().unwrap();
        for n in 0..5 {
            post(dir.path(), json!({"n": n})).unwrap();
        }
        let mut files: Vec<PathBuf> = std::fs::read_dir(inbox(dir.path())).unwrap().flatten().map(|e| e.path()).collect();
        files.sort();
        let order: Vec<i64> = files.iter().map(|f| serde_json::from_str::<Value>(&std::fs::read_to_string(f).unwrap()).unwrap()["n"].as_i64().unwrap()).collect();
        assert_eq!(order, [0, 1, 2, 3, 4]);
    }
}
