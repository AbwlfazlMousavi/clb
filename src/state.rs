//! What clb knows about a session, worked out from its event file and its tmux pane.
//! Nothing here is stored: the view is rebuilt from the events every time.

use crate::journal::Event;
use crate::tmux::PaneInfo;
use crate::util::one_line;
use serde::{Deserialize, Serialize};
use serde_json::Value;

/// Written once when a session is launched.
#[derive(Serialize, Deserialize, Clone, Debug, Default)]
pub struct SessionMeta {
    pub id: String,
    pub account: String,
    pub config_dir: String,
    pub cwd: String,
    pub name: String,
    pub argv: Vec<String>,
    /// Epoch seconds.
    pub created_at: u64,
    /// `local` or `telegram`.
    pub origin: String,
    /// Claude runs headless (`claude -p` in its streaming mode) under clb's runner, not as an
    /// interactive window (see `headless`).
    #[serde(default)]
    pub headless: bool,
}

impl SessionMeta {
    pub fn is_codex(&self) -> bool {
        self.argv.iter().take_while(|a| !a.starts_with("CLB_SESSION=")).any(|a| a.starts_with("CODEX_HOME="))
    }

    pub fn tmux_name(&self) -> String {
        format!("clb-{}", self.id)
    }
    /// `k3f9 · name · account`, the label used in every list and message.
    pub fn tag(&self) -> String {
        format!("{} · {} · {}", self.id, self.name, self.account)
    }
}

#[derive(Clone, Debug, PartialEq, Default)]
pub enum Status {
    /// Launched; the CLI has not reported a session yet.
    #[default]
    Starting,
    /// Still not started after a few seconds: most likely the folder-trust question.
    NeedsAttention,
    Idle,
    /// A live terminal without turn events.
    Running,
    Busy,
    /// The turn is over, but work it started keeps running in the background: shell commands,
    /// agents. The text says what (`shell response`, `2 background tasks`). Claude goes on by
    /// itself when it comes back; a prompt can be typed meanwhile.
    Background(String),
    /// A dialog is open (permission, question, …) and waits for an answer.
    Waiting(String),
    Error(String),
    /// The CLI process is gone.
    Exited,
}

impl Status {
    pub fn label(&self) -> String {
        match self {
            Status::Starting => "starting".into(),
            Status::NeedsAttention => "needs attention".into(),
            Status::Running => "running".into(),
            Status::Idle => "idle".into(),
            Status::Busy => "busy".into(),
            Status::Background(what) => format!("waiting for {what}"),
            Status::Waiting(kind) => format!("waiting: {kind}"),
            Status::Error(e) => format!("error: {e}"),
            Status::Exited => "ended".into(),
        }
    }
    pub fn is_waiting(&self) -> bool {
        matches!(self, Status::Waiting(_))
    }
    /// A dialog may be on screen, so free text must not be typed.
    pub fn blocks_text(&self) -> bool {
        matches!(self, Status::Waiting(_) | Status::Starting | Status::NeedsAttention)
    }
}

/// How long a new session may stay in `Starting` before it is flagged.
pub const START_GRACE_SECS: u64 = 8;

/// The running result of reading a session's events in order.
#[derive(Clone, Debug, Default)]
pub struct Fold {
    pub status: Status,
    /// What Claude's own status line last showed (see `screen::seen`): that it is working, also
    /// when no hook said so, and what runs in the background.
    pub seen_working: bool,
    pub background: String,
    pub claude_ids: Vec<String>,
    pub last_prompt: Option<String>,
    pub last_result: Option<String>,
    /// Epoch milliseconds of the last result.
    pub last_result_ts: u64,
    /// What an open dialog is about.
    pub pending: Option<String>,
    /// Goes up every time a dialog opens or a turn ends. Telegram buttons carry it, so a button
    /// shown for an earlier dialog cannot answer a later one.
    pub dialog_seq: u64,
    pub last_ts: u64,
    pub closed: bool,
    /// The model the session runs on, and the permission mode it was last known to be in (by the
    /// name the screen uses: `auto mode`, `plan mode`, …).
    pub model: Option<String>,
    pub permission_mode: Option<String>,
    /// The name Claude itself gave the session (read from its terminal title).
    pub title: Option<String>,
    /// The name the user gave it through clb.
    pub given: Option<String>,
    /// Whether Claude was told the given name too (`--name`, or its own `/rename`).
    given_synced: bool,
    /// A headless session: its runner reports the state (`src: "run"`), the hooks only add facts.
    pub headless: bool,
    /// This session was moved here from another account and Claude's question about it is not
    /// settled yet (see `transfer`).
    pub moved: Option<PendingMove>,
}

/// A move to this session's account that is not settled yet: clb copied the conversation into
/// the account's folder, and Claude asks whether to go on with it there.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct PendingMove {
    /// The Claude conversation that was copied.
    pub conversation: String,
    /// The account it came from, and that account's config folder (as in `SessionMeta`).
    pub from: String,
    pub from_config_dir: String,
    /// What clb made in this account's folder: the conversation's file, the folder of the same
    /// name beside it, its file history.
    pub copied: Vec<String>,
}

fn tool_summary(payload: &Value) -> String {
    let tool = payload.get("tool_name").and_then(Value::as_str).unwrap_or("tool");
    let input = payload.get("tool_input");
    let detail = ["command", "file_path", "url", "pattern", "description"]
        .iter()
        .find_map(|k| input.and_then(|i| i.get(*k)).and_then(Value::as_str));
    match detail {
        Some(d) => format!("{tool}: {}", one_line(d, 160)),
        None => tool.to_string(),
    }
}

fn question_summary(payload: &Value) -> String {
    payload
        .pointer("/tool_input/questions/0/question")
        .and_then(Value::as_str)
        .map(|q| one_line(q, 200))
        .unwrap_or_else(|| "a question".to_string())
}

impl Fold {
    /// The fold a session's events start from.
    pub fn for_meta(meta: &SessionMeta) -> Fold {
        Fold { headless: meta.headless, ..Fold::default() }
    }

    fn add_claude_id(&mut self, id: Option<&str>) {
        if let Some(id) = id {
            if !self.claude_ids.iter().any(|known| known == id) {
                self.claude_ids.push(id.to_string());
            }
        }
    }

    pub fn apply(&mut self, e: &Event) {
        self.last_ts = e.ts;
        if e.src == "hook" {
            if let Some(mode) = e.str("permission_mode") {
                self.permission_mode = Some(crate::control::mode_name(mode));
            }
            // At the start, and after a change inside the session (/model).
            if let Some(model) = e.str("to_model").or_else(|| e.str("model")) {
                self.model = Some(model.to_string());
            }
        }
        // In a headless session the runner knows the state: no hook reports an interrupt or a
        // refused tool there, and the CLI's own list of sessions does not show its state. The
        // hooks still tell which conversation it is and when it ends.
        if self.headless && (e.src == "hook" || (e.src == "clb" && e.event == "Probe")) {
            match e.event.as_str() {
                "SessionStart" if e.src == "hook" => self.add_claude_id(e.str("session_id")),
                "SessionEnd" => self.closed = true,
                _ => {}
            }
            return;
        }
        match (e.src.as_str(), e.event.as_str()) {
            // ---- What a headless session's runner reports (`headless::run`).
            ("run", "Ready") => {
                if self.status == Status::Starting {
                    self.status = Status::Idle;
                    self.dialog_seq += 1;
                }
            }
            ("run", "Init") => {
                self.add_claude_id(e.str("session_id"));
                if let Some(model) = e.str("model") {
                    self.model = Some(model.to_string());
                }
                if let Some(mode) = e.str("permission_mode") {
                    self.permission_mode = Some(crate::control::mode_name(mode));
                }
            }
            ("run", "Prompt") => {
                self.status = Status::Busy;
                self.pending = None;
                self.last_prompt = e.str("prompt").map(str::to_string);
            }
            ("run", "Ask") => {
                self.status = Status::Waiting("permission".into());
                self.pending = e.str("summary").map(str::to_string);
                self.dialog_seq += 1;
            }
            ("run", "Answered") => {
                if self.status.is_waiting() {
                    self.status = Status::Busy;
                }
                self.pending = None;
                self.dialog_seq += 1;
            }
            ("run", "Result") => {
                let failed = e.payload.get("is_error").and_then(Value::as_bool).unwrap_or(false);
                self.status = if failed { Status::Error(one_line(e.str("error").unwrap_or("the turn failed"), 200)) } else { Status::Idle };
                self.pending = None;
                self.dialog_seq += 1;
                if let Some(text) = e.str("result").filter(|t| !t.is_empty()) {
                    self.last_result = Some(text.to_string());
                    self.last_result_ts = e.ts;
                }
            }
            ("run", "Mode") => {
                if let Some(mode) = e.str("mode") {
                    self.permission_mode = Some(crate::control::mode_name(mode));
                }
            }
            ("run", "Model") => {
                if let Some(model) = e.str("model") {
                    self.model = Some(model.to_string());
                }
            }
            // ---- What the hooks of an interactive session report.
            ("hook", "SessionStart") => {
                self.add_claude_id(e.str("session_id"));
                self.status = Status::Idle;
                self.pending = None;
                self.dialog_seq += 1;
            }
            ("hook", "UserPromptSubmit") => {
                self.seen_working = false;
                self.status = Status::Busy;
                self.pending = None;
                self.last_prompt = e.str("prompt").map(str::to_string);
            }
            // The CLI reports a question both as a tool about to run and as a permission request.
            ("hook", "PermissionRequest") if e.str("tool_name") == Some("AskUserQuestion") => {
                if self.status != Status::Waiting("question".into()) {
                    self.status = Status::Waiting("question".into());
                    self.pending = Some(question_summary(&e.payload));
                    self.dialog_seq += 1;
                }
            }
            ("hook", "PermissionRequest") => {
                self.status = Status::Waiting("permission".into());
                self.pending = Some(tool_summary(&e.payload));
                self.dialog_seq += 1;
            }
            ("hook", "PreToolUse") if e.str("tool_name") == Some("AskUserQuestion") => {
                self.status = Status::Waiting("question".into());
                self.pending = Some(question_summary(&e.payload));
                self.dialog_seq += 1;
            }
            ("hook", "PostToolUse" | "PostToolUseFailure" | "PermissionDenied") => {
                // A tool went through (or was refused): the dialog, if there was one, is answered.
                if self.status.is_waiting() {
                    self.status = Status::Busy;
                    self.pending = None;
                    self.dialog_seq += 1;
                }
            }
            ("hook", "Stop") => {
                self.seen_working = false;
                self.status = Status::Idle;
                self.pending = None;
                self.dialog_seq += 1;
                if let Some(text) = e.str("last_assistant_message") {
                    self.last_result = Some(text.to_string());
                    self.last_result_ts = e.ts;
                }
            }
            ("hook", "StopFailure") => {
                self.status = Status::Error(e.str("error").unwrap_or("the turn failed").to_string());
                self.pending = None;
                self.dialog_seq += 1;
            }
            ("hook", "Notification") => match e.str("notification_type") {
                Some("idle_prompt") if self.status == Status::Busy => {
                    self.status = Status::Idle;
                    self.dialog_seq += 1;
                }
                Some("permission_prompt") if self.status == Status::Busy => {
                    self.status = Status::Waiting("permission".into());
                    self.dialog_seq += 1;
                }
                Some("elicitation_dialog" | "elicitation_url_dialog") => {
                    self.status = Status::Waiting("dialog".into());
                    self.pending = e.str("message").map(|m| one_line(m, 200));
                    self.dialog_seq += 1;
                }
                _ => {}
            },
            ("hook", "SessionEnd") => {
                self.closed = true;
            }
            // Esc was pressed through clb: an interrupt fires no hook, so record it here.
            // (A headless session's runner says when the turn really stopped: `run` `Result`.)
            ("clb", "Cancel") if !self.headless => self.interrupted(),
            ("clb", "Key") if e.str("key") == Some("esc") => self.interrupted(),
            // The CLI's own session list disagreed with what the hooks said (for example the turn
            // was interrupted from the keyboard, or a picker is open).
            ("clb", "Probe") => match e.str("status") {
                Some("idle") if self.status == Status::Busy || self.status.is_waiting() => {
                    self.status = Status::Idle;
                    self.pending = None;
                    self.dialog_seq += 1;
                }
                Some("busy") if self.status.is_waiting() => {
                    self.status = Status::Busy;
                    self.pending = None;
                    self.dialog_seq += 1;
                }
                Some("waiting") if matches!(self.status, Status::Busy | Status::Idle) => {
                    let kind = e.str("waiting_for").filter(|s| !s.is_empty()).unwrap_or("dialog");
                    self.status = Status::Waiting(kind.to_string());
                    self.dialog_seq += 1;
                }
                _ => {}
            },
            ("clb", "Closed") => {
                self.closed = true;
            }
            // What Claude's status line showed, read by clb while the hooks said "idle".
            ("clb", "Seen") => {
                let working = e.payload.get("working").and_then(serde_json::Value::as_bool).unwrap_or(false);
                self.background = e.str("background").unwrap_or("").to_string();
                if self.status == Status::Busy && !working {
                    // Claude is not working any more and no hook said the turn ended (it was
                    // interrupted at the keyboard, for instance).
                    self.status = Status::Idle;
                    self.pending = None;
                    self.seen_working = false;
                    self.dialog_seq += 1;
                } else if self.seen_working != working {
                    self.seen_working = working;
                    self.dialog_seq += 1;
                }
            }
            // Moved here from another account: the copy clb made waits for Claude's question.
            ("clb", "Moved") => {
                let copied: Vec<String> = e
                    .payload
                    .get("copied")
                    .and_then(Value::as_array)
                    .map(|list| list.iter().filter_map(Value::as_str).map(str::to_string).collect())
                    .unwrap_or_default();
                self.moved = (!copied.is_empty()).then(|| PendingMove {
                    conversation: e.str("conversation").unwrap_or("").to_string(),
                    from: e.str("from").unwrap_or("").to_string(),
                    from_config_dir: e.str("from_config_dir").unwrap_or("").to_string(),
                    copied,
                });
            }
            ("clb", "MoveSettled") => self.moved = None,
            // The permission mode was changed through clb (Shift+Tab), and this is what the screen said.
            ("clb", "Mode") => {
                if let Some(mode) = e.str("mode") {
                    self.permission_mode = Some(mode.to_string());
                }
            }
            // The user named the session (an empty name goes back to the automatic one).
            ("clb", "Name") => {
                self.given = e.str("name").map(str::trim).filter(|n| !n.is_empty()).map(str::to_string);
                self.given_synced = e.payload.get("synced").and_then(Value::as_bool).unwrap_or(false);
            }
            // Claude's own name for the session changed (a headless session's runner reports it too).
            ("clb" | "run", "Title") => {
                let title = e.str("title").map(str::to_string);
                // Claude knew the given name and now shows another one: it was renamed inside
                // Claude (its /rename), so that newer name is the one to show.
                // (Only once Claude has shown the given name: a rename that Claude has not carried
                // out yet still shows the older title.)
                if self.given_synced && self.given.is_some() && self.title == self.given && title != self.given {
                    self.given = None;
                }
                self.title = title;
            }
            _ => {}
        }
    }

    fn interrupted(&mut self) {
        if self.status == Status::Busy || self.status.is_waiting() {
            self.status = Status::Idle;
            self.pending = None;
            self.dialog_seq += 1;
        }
    }
}

#[derive(Clone, Debug)]
pub struct SessionView {
    /// The name to show: the one the user gave, else Claude's own, else the folder's.
    pub name: String,
    /// Where that name comes from: `you`, `claude` or `folder`.
    pub named_by: &'static str,
    pub meta: SessionMeta,
    pub status: Status,
    /// The CLI process is running.
    pub alive: bool,
    pub pid: Option<i32>,
    /// A terminal is attached to the session right now.
    pub attached: bool,
    pub claude_ids: Vec<String>,
    pub last_prompt: Option<String>,
    pub last_result: Option<String>,
    pub last_result_ts: u64,
    pub pending: Option<String>,
    pub dialog_seq: u64,
    pub last_ts: u64,
    pub model: Option<String>,
    pub permission_mode: Option<String>,
}

pub fn view(meta: &SessionMeta, fold: &Fold, pane: Option<&PaneInfo>, now: u64) -> SessionView {
    let alive = pane.map_or(false, |p| !p.dead);
    let status = match pane {
        None => Status::Exited,
        Some(p) if p.dead => match p.dead_status {
            Some(code) => Status::Error(format!("{} exited with status {code}", if meta.is_codex() { "codex" } else { "claude" })),
            None => Status::Error("claude exited".to_string()),
        },
        Some(_) if meta.is_codex() => Status::Running,
        Some(_) => match &fold.status {
            Status::Starting if now > meta.created_at + START_GRACE_SECS => Status::NeedsAttention,
            // The hooks' last word was "the turn is over". Claude's status line knows more.
            Status::Idle if fold.seen_working => Status::Busy,
            Status::Idle if !fold.background.is_empty() => Status::Background(fold.background.clone()),
            other => other.clone(),
        },
    };
    let (name, named_by) = match (&fold.given, &fold.title) {
        (Some(given), _) => (given.clone(), "you"),
        (None, Some(title)) => (title.clone(), "claude"),
        (None, None) => (meta.name.clone(), "folder"),
    };
    SessionView {
        name,
        named_by,
        meta: meta.clone(),
        status,
        alive,
        pid: pane.map(|p| p.pid),
        attached: pane.map_or(false, |p| p.attached),
        claude_ids: fold.claude_ids.clone(),
        last_prompt: fold.last_prompt.clone(),
        last_result: fold.last_result.clone(),
        last_result_ts: fold.last_result_ts,
        pending: fold.pending.clone(),
        dialog_seq: fold.dialog_seq,
        last_ts: fold.last_ts,
        model: fold.model.clone(),
        permission_mode: fold.permission_mode.clone(),
    }
}

impl SessionView {
    /// `k3f9 · name · account`, the label used in every list and message.
    pub fn tag(&self) -> String {
        format!("{} · {} · {}", self.meta.id, self.name, self.meta.account)
    }

    /// The Claude conversation to continue when this session is resumed: the last one it
    /// reported, else the one it was itself resuming. (The id a brand-new session was given does
    /// not count: if Claude never reported it, that conversation was never made.)
    pub fn resume_id(&self) -> Option<String> {
        if let Some(last) = self.claude_ids.last() {
            return Some(last.clone());
        }
        let argv = &self.meta.argv;
        argv.iter()
            .position(|a| matches!(a.as_str(), "--resume" | "-r"))
            .and_then(|i| argv.get(i + 1))
            .filter(|v| !v.starts_with('-'))
            .cloned()
    }
}

pub fn derive(meta: &SessionMeta, events: &[Event], pane: Option<&PaneInfo>, now: u64) -> SessionView {
    let mut fold = Fold::for_meta(meta);
    for e in events {
        fold.apply(e);
    }
    view(meta, &fold, pane, now)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn meta() -> SessionMeta {
        SessionMeta {
            id: "k3f9".into(),
            account: "claude3".into(),
            config_dir: "/x".into(),
            cwd: "/tmp/p".into(),
            name: "p".into(),
            argv: vec![],
            created_at: 1000,
            origin: "local".into(),
            headless: false,
        }
    }
    fn ev(src: &str, event: &str, payload: Value) -> Event {
        Event { ts: 1, src: src.into(), event: event.into(), payload }
    }
    fn live() -> PaneInfo {
        PaneInfo { pid: 77, dead: false, dead_status: None, attached: false, alternate: false, history: 0, width: 80, height: 24, title: String::new() }
    }
    fn status(events: &[Event]) -> Status {
        derive(&meta(), events, Some(&live()), 1001).status
    }

    #[test]
    fn a_normal_turn() {
        let mut events = vec![ev("hook", "SessionStart", json!({"session_id": "s1"}))];
        assert_eq!(status(&events), Status::Idle);
        events.push(ev("hook", "UserPromptSubmit", json!({"prompt": "hi"})));
        assert_eq!(status(&events), Status::Busy);
        events.push(ev("hook", "Stop", json!({"last_assistant_message": "hello"})));
        let v = derive(&meta(), &events, Some(&live()), 1001);
        assert_eq!(v.status, Status::Idle);
        assert_eq!(v.last_result.as_deref(), Some("hello"));
        assert_eq!(v.last_prompt.as_deref(), Some("hi"));
        assert_eq!(v.claude_ids, ["s1"]);
        assert!(v.alive);
    }

    #[test]
    fn a_permission_prompt_opens_and_is_answered() {
        let mut events = vec![
            ev("hook", "SessionStart", json!({"session_id": "s1"})),
            ev("hook", "UserPromptSubmit", json!({"prompt": "run it"})),
            ev("hook", "PermissionRequest", json!({"tool_name": "Bash", "tool_input": {"command": "rm -rf build"}})),
        ];
        let v = derive(&meta(), &events, Some(&live()), 1001);
        assert_eq!(v.status, Status::Waiting("permission".into()));
        assert_eq!(v.pending.as_deref(), Some("Bash: rm -rf build"));
        assert!(v.status.blocks_text());
        let seq = v.dialog_seq;

        events.push(ev("hook", "PostToolUse", json!({"tool_name": "Bash"})));
        let v = derive(&meta(), &events, Some(&live()), 1001);
        assert_eq!(v.status, Status::Busy);
        assert!(v.dialog_seq > seq, "buttons shown for the old dialog are now out of date");
    }

    #[test]
    fn a_question_and_an_escape() {
        let events = vec![
            ev("hook", "SessionStart", json!({"session_id": "s1"})),
            ev("hook", "UserPromptSubmit", json!({"prompt": "x"})),
            ev("hook", "PreToolUse", json!({"tool_name": "AskUserQuestion", "tool_input": {"questions": [{"question": "Which one?"}]}})),
        ];
        let v = derive(&meta(), &events, Some(&live()), 1001);
        assert_eq!(v.status, Status::Waiting("question".into()));
        assert_eq!(v.pending.as_deref(), Some("Which one?"));

        let mut events = events;
        events.push(ev("clb", "Key", json!({"key": "esc"})));
        assert_eq!(status(&events), Status::Idle);
    }

    #[test]
    fn a_question_stays_a_question_when_the_cli_also_asks_permission_for_it() {
        let input = json!({"questions": [{"question": "Which colour?", "options": [{"label": "Red"}]}]});
        let events = vec![
            ev("hook", "SessionStart", json!({"session_id": "s1"})),
            ev("hook", "UserPromptSubmit", json!({"prompt": "x"})),
            ev("hook", "PreToolUse", json!({"tool_name": "AskUserQuestion", "tool_input": input.clone()})),
            ev("hook", "PermissionRequest", json!({"tool_name": "AskUserQuestion", "tool_input": input})),
        ];
        let v = derive(&meta(), &events, Some(&live()), 1001);
        assert_eq!(v.status, Status::Waiting("question".into()));
        assert_eq!(v.pending.as_deref(), Some("Which colour?"));
    }

    #[test]
    fn an_interrupt_fires_no_stop_so_cancel_and_probe_set_idle() {
        let base = vec![
            ev("hook", "SessionStart", json!({"session_id": "s1"})),
            ev("hook", "UserPromptSubmit", json!({"prompt": "long job"})),
        ];
        let mut cancelled = base.clone();
        cancelled.push(ev("clb", "Cancel", json!({})));
        assert_eq!(status(&cancelled), Status::Idle);

        let mut probed = base.clone();
        probed.push(ev("clb", "Probe", json!({"status": "idle"})));
        assert_eq!(status(&probed), Status::Idle);

        let mut picker = base;
        picker.push(ev("hook", "Stop", json!({})));
        picker.push(ev("clb", "Probe", json!({"status": "waiting", "waiting_for": "dialog open"})));
        assert_eq!(status(&picker), Status::Waiting("dialog open".into()));
    }

    #[test]
    fn clear_adds_a_second_claude_session_id() {
        let events = vec![
            ev("hook", "SessionStart", json!({"session_id": "s1", "source": "startup"})),
            ev("hook", "SessionStart", json!({"session_id": "s2", "source": "clear"})),
            ev("hook", "SessionStart", json!({"session_id": "s2", "source": "compact"})),
        ];
        assert_eq!(derive(&meta(), &events, Some(&live()), 1001).claude_ids, ["s1", "s2"]);
    }

    #[test]
    fn the_pane_decides_whether_the_session_is_alive() {
        let events = vec![ev("hook", "SessionStart", json!({"session_id": "s1"}))];
        let gone = derive(&meta(), &events, None, 1001);
        assert_eq!(gone.status, Status::Exited);
        assert!(!gone.alive);

        let dead = PaneInfo { pid: 77, dead: true, dead_status: Some(1), attached: false, alternate: false, history: 0, width: 80, height: 24, title: String::new() };
        let failed = derive(&meta(), &events, Some(&dead), 1001);
        assert_eq!(failed.status, Status::Error("claude exited with status 1".into()));
        assert!(!failed.alive);
    }

    #[test]
    fn a_session_that_does_not_start_is_flagged() {
        assert_eq!(derive(&meta(), &[], Some(&live()), 1003).status, Status::Starting);
        let late = derive(&meta(), &[], Some(&live()), 1000 + START_GRACE_SECS + 1);
        assert_eq!(late.status, Status::NeedsAttention);
        assert!(late.status.blocks_text(), "the trust question must not get typed text");
    }

    #[test]
    fn the_name_is_the_users_then_claudes_then_the_folders() {
        let name = |events: &[Event]| {
            let v = derive(&meta(), events, Some(&live()), 1001);
            (v.name, v.named_by)
        };
        let mut events = vec![ev("hook", "SessionStart", json!({"session_id": "s1"}))];
        assert_eq!(name(&events), ("p".to_string(), "folder"));
        // Claude picks a name once the conversation has a subject.
        events.push(ev("clb", "Title", json!({"title": "Fix the login test"})));
        assert_eq!(name(&events), ("Fix the login test".to_string(), "claude"));
        assert_eq!(derive(&meta(), &events, Some(&live()), 1001).tag(), "k3f9 · Fix the login test · claude3");
        // The user's own name wins, also when Claude later changes its mind …
        events.push(ev("clb", "Name", json!({"name": " login work ", "synced": false})));
        assert_eq!(name(&events), ("login work".to_string(), "you"));
        events.push(ev("clb", "Title", json!({"title": "Another subject"})));
        assert_eq!(name(&events), ("login work".to_string(), "you"));
        // … and an empty name goes back to Claude's.
        events.push(ev("clb", "Name", json!({"name": ""})));
        assert_eq!(name(&events), ("Another subject".to_string(), "claude"));
    }

    #[test]
    fn a_rename_inside_claude_replaces_a_name_claude_already_knew() {
        let mut events = vec![
            ev("hook", "SessionStart", json!({"session_id": "s1"})),
            // Named through clb, and Claude was told (its own /rename ran).
            ev("clb", "Name", json!({"name": "login work", "synced": true})),
            ev("clb", "Title", json!({"title": "login work"})),
        ];
        let v = derive(&meta(), &events, Some(&live()), 1001);
        assert_eq!((v.name.as_str(), v.named_by), ("login work", "you"));
        // Later the user types /rename in the session itself.
        events.push(ev("clb", "Title", json!({"title": "payments"})));
        let v = derive(&meta(), &events, Some(&live()), 1001);
        assert_eq!((v.name.as_str(), v.named_by), ("payments", "claude"));
    }

    #[test]
    fn what_to_resume() {
        let mut m = meta();
        let none = derive(&m, &[], None, 1001);
        assert_eq!(none.resume_id(), None, "a session that never started has nothing to resume");
        let events = vec![
            ev("hook", "SessionStart", json!({"session_id": "s1"})),
            ev("hook", "SessionStart", json!({"session_id": "s2", "source": "clear"})),
        ];
        assert_eq!(derive(&m, &events, None, 1001).resume_id().as_deref(), Some("s2"), "the conversation it ended with");
        // Started as a resume that failed before Claude reported anything.
        m.argv = vec!["claude".into(), "--settings".into(), "x".into(), "--resume".into(), "abc-123".into()];
        assert_eq!(derive(&m, &[], None, 1001).resume_id().as_deref(), Some("abc-123"));
        m.argv = vec!["claude".into(), "--resume".into(), "--model".into(), "opus".into()];
        assert_eq!(derive(&m, &[], None, 1001).resume_id(), None, "--resume with no id is Claude's own list");
        m.argv = vec!["claude".into(), "--session-id".into(), "new-id".into()];
        assert_eq!(derive(&m, &[], None, 1001).resume_id(), None, "a new session that never started made no conversation");
    }

    #[test]
    fn the_model_and_the_mode_a_session_reports() {
        let mut events = vec![ev("hook", "SessionStart", json!({"session_id": "s1", "model": "claude-opus-5-5"}))];
        let v = derive(&meta(), &events, Some(&live()), 1001);
        assert_eq!((v.model.as_deref(), v.permission_mode.as_deref()), (Some("claude-opus-5-5"), None));
        events.push(ev("hook", "UserPromptSubmit", json!({"prompt": "x", "permission_mode": "auto"})));
        events.push(ev("hook", "PostModelSwitch", json!({"from_model": "claude-opus-5-5", "to_model": "claude-sonnet-5-5", "requested_model": "sonnet"})));
        events.push(ev("hook", "Stop", json!({"permission_mode": "plan"})));
        let v = derive(&meta(), &events, Some(&live()), 1001);
        assert_eq!((v.model.as_deref(), v.permission_mode.as_deref()), (Some("claude-sonnet-5-5"), Some("plan mode")));
        // Changed through clb afterwards: that is the newer knowledge.
        events.push(ev("clb", "Mode", json!({"mode": "auto mode"})));
        assert_eq!(derive(&meta(), &events, Some(&live()), 1001).permission_mode.as_deref(), Some("auto mode"));
    }

    #[test]
    fn a_failed_turn_is_an_error() {
        let events = vec![
            ev("hook", "SessionStart", json!({"session_id": "s1"})),
            ev("hook", "UserPromptSubmit", json!({"prompt": "x"})),
            ev("hook", "StopFailure", json!({"error": "rate_limit"})),
        ];
        assert_eq!(status(&events), Status::Error("rate_limit".into()));
    }

    #[test]
    fn a_headless_session_follows_its_runner_not_the_hooks() {
        let mut m = meta();
        m.headless = true;
        let at = |events: &[Event]| derive(&m, events, Some(&live()), 1001);
        let mut events = vec![ev("hook", "SessionStart", json!({"session_id": "s1"}))];
        assert_eq!(at(&events).status, Status::Starting, "only the runner says it takes prompts");
        assert_eq!(at(&events).claude_ids, ["s1"], "the hook still says which conversation it is");
        events.push(ev("run", "Ready", json!({})));
        assert_eq!(at(&events).status, Status::Idle);

        events.push(ev("run", "Prompt", json!({"prompt": "run it"})));
        events.push(ev("run", "Init", json!({"session_id": "s1", "model": "claude-haiku-5-5", "permission_mode": "default"})));
        // A hook that comes late cannot turn the state back.
        events.push(ev("hook", "Stop", json!({"last_assistant_message": "late"})));
        let v = at(&events);
        assert_eq!((v.status.clone(), v.last_prompt.as_deref()), (Status::Busy, Some("run it")));
        assert_eq!((v.model.as_deref(), v.permission_mode.as_deref()), (Some("claude-haiku-5-5"), Some("manual mode")));

        events.push(ev("run", "Ask", json!({"summary": "Bash: rm -rf build", "choices": ["Yes", "No (esc)"]})));
        let v = at(&events);
        assert_eq!((v.status.clone(), v.pending.as_deref()), (Status::Waiting("permission".into()), Some("Bash: rm -rf build")));
        let seq = v.dialog_seq;
        events.push(ev("run", "Answered", json!({"label": "Yes"})));
        let v = at(&events);
        assert_eq!(v.status, Status::Busy);
        assert!(v.dialog_seq > seq);

        events.push(ev("run", "Result", json!({"result": "done", "is_error": false})));
        assert_eq!((at(&events).status, at(&events).last_result.as_deref()), (Status::Idle, Some("done")));
        // An interrupted turn is no error; a failed one is.
        events.push(ev("run", "Prompt", json!({"prompt": "again"})));
        events.push(ev("run", "Result", json!({"result": null, "is_error": false, "interrupted": true})));
        assert_eq!((at(&events).status, at(&events).last_result.as_deref()), (Status::Idle, Some("done")));
        events.push(ev("run", "Prompt", json!({"prompt": "pay"})));
        events.push(ev("run", "Result", json!({"result": "Credit balance is too low", "is_error": true, "error": "Credit balance is too low"})));
        assert_eq!(at(&events).status, Status::Error("Credit balance is too low".into()));
        // The CLI's own list of sessions does not decide either.
        events.push(ev("clb", "Probe", json!({"status": "idle"})));
        assert_eq!(at(&events).status, Status::Error("Credit balance is too low".into()));
        events.push(ev("run", "Mode", json!({"mode": "plan"})));
        events.push(ev("run", "Model", json!({"model": "claude-sonnet-5-5"})));
        events.push(ev("run", "Title", json!({"title": "Fix the build"})));
        let v = at(&events);
        assert_eq!((v.permission_mode.as_deref(), v.model.as_deref(), v.name.as_str()), (Some("plan mode"), Some("claude-sonnet-5-5"), "Fix the build"));
    }
}
