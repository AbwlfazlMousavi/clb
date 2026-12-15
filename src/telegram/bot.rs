//! What the bot does with an accepted message or button press, and what it sends by itself when
//! something happens in a session. It never starts a turn or picks an account on its own: every
//! prompt, key press, launch and close here is something the user just asked for.

use super::api::{Api, Update};
use super::filter::{classify, Incoming, Verdict};
use super::format::{self, chunks, copy_button, data, escape, keyboard, md_escape, pre, screen_keys, tables_html, Press, Scroll};
use crate::config::Ctx;
use crate::journal::Event;
use crate::keys::Key;
use crate::state::{SessionView, Status};
use crate::util::{now_secs, one_line, short_path};
use crate::workspace::{self, Workspace};
use crate::{accounts, agents, close, control, dialog, hints, input, launch, naming, registry, screen, shell};
use serde_json::Value;
use std::collections::{HashMap, HashSet, VecDeque};
use std::path::Path;
use std::time::{Duration, Instant};

/// A focused session stays focused this long after it was last used.
const FOCUS: Duration = Duration::from_secs(30 * 60);
/// How long "send the first letters to search" stays open: a message sent later is for Claude.
const SEARCH_STEP: Duration = Duration::from_secs(3 * 60);
/// How long a file chosen with "@ Files" waits for the message it goes in front of.
const ATTACH_STEP: Duration = Duration::from_secs(10 * 60);
/// How long a message that was held back for a word in it can still be completed with its buttons.
const DRAFT_STEP: Duration = Duration::from_secs(10 * 60);

/// A message that was held back because a `/command` or an `@file` in it is not complete. Claude's
/// own suggestions for that word are offered as buttons; choosing one puts it into the text in
/// place of the word.
struct Draft {
    sid: String,
    text: String,
    /// Where the word is in `text` (bytes).
    word: (usize, usize),
    hints: Vec<hints::Hint>,
    at: Instant,
}

/// Where the words of a text are (bytes).
fn words(text: &str) -> Vec<(usize, usize)> {
    let mut found = Vec::new();
    let mut start: Option<usize> = None;
    for (at, c) in text.char_indices() {
        match (c.is_whitespace(), start) {
            (false, None) => start = Some(at),
            (true, Some(from)) => {
                found.push((from, at));
                start = None;
            }
            _ => {}
        }
    }
    if let Some(from) = start {
        found.push((from, text.len()));
    }
    found
}

/// Whether what follows an `@` is a file or folder that exists (seen from the session's folder).
fn names_a_file(cwd: &str, written: &str) -> bool {
    let written = written.trim_end_matches('/');
    if written.is_empty() {
        return false;
    }
    let path = match written.strip_prefix("~/") {
        Some(rest) => std::env::var_os("HOME").map(|home| std::path::Path::new(&home).join(rest)).unwrap_or_default(),
        None if written.starts_with('/') => std::path::PathBuf::from(written),
        None => std::path::Path::new(cwd).join(written),
    };
    path.exists()
}
/// How much of a result is shown at once (the rest is behind "Full result").
const RESULT_HEAD: usize = 3000;
/// A whole screen (80 × 40) fits in one message with room for a header; Telegram's limit is 4096.
const SCREEN_BUDGET: usize = 3700;
/// A rich message may be 32768 bytes; a result with a table up to this size is sent as one.
const RICH_MAX: usize = 30_000;
/// The live state of a session that was sent a prompt: how often its message is brought up to
/// date, and for how long.
const LIVE_EVERY: Duration = Duration::from_secs(6);
const LIVE_FOR: Duration = Duration::from_secs(45 * 60);

/// The message that follows a session after a prompt was sent to it from here.
struct Live {
    sid: String,
    message: i64,
    /// The first line: `<b>tag</b> · sent` or `· queued …`.
    lead: String,
    shown: String,
    edited: Instant,
    started: Instant,
}

fn clock(secs: u64) -> String {
    format!("{}:{:02}", secs / 60, secs % 60)
}
const PROBE_EVERY: Duration = Duration::from_secs(10);

type Rows = Vec<Vec<(String, String)>>;

// The buttons that are always at the bottom of the chat (Telegram's "reply keyboard"). Pressing
// one sends its label as a message; the bot knows these labels and never types them into Claude.
const KB_SESSIONS: &str = "📋 Sessions";
const KB_NEW: &str = "➕ New session";
const KB_SCREEN: &str = "🖥 Screen";
const KB_STOP: &str = "⏹ Stop";
const KB_CLOSED: &str = "🗂 Closed";
const KB_MENU: &str = "☰ Menu";

/// The list behind Telegram's menu button. Everything else that starts with `/` is typed into
/// Claude; `//menu` types a literal `/menu`.
const COMMANDS: &[(&str, &str)] = &[
    ("menu", "Every open session and its state, and all the buttons"),
    ("sessions", "The open sessions"),
    ("newsession", "Start a new session"),
    ("closed", "Closed sessions: resume or forget them"),
    ("screen", "The screen of the session you are working in"),
    ("stop", "Stop what Claude is doing in that session"),
    ("accounts", "The accounts: usage, show or hide, add one"),
    ("guide", "How to use this bot"),
];

fn reply_keyboard() -> Value {
    serde_json::json!({
        "keyboard": [[{"text": KB_SESSIONS}, {"text": KB_NEW}], [{"text": KB_SCREEN}, {"text": KB_STOP}], [{"text": KB_CLOSED}, {"text": KB_MENU}]],
        "resize_keyboard": true,
        "is_persistent": true,
    })
}

const GUIDE: &str = "<b>How to use this bot</b>\n\n\
<b>The buttons at the bottom</b> are always there: Sessions, New session, Screen, Stop, Closed, Menu. The same things are in Telegram's menu button, next to the text box.\n\n\
<b>Talking to Claude:</b> open a session (tap its id in the menu) and just write. Your messages are typed into that session. With only one session open you do not even have to open it. A reply to one of a session's messages always goes to that session.\n\n\
<b>When Claude asks something</b> you get its screen with one button per choice, in Claude's own words. Tap one. If the question has the choice “Type something”, you can also just send a message: it is written as your own answer. A new folder first asks whether you trust it: tap “Yes, I trust this folder”.\n\n\
<b>Commands and files:</b> on a session, <i>/ Commands</i> shows the commands Claude suggests and <i>@ Files</i> shows its files and folders. Claude shows a few at a time: <i>More…</i> reads further down its list, and one word sent right after opening the list searches it. Tap a command to run it; tap a file and it goes in front of your next message. You can also type any Claude command yourself, for example /compact. To type a command that this bot uses itself, double the slash: //menu.\n\n\
<b>Inside your own text:</b> write <code>@</code> and the start of a file name anywhere in a message (<i>fix @mai please</i>), or start a message with <code>/</code> and the start of a command (<i>/comp</i>). If it is not complete, the message waits and you get Claude's suggestions for that word: tap one and it is put into your text in place of the word, then the text is sent. <i>Send as written</i> sends it unchanged. A file that exists and a command Claude knows go straight through.\n\n\
<b>While Claude works</b> the message under your prompt shows what it is doing and updates itself. A message you send meanwhile is queued; <i>Send it now</i> makes Claude take it right away (Claude's Ctrl+X Ctrl+S). After a turn, Claude's suggested next prompt comes with a button to send it and one to copy it.\n\n\
<b>Screen:</b> <i>Earlier</i> and <i>Later</i> go through everything the session printed. A result with a table is drawn as a table.\n\n\
<b>Workspaces:</b> the sessions of one folder are one workspace. With sessions in more than one folder, the menu has ◀ ▶ to shift between them; it then shows that folder's sessions only.\n\n\
<b>On a session's card:</b> Screen, Full result, Stop turn, Close, Rename, Model, Next mode, Move.\n\n\
<b>Closed sessions</b> are kept for 30 days: Resume opens one again, Forget removes it.\n\n\
<b>Move</b> (on a session's card) goes on with its conversation under another account, for instance when this one has reached its limit: tap the account. A running session is closed first. It opens there in the same folder, with the same name, and Claude asks once whether to go on with it under that account: tap “Copy to … and continue”, then “Continue”. “Exit Claude Code” leaves it where it was.\n\n\
<b>Accounts</b> shows each account's usage. <i>All accounts</i> lists every Claude account on the Mac with its command, folder and login: tap one to show or hide it in clb (hidden: no card and not offered for new sessions; its running sessions go on). <i>New account</i> makes one with its own folder and shell command (claude7); its login opens in a Terminal window on the Mac.\n\n\
<b>Lock</b> (in the menu) makes the bot ignore everything until you unlock it on the Mac.";

fn btn(label: &str, action: &str, sid: &str, arg: &str) -> (String, String) {
    (label.to_string(), data(action, sid, 0, arg))
}

/// The start of a text, at most `max` UTF-16 units (how Telegram counts).
fn head(text: &str, max: usize) -> String {
    let mut out = String::new();
    let mut used = 0;
    for c in text.chars() {
        used += c.len_utf16();
        if used > max {
            break;
        }
        out.push(c);
    }
    out
}

#[derive(Default, PartialEq)]
enum Awaiting {
    #[default]
    Nothing,
    Path,
    Flags,
    /// The name of a new account.
    AccountName,
}

/// The longest account name a button carries (Telegram allows 64 bytes of data per button).
const NAME_IN_BUTTON: usize = 50;

/// The "New session" steps: account, then folder, then (optionally) flags.
#[derive(Default)]
struct Wizard {
    account: Option<String>,
    path: Option<String>,
    /// The saved folder's name, when the chosen folder is exactly a saved one.
    label: Option<String>,
    flags: Vec<String>,
    awaiting: Awaiting,
}

/// How long the overview in the menu message keeps itself up to date.
const BOARD_LIVE: Duration = Duration::from_secs(30 * 60);

/// The menu message with the overview of the open sessions, kept up to date for a while.
struct Board {
    message: i64,
    text: String,
    until: Instant,
    edited: Instant,
}

/// One short row per open session: its state, id, account and name. Fixed-width, and narrow
/// enough for a phone. No clock or age in it, so it only changes when something really changed.
fn board_rows(views: &[SessionView]) -> String {
    let rows: Vec<String> = views
        .iter()
        .map(|v| {
            let state = match &v.status {
                Status::Starting => "starting",
                Status::NeedsAttention => "look!",
                Status::Running => "running",
                Status::Idle => "idle",
                Status::Busy => "busy",
                Status::Background(what) if what.contains("shell") => "shell",
                Status::Background(_) => "bg work",
                Status::Waiting(_) => "waiting",
                Status::Error(_) => "error",
                Status::Exited => "ended",
            };
            format!("{state:<8} {} {:<7} {}", v.meta.id, one_line(&v.meta.account, 7), one_line(&v.name, 16))
        })
        .collect();
    rows.join("\n")
}

fn config_time(ctx: &Ctx) -> Option<std::time::SystemTime> {
    std::fs::metadata(ctx.paths.config()).and_then(|m| m.modified()).ok()
}

/// A screen to send a little later (after the CLI has drawn it).
struct Delayed {
    due: Instant,
    sid: String,
    note: String,
    edit: Option<i64>,
}

pub struct Bot {
    ctx: Ctx,
    api: Api,
    chat: i64,
    cache: registry::Cache,
    focus: Option<(String, Instant)>,
    /// Which session each of the bot's recent messages was about, so a reply goes to that session.
    routes: VecDeque<(i64, String)>,
    wizard: Wizard,
    recent: Vec<String>,
    /// The saved folders and the sub-folders behind the buttons that were last shown. A button
    /// only carries a position in these lists, never a path.
    saved: Vec<crate::folders::Folder>,
    browse: Vec<String>,
    /// The session whose new name the next message is.
    renaming: Option<String>,
    board: Option<Board>,
    /// After "/ Commands" or "@ Files": the session, and whether the next message searches
    /// commands (`/`) or files (`@`).
    hinting: Option<(String, char, Instant)>,
    /// The suggestions behind the buttons that were last shown: the session, the word they are
    /// for, and the list.
    hinted: (String, String, Vec<hints::Hint>),
    /// A file chosen with "@ Files": it is put in front of the next message to that session.
    attach: Option<(String, String, Instant)>,
    /// A message that waits for one of its words to be completed (see `Draft`).
    draft: Option<Draft>,
    /// The workspace that is shown (its handle): the sessions of one folder. None: all of them.
    workspace: Option<String>,
    /// The sessions whose state is shown live, one message each.
    live: Vec<Live>,
    /// After a turn: when to look for Claude's suggested next prompt, and how often still.
    suggest_due: Vec<(String, Instant, u8)>,
    /// The suggestion that was last offered for a session.
    suggested: HashMap<String, String>,
    /// Telegram refused rich messages as a method (an old server): they are not tried again.
    rich_off: bool,
    /// Texts that were not typed because a dialog was open, kept for "Send anyway".
    held: HashMap<u64, (String, String)>,
    held_seq: u64,
    delayed: Vec<Delayed>,
    flagged: HashSet<String>,
    alive: HashSet<String>,
    last_probe: Instant,
    last_scan: Instant,
    last_locked_notice: Option<Instant>,
    /// The accounts behind the buttons of "New session" (shown ones, by name).
    pickable: Vec<String>,
    /// The name a new account is about to get ("New account").
    new_provider: crate::config::Provider,
    new_account: Option<String>,
    /// When the config file was last read: a change on the Mac (the page, `clb accounts`) is read again.
    config_seen: Option<std::time::SystemTime>,
}

impl Bot {
    pub fn new(ctx: Ctx, api: Api) -> Bot {
        let chat = ctx.cfg.telegram.chat_id;
        let mut cache = registry::Cache::new();
        // What happened before the service started is not announced again.
        cache.refresh(&ctx);
        let views = cache.views(&ctx, false);
        let alive = views.iter().filter(|v| v.alive).map(|v| v.meta.id.clone()).collect();
        let mut recent = crate::recent::load(&ctx);
        for view in views.iter().rev() {
            if !recent.contains(&view.meta.cwd) {
                recent.push(view.meta.cwd.clone());
            }
        }
        recent.truncate(8);
        Bot {
            ctx,
            api,
            chat,
            cache,
            focus: None,
            routes: VecDeque::new(),
            wizard: Wizard::default(),
            recent,
            saved: Vec::new(),
            browse: Vec::new(),
            renaming: None,
            board: None,
            hinting: None,
            hinted: (String::new(), String::new(), Vec::new()),
            attach: None,
            draft: None,
            workspace: None,
            live: Vec::new(),
            suggest_due: Vec::new(),
            suggested: HashMap::new(),
            rich_off: false,
            held: HashMap::new(),
            held_seq: 0,
            delayed: Vec::new(),
            flagged: HashSet::new(),
            alive,
            last_probe: Instant::now(),
            last_scan: Instant::now(),
            last_locked_notice: None,
            pickable: Vec::new(),
            new_provider: crate::config::Provider::Claude,
            new_account: None,
            config_seen: None,
        }
        .with_config_time()
    }

    fn with_config_time(mut self) -> Bot {
        self.config_seen = config_time(&self.ctx);
        self
    }

    /// Read the config again when it changed on the Mac. The paired chat stays the one the bot
    /// started with.
    fn reload_config(&mut self) {
        let now = config_time(&self.ctx);
        if now == self.config_seen {
            return;
        }
        self.config_seen = now;
        if let Ok(cfg) = crate::config::Config::load(&self.ctx.paths) {
            self.ctx.cfg = cfg;
        }
    }

    // ---- sending -------------------------------------------------------------------------------

    fn send(&mut self, text: &str, html: bool, rows: Option<&Rows>) -> i64 {
        let markup = rows.map(|r| keyboard(r));
        match self.api.send(self.chat, text, html, markup.as_ref(), None) {
            Ok(id) => id,
            Err(e) => {
                eprintln!("telegram: {e}");
                0
            }
        }
    }

    fn say(&mut self, html: &str, rows: Option<&Rows>) -> i64 {
        self.send(html, true, rows)
    }

    /// Show a view: replace the message the button was on, or send a new one.
    fn show(&mut self, at: Option<i64>, html: &str, rows: &Rows) -> i64 {
        if let Some(id) = at {
            // This message now shows something else; a screen refresh still waiting for it must
            // not replace that a moment later, and the overview no longer lives in it.
            self.delayed.retain(|d| d.edit != Some(id));
            if self.board.as_ref().map_or(false, |b| b.message == id) {
                self.board = None;
            }
            match self.api.edit(self.chat, id, html, true, Some(&keyboard(rows))) {
                Ok(()) => return id,
                Err(e) => eprintln!("telegram: {e}"),
            }
        }
        self.say(html, Some(rows))
    }

    fn remember(&mut self, message_id: i64, sid: &str) {
        if message_id == 0 {
            return;
        }
        self.routes.retain(|(id, _)| *id != message_id);
        self.routes.push_back((message_id, sid.to_string()));
        while self.routes.len() > 300 {
            self.routes.pop_front();
        }
    }

    fn later(&mut self, ms: u64, sid: &str, note: &str, edit: Option<i64>) {
        // One pending screen per session and place is enough.
        self.delayed.retain(|d| !(d.sid == sid && d.edit == edit));
        self.delayed.push(Delayed { due: Instant::now() + Duration::from_millis(ms), sid: sid.to_string(), note: note.to_string(), edit });
    }

    fn view(&self, sid: &str) -> Option<SessionView> {
        registry::get(&self.ctx, sid).ok()
    }

    fn focused(&self) -> Option<String> {
        self.focus.as_ref().filter(|(_, at)| at.elapsed() < FOCUS).map(|(sid, _)| sid.clone())
    }

    fn touch(&mut self, sid: &str) {
        if let Some((focused, at)) = &mut self.focus {
            if focused == sid {
                *at = Instant::now();
            }
        }
    }

    // ---- incoming ------------------------------------------------------------------------------

    pub fn startup(&mut self) {
        if let Err(e) = self.api.set_commands(self.chat, COMMANDS) {
            eprintln!("telegram: {e}");
        }
        self.greet("<b>clb</b> is running on the Mac.");
        self.menu(None);
    }

    /// A message that brings the always-there buttons (they come with a message, and stay).
    fn greet(&mut self, first_line: &str) {
        let text = first_line.to_string();
        if let Err(e) = self.api.send(self.chat, &text, true, Some(&reply_keyboard()), None) {
            eprintln!("telegram: {e}");
        }
    }

    /// The session a message or a button without a session is for: the one a reply points at,
    /// else the one being worked in, else the only one that is open.
    fn target(&self, reply_to: Option<i64>) -> Option<String> {
        reply_to
            .and_then(|id| self.routes.iter().find(|(mid, _)| *mid == id).map(|(_, sid)| sid.clone()))
            .or_else(|| self.focused())
            .or_else(|| {
                // The only open session, of the chosen workspace when one is chosen.
                let views = registry::list(&self.ctx, false);
                let space = self.current_workspace(&views);
                let open: Vec<&SessionView> = views.iter().filter(|v| v.alive && space.as_ref().map_or(true, |w| w.has(v))).collect();
                (open.len() == 1).then(|| open[0].meta.id.clone())
            })
    }

    /// The workspaces that have a running session.
    fn workspaces(&self, views: &[SessionView]) -> Vec<Workspace> {
        workspace::list(&self.ctx, views).into_iter().filter(|w| w.open > 0).collect()
    }

    /// The chosen workspace, while it still has a running session.
    fn current_workspace(&self, views: &[SessionView]) -> Option<Workspace> {
        let key = self.workspace.as_ref()?;
        self.workspaces(views).into_iter().find(|w| &w.key == key)
    }

    /// To the next (or the one before): all sessions, then each workspace in turn.
    fn shift_workspace(&mut self, forward: bool) {
        let views = registry::list(&self.ctx, false);
        let mut stops: Vec<Option<String>> = vec![None];
        stops.extend(self.workspaces(&views).into_iter().map(|w| Some(w.key)));
        let at = stops.iter().position(|k| *k == self.workspace).unwrap_or(0);
        let next = if forward { (at + 1) % stops.len() } else { (at + stops.len() - 1) % stops.len() };
        self.workspace = stops[next].clone();
    }

    /// Every workspace as a button.
    fn workspaces_view(&mut self, at: Option<i64>) {
        let views = registry::list(&self.ctx, false);
        let current = self.current_workspace(&views).map(|w| w.key);
        let mut rows: Rows = self
            .workspaces(&views)
            .iter()
            .map(|w| vec![(format!("{}{}", if current.as_ref() == Some(&w.key) { "✓ " } else { "" }, one_line(&workspace::line(w), 56)), data("ws", "", 0, &w.key))])
            .collect();
        rows.push(vec![(format!("{}All sessions", if current.is_none() { "✓ " } else { "" }), data("ws", "", 0, "")), btn("Menu", "m", "", "")]);
        self.show(at, "<b>Workspaces</b> · one per folder, and your own groups", &rows);
    }

    /// Leave every "the next message is …" step.
    fn reset_steps(&mut self) {
        self.wizard = Wizard::default();
        self.renaming = None;
        self.hinting = None;
        self.new_account = None;
    }

    pub fn shutdown(&mut self) {
        self.say("<b>clb</b> has stopped on the Mac. The sessions keep running.", None);
    }

    pub fn on_update(&mut self, raw: &Value) {
        let Ok(update) = serde_json::from_value::<Update>(raw.clone()) else {
            eprintln!("dropped an update: not understood");
            return;
        };
        let incoming = match classify(&update, self.chat, now_secs()) {
            Verdict::Accept(incoming) => incoming,
            Verdict::Drop(why) => {
                eprintln!("dropped an update: {why}");
                return;
            }
        };
        self.reload_config();
        if self.ctx.paths.lock_flag().exists() {
            match incoming {
                Incoming::Button { id, .. } => {
                    let _ = self.api.answer_callback(&id, "Locked. Run `clb unlock` on the Mac.");
                }
                Incoming::Text { .. } => {
                    if self.last_locked_notice.map_or(true, |at| at.elapsed() > Duration::from_secs(60)) {
                        self.last_locked_notice = Some(Instant::now());
                        self.send("The bot is locked. Run `clb unlock` on the Mac to use it again.", false, None);
                    }
                }
            }
            return;
        }
        match incoming {
            Incoming::Text { text, reply_to, .. } => self.on_text(&text, reply_to),
            Incoming::Button { id, data, message_id } => self.on_button(&id, &data, message_id),
        }
    }

    fn on_text(&mut self, text: &str, reply_to: Option<i64>) {
        let trimmed = text.trim();
        // The bot's own commands: from the menu button, from the buttons at the bottom, or typed.
        let command = match trimmed {
            "/menu" | KB_MENU => Some("menu"),
            "/start" => Some("start"),
            "/sessions" | KB_SESSIONS => Some("sessions"),
            "/newsession" | KB_NEW => Some("new"),
            "/closed" | KB_CLOSED => Some("closed"),
            "/screen" | KB_SCREEN => Some("screen"),
            "/stop" | KB_STOP => Some("stop"),
            "/accounts" => Some("accounts"),
            "/guide" => Some("guide"),
            _ => None,
        };
        if let Some(command) = command {
            self.reset_steps();
            match command {
                "start" => {
                    self.greet("<b>clb</b> is ready.");
                    self.menu(None);
                }
                "menu" => self.menu(None),
                "sessions" => self.sessions(None),
                "new" => self.wizard_start(None),
                "closed" => self.ended(None),
                "accounts" => self.accounts(None),
                "guide" => {
                    self.say(GUIDE, None);
                }
                // These two are about one session: the one being worked in.
                _ => match self.target(reply_to) {
                    Some(sid) if command == "screen" => self.screen_with(&sid, "", None, None),
                    Some(sid) => {
                        let tag = self.view(&sid).map(|v| v.tag()).unwrap_or_else(|| sid.clone());
                        let text = match input::cancel(&self.ctx, &sid, "telegram") {
                            Ok(true) => format!("<b>{}</b> · stopped the running turn", escape(&tag)),
                            Ok(false) => format!("<b>{}</b> · nothing is running", escape(&tag)),
                            Err(e) => format!("<b>{}</b> · {}", escape(&tag), escape(&e.to_string())),
                        };
                        let id = self.say(&text, None);
                        self.remember(id, &sid);
                    }
                    None => {
                        self.say("Which session? Tap one.", None);
                        self.sessions(None);
                    }
                },
            }
            return;
        }
        if let Some(sid) = self.renaming.take() {
            return self.rename(&sid, trimmed);
        }
        // Shortly after "/ Commands" or "@ Files": one word is the letters to search for, with or
        // without the / or @ in front. Anything else, or anything later, is a message for Claude.
        if let Some((sid, kind, at)) = self.hinting.take() {
            if at.elapsed() < SEARCH_STEP && !trimmed.is_empty() && !trimmed.contains(char::is_whitespace) && !trimmed.starts_with("//") {
                let word = format!("{kind}{}", trimmed.trim_start_matches(kind));
                return self.hints_view(None, &sid, &word);
            }
        }
        match self.wizard.awaiting {
            Awaiting::Path => return self.wizard_path(trimmed, None),
            Awaiting::Flags => return self.wizard_flags(trimmed),
            Awaiting::AccountName => {
                self.wizard.awaiting = Awaiting::Nothing;
                return self.account_new(None, Some(trimmed));
            }
            Awaiting::Nothing => {}
        }
        // `//menu` types a literal `/menu` into the session.
        let literal = trimmed.starts_with("//");
        let text = if literal { &trimmed[1..] } else { text };
        let Some(sid) = self.target(reply_to) else {
            self.say("Which session? Tap one, then write again.", None);
            self.sessions(None);
            return;
        };
        // A file chosen with "@ Files" goes in front of this message.
        let text = match self.attach.take() {
            Some((for_sid, path, at)) if for_sid == sid && at.elapsed() < ATTACH_STEP => format!("{path} {text}"),
            other => {
                self.attach = other.filter(|(_, _, at)| at.elapsed() < ATTACH_STEP);
                text.to_string()
            }
        };
        // A question is open: a plain message is the user's own answer to it.
        if self.view(&sid).map_or(false, |v| v.status.is_waiting()) {
            let tag = self.view(&sid).map(|v| v.tag()).unwrap_or_else(|| sid.clone());
            match input::answer(&self.ctx, &sid, &text, "telegram") {
                Ok(()) => {
                    self.touch(&sid);
                    let id = self.say(&format!("<b>{}</b> · sent as your own answer", escape(&tag)), None);
                    self.remember(id, &sid);
                    return;
                }
                // No place for an own answer in this dialog: handled below (the text is held back).
                Err(e) if e.downcast_ref::<input::DialogOpen>().is_some() => {}
                Err(e) => {
                    let id = self.say(&format!("<b>{}</b> · not answered: {}", escape(&tag), escape(&e.to_string())), None);
                    self.remember(id, &sid);
                    return;
                }
            }
        }
        if literal {
            // Asked to be typed exactly as it is.
            self.type_into(&sid, &text, false);
        } else {
            self.submit(&sid, &text, 0, None);
        }
    }

    /// The first word of a message, from byte `from` on, that starts a command (`/…`, only as the
    /// first word) or names a file (`@…`, anywhere) and is not complete, with what Claude suggests
    /// for it. A file that exists and a command Claude knows are complete. So is a word Claude
    /// suggests nothing for: it is not a command or a file, just text.
    fn open_word(&self, sid: &str, text: &str, from: usize) -> Option<((usize, usize), Vec<hints::Hint>)> {
        let cwd = self.view(sid)?.meta.cwd.clone();
        let mut asked = 0;
        for (place, (start, end)) in words(text).into_iter().enumerate() {
            let word = &text[start..end];
            let command = place == 0 && word.starts_with('/');
            let file = word.starts_with('@');
            if start < from || !(command || file) || !hints::valid_token(word) || word.chars().count() > 60 {
                continue;
            }
            if file && names_a_file(&cwd, &word[1..]) {
                continue;
            }
            // Asking takes a moment each time, so at most two words of a message are asked about.
            if asked == 2 {
                break;
            }
            asked += 1;
            // A dialog is open, or the session has ended: nothing can be asked. The message goes on
            // and is held back, or refused, where every message is.
            let found = hints::fetch(&self.ctx, sid, word, "telegram", false).ok()?;
            let found: Vec<hints::Hint> = found.into_iter().filter(|h| h.kind == if command { "command" } else { "path" }).collect();
            let complete = found.iter().any(|h| if command { h.value == word } else { h.value.trim_end_matches('/') == word[1..].trim_end_matches('/') });
            if !found.is_empty() && !complete {
                return Some(((start, end), found));
            }
        }
        None
    }

    /// Type a message into a session. First, when a `/command` or an `@file` in it is not complete,
    /// Claude's own suggestions for that word are offered: the message waits until one is chosen
    /// (it goes into the text, in place of the word) or it is sent as written.
    fn submit(&mut self, sid: &str, text: &str, from: usize, at: Option<i64>) {
        match self.open_word(sid, text, from) {
            Some((word, found)) => self.offer(at, Draft { sid: sid.to_string(), text: text.to_string(), word, hints: found, at: Instant::now() }),
            None => {
                if let Some(id) = at {
                    // The message with the suggestions now shows the text as it was sent.
                    let tag = self.view(sid).map(|v| v.tag()).unwrap_or_else(|| sid.to_string());
                    self.show(Some(id), &format!("<b>{}</b> · your text is now:\n<code>{}</code>", escape(&tag), escape(&head(text, 1500))), &Vec::new());
                }
                self.type_into(sid, text, false);
            }
        }
    }

    /// Show a held-back message with Claude's suggestions for its word as buttons.
    fn offer(&mut self, at: Option<i64>, draft: Draft) {
        let sid = draft.sid.clone();
        let tag = self.view(&sid).map(|v| v.tag()).unwrap_or_else(|| sid.clone());
        let word = &draft.text[draft.word.0..draft.word.1];
        let mut rows: Rows = draft
            .hints
            .iter()
            .enumerate()
            .map(|(i, h)| {
                let label = if h.kind == "path" { format!("@{}", h.value) } else if h.description.is_empty() { h.value.clone() } else { format!("{} — {}", h.value, h.description) };
                vec![(crate::util::truncate(&label, 60), data("dx", &sid, 0, &i.to_string()))]
            })
            .collect();
        rows.push(vec![btn("Send as written", "dw", &sid, ""), btn("Do not send", "dc", &sid, "")]);
        let what = if word.starts_with('/') { "Commands" } else { "Files" };
        let text = format!(
            "<b>{}</b> · not sent yet. {what} for <code>{}</code>:\n<code>{}</code>",
            escape(&tag),
            escape(word),
            escape(&head(&draft.text, 1200))
        );
        self.draft = Some(draft);
        let id = self.show(at, &text, &rows);
        self.remember(id, &sid);
    }

    /// A button under a held-back message: `dx` a suggestion, `dw` send as written, `dc` do not send.
    fn draft_button(&mut self, p: &Press, at: Option<i64>) -> String {
        let Some(draft) = self.draft.take().filter(|d| d.sid == p.sid && d.at.elapsed() < DRAFT_STEP) else {
            // (The button's spinner was stopped before the work started, so this goes into the message.)
            self.show(at, "That message is no longer waiting, so nothing was sent. Send your text again.", &Vec::new());
            return String::new();
        };
        let tag = self.view(&p.sid).map(|v| v.tag()).unwrap_or_else(|| p.sid.clone());
        match p.action.as_str() {
            "dc" => {
                self.show(at, &format!("<b>{}</b> · not sent.", escape(&tag)), &Vec::new());
                "not sent".into()
            }
            "dw" => {
                self.show(at, &format!("<b>{}</b> · sent as you wrote it:\n<code>{}</code>", escape(&tag), escape(&head(&draft.text, 1500))), &Vec::new());
                self.type_into(&p.sid, &draft.text, false);
                String::new()
            }
            _ => {
                let Some(hint) = p.arg.parse::<usize>().ok().and_then(|i| draft.hints.get(i).cloned()) else {
                    self.draft = Some(draft);
                    return "unknown button".into();
                };
                // The choice goes into the text in place of the word.
                let (start, end) = draft.word;
                let chosen = if hint.kind == "path" { format!("@{}", hint.value) } else { hint.value.clone() };
                let text = format!("{}{chosen}{}", &draft.text[..start], &draft.text[end..]);
                let after = start + chosen.len();
                if hint.kind == "path" && hint.value.ends_with('/') {
                    // A folder: what is inside it can be chosen next; "Send as written" takes the folder itself.
                    let inside: Vec<hints::Hint> = hints::fetch(&self.ctx, &p.sid, &chosen, "telegram", false)
                        .unwrap_or_default()
                        .into_iter()
                        .filter(|h| h.kind == "path" && h.value != hint.value)
                        .collect();
                    if !inside.is_empty() {
                        self.offer(at, Draft { sid: p.sid.clone(), text, word: (start, after), hints: inside, at: Instant::now() });
                        return String::new();
                    }
                }
                // Another word further on may still be open; else the text is typed now.
                self.submit(&p.sid, &text, after, at);
                String::new()
            }
        }
    }

    /// After a prompt went to a session: one message that shows what the session is doing and is
    /// kept up to date while it works (see `refresh_live`).
    fn follow(&mut self, sid: &str, lead: &str, queued: bool) {
        let mut row = vec![btn("Stop turn", "cx", sid, ""), btn("Screen", "sc", sid, "")];
        if queued {
            row.insert(0, btn("Send it now", "sn", sid, ""));
        }
        let id = self.say(lead, Some(&vec![row]));
        self.remember(id, sid);
        self.live.retain(|l| l.sid != sid);
        if id != 0 {
            self.live.push(Live { sid: sid.to_string(), message: id, lead: lead.to_string(), shown: lead.to_string(), edited: Instant::now(), started: Instant::now() });
        }
    }

    /// Bring the live messages up to date: what Claude is doing now (the last lines above its input
    /// box), every few seconds while the session works, and one last time when it stops.
    fn refresh_live(&mut self, views: &[SessionView]) {
        let mut keep: Vec<Live> = Vec::new();
        for mut live in std::mem::take(&mut self.live) {
            let Some(v) = views.iter().find(|v| v.meta.id == live.sid) else { continue };
            let working = v.alive && matches!(v.status, Status::Busy | Status::Waiting(_) | Status::Background(_));
            let took = clock(live.started.elapsed().as_secs());
            if working && live.edited.elapsed() < LIVE_EVERY {
                keep.push(live);
                continue;
            }
            // A turn that was only just sent may not be reported as running yet.
            if !working && live.started.elapsed() < Duration::from_secs(4) {
                keep.push(live);
                continue;
            }
            let over = live.started.elapsed() > LIVE_FOR;
            let (text, rows): (String, Rows) = if working && !over {
                let doing = screen::peek(&self.ctx, &v.meta.tmux_name()).map(|text| screen::activity(&text, 8, 700)).unwrap_or_default();
                let state = match &v.status {
                    Status::Waiting(kind) => format!("waiting for you ({kind})"),
                    // The turn is over, but work it started still runs; Claude goes on when it comes back.
                    Status::Background(_) => format!("{} {took}", v.status.label()),
                    _ => format!("working {took}"),
                };
                let mut text = format!("{} · {}", live.lead, escape(&state));
                if !doing.is_empty() {
                    text.push_str(&format!("\n{}", pre(&doing)));
                }
                (text, vec![vec![btn("Send queued now", "sn", &live.sid, ""), btn("Stop turn", "cx", &live.sid, ""), btn("Screen", "sc", &live.sid, "")]])
            } else if working {
                (format!("{} · still working after {took}", live.lead), vec![vec![btn("Screen", "sc", &live.sid, "")]])
            } else {
                let how = match &v.status {
                    Status::Error(e) => format!("stopped after {took}: {e}"),
                    Status::Exited => format!("the session ended after {took}"),
                    _ => format!("finished after {took}"),
                };
                (format!("{} · {}", live.lead, escape(&how)), vec![vec![btn("Screen", "sc", &live.sid, ""), btn("Session", "s", &live.sid, "")]])
            };
            if text != live.shown {
                if let Err(e) = self.api.edit(self.chat, live.message, &text, true, Some(&keyboard(&rows))) {
                    eprintln!("telegram: {e}");
                }
                live.shown = text;
            }
            live.edited = Instant::now();
            if working && !over {
                keep.push(live);
            }
        }
        self.live = keep;
    }

    /// Send text that is Markdown as a rich message, in which Telegram draws tables as tables.
    /// `None` when Telegram did not take it: the caller then sends it as an ordinary message.
    fn rich(&mut self, markdown: &str, rows: Option<&Rows>) -> Option<i64> {
        if self.rich_off || markdown.len() > RICH_MAX {
            return None;
        }
        let markup = rows.map(|r| keyboard(r));
        match self.api.send_rich(self.chat, markdown, markup.as_ref()) {
            Ok(id) => Some(id),
            Err(e) => {
                eprintln!("telegram: a rich message was not taken ({e}); it is sent as text instead");
                // An API server that does not know the method at all will not learn it.
                if e.code == Some(404) {
                    self.rich_off = true;
                }
                None
            }
        }
    }

    /// Some seconds after a turn Claude shows a suggested next prompt in its input box. Offer it:
    /// one button sends it, one copies it so that it can be pasted and changed first.
    fn offer_suggestions(&mut self, views: &[SessionView]) {
        let now = Instant::now();
        let (due, waiting): (Vec<_>, Vec<_>) = std::mem::take(&mut self.suggest_due).into_iter().partition(|(_, at, _)| *at <= now);
        self.suggest_due = waiting;
        for (sid, _, tries) in due {
            let Some(v) = views.iter().find(|v| v.meta.id == sid) else { continue };
            // A new turn has started, or a terminal is attached: nothing to offer here.
            if !matches!(v.status, Status::Idle | Status::Background(_)) || v.attached {
                continue;
            }
            match screen::suggested(&self.ctx, v) {
                Some(text) => {
                    if self.suggested.get(&sid) == Some(&text) {
                        continue;
                    }
                    let mut rows: Rows = vec![vec![btn("▶ Send it", "sg", &sid, "")]];
                    if let Some(copy) = copy_button("Copy it, to change it first", &text) {
                        rows[0].push(copy);
                    }
                    let id = self.say(&format!("<b>{}</b> · Claude suggests:\n<code>{}</code>", escape(&v.tag()), escape(&head(&text, 600))), Some(&rows));
                    self.remember(id, &sid);
                    self.suggested.insert(sid, text);
                }
                None if tries > 1 => self.suggest_due.push((sid, now + Duration::from_secs(7), tries - 1)),
                None => {}
            }
        }
    }

    fn type_into(&mut self, sid: &str, text: &str, force: bool) {
        let tag = self.view(sid).map(|v| v.tag()).unwrap_or_else(|| sid.to_string());
        let tag = escape(&tag);
        match input::send_text(&self.ctx, sid, text, "telegram", force) {
            Ok(sent) => {
                eprintln!("typed {} characters into {sid}", text.chars().count());
                self.touch(sid);
                if sent.command {
                    // A slash command usually opens something on screen; show it.
                    self.later(1200, sid, text.trim(), None);
                } else if sent.queued {
                    self.follow(sid, &format!("<b>{tag}</b> · queued: Claude is busy"), true);
                } else if sent.confirmed == Some(false) {
                    self.later(0, sid, "Typed, but not confirmed as sent:", None);
                } else {
                    self.follow(sid, &format!("<b>{tag}</b> · sent"), false);
                }
            }
            Err(e) if e.downcast_ref::<input::DialogOpen>().is_some() => {
                self.held_seq += 1;
                let n = self.held_seq;
                self.held.retain(|k, _| *k + 5 > n);
                self.held.insert(n, (sid.to_string(), text.to_string()));
                let note = format!("Not sent: {e}. Answer with the buttons below.");
                self.screen_with(sid, &note, None, Some(("Send my text anyway".to_string(), data("fs", sid, 0, &n.to_string()))));
            }
            Err(e) => {
                let id = self.say(&format!("<b>{tag}</b> · not sent: {}", escape(&e.to_string())), None);
                self.remember(id, sid);
            }
        }
    }

    fn on_button(&mut self, query: &str, raw: &str, at: i64) {
        let Some(p) = format::parse(raw) else {
            let _ = self.api.answer_callback(query, "unknown button");
            return;
        };
        // These take a few seconds; stop the button's spinner first.
        let slow = matches!(p.action.as_str(), "cy" | "ns" | "nc" | "nk" | "rs" | "ot" | "fr" | "hc" | "hf" | "hx" | "hm" | "pk" | "dx" | "dw" | "sg" | "aa" | "at" | "ay" | "al");
        if slow {
            let _ = self.api.answer_callback(query, "");
        }
        let at = Some(at);
        // Any button outside the suggestion lists ends "send the first letters to search".
        if !matches!(p.action.as_str(), "hc" | "hf" | "hx" | "hm") {
            self.hinting = None;
        }
        let toast: String = match p.action.as_str() {
            "m" | "nx" => {
                self.reset_steps();
                self.menu(at);
                String::new()
            }
            "ls" => {
                self.sessions(at);
                String::new()
            }
            "ac" => {
                self.accounts(at);
                String::new()
            }
            // Every Claude account on the Mac, each with a button to show or hide it in clb.
            "aa" => {
                self.reset_steps();
                self.all_accounts(at, "");
                String::new()
            }
            "at" => {
                let shown = !self.ctx.cfg.accounts.iter().any(|a| a.name == p.arg && !a.hidden);
                let note = match accounts::set_shown(&self.ctx, &p.arg, shown) {
                    Ok(done) => {
                        self.reload_config();
                        let name = done.name;
                        let running = registry::list(&self.ctx, false).iter().filter(|v| v.alive && v.meta.account == name).count();
                        let feed = done.feed.note(&name).map(|n| format!("\n{}", escape(&n))).unwrap_or_default();
                        match (shown, running) {
                            (true, _) => format!("<b>{}</b> is shown in clb.{feed}", escape(&name)),
                            (false, 0) => format!("<b>{}</b> is hidden in clb.", escape(&name)),
                            (false, n) => format!("<b>{}</b> is hidden in clb; its {n} running session(s) go on.", escape(&name)),
                        }
                    }
                    Err(e) => escape(&e.to_string()),
                };
                self.all_accounts(at, &note);
                String::new()
            }
            "al" => {
                let note = match crate::cli::open_login_in_terminal(&self.ctx, &p.arg) {
                    Ok(_) => format!(
                        "Claude's login for <b>{}</b> is open in a Terminal window on the Mac. It goes on in the browser there; when it is done, tap <i>Check again</i>.",
                        escape(&p.arg)
                    ),
                    Err(e) => escape(&e.to_string()),
                };
                self.all_accounts(at, &note);
                String::new()
            }
            "an" | "acx" => {
                self.reset_steps();
                self.new_provider = if p.action == "acx" { crate::config::Provider::Codex } else { crate::config::Provider::Claude };
                self.account_new(at, None);
                String::new()
            }
            "ao" => {
                self.wizard.awaiting = Awaiting::AccountName;
                let rows: Rows = vec![vec![btn("Cancel", "aa", "", "")]];
                self.show(at, "Send the new account's name: a letter, then letters, digits, - or _ (it is also its shell command).", &rows);
                String::new()
            }
            "ay" => {
                let name = self.new_account.take();
                self.account_create(at, name.as_deref());
                String::new()
            }
            "gd" => {
                self.say(GUIDE, None);
                String::new()
            }
            "wl" => {
                self.workspaces_view(at);
                String::new()
            }
            "ws" => {
                self.workspace = (!p.arg.is_empty()).then(|| p.arg.clone());
                self.menu(at);
                String::new()
            }
            "wp" | "wn" => {
                self.shift_workspace(p.action == "wn");
                self.menu(at);
                String::new()
            }
            // New session: the folder of the chosen workspace.
            "nw" => {
                let views = registry::list(&self.ctx, false);
                match self.current_workspace(&views).filter(|w| !w.group) {
                    Some(space) => self.wizard_path(&space.path, at),
                    None => self.wizard_start(at),
                }
                String::new()
            }
            "ot" => {
                self.others();
                String::new()
            }
            "lk" => {
                let rows: Rows = vec![vec![btn("Yes, lock", "lky", "", ""), btn("No", "m", "", "")]];
                self.show(at, "Lock the bot? It will ignore everything until you run <code>clb unlock</code> on the Mac.", &rows);
                String::new()
            }
            "lky" => {
                let _ = std::fs::write(self.ctx.paths.lock_flag(), format!("{}\n", now_secs()));
                self.delayed.clear();
                self.show(at, "Locked. Run <code>clb unlock</code> on the Mac to use the bot again.", &Vec::new());
                "locked".into()
            }
            "n" => {
                self.wizard_start(at);
                String::new()
            }
            "na" => {
                self.wizard_account(at, &p.arg);
                String::new()
            }
            "nv" => {
                match p.arg.parse::<usize>().ok().and_then(|i| self.saved.get(i).cloned()) {
                    Some(folder) => self.wizard_path(&folder.name, at),
                    None => self.wizard_start(at),
                }
                String::new()
            }
            "nb" => {
                self.wizard_browse(at);
                String::new()
            }
            "nd" => {
                if let Some(path) = p.arg.parse::<usize>().ok().and_then(|i| self.browse.get(i).cloned()) {
                    self.wizard.path = Some(path);
                    self.wizard.label = None;
                }
                self.wizard_browse(at);
                String::new()
            }
            "nq" => {
                let parent = self.wizard.path.as_deref().and_then(|p| Path::new(p).parent()).map(|p| p.display().to_string());
                if let Some(parent) = parent {
                    self.wizard.path = Some(parent);
                    self.wizard.label = None;
                }
                self.wizard_browse(at);
                String::new()
            }
            "nu" => {
                self.wizard_confirm(at);
                String::new()
            }
            "np" => {
                let path = p.arg.parse::<usize>().ok().and_then(|i| self.recent.get(i).cloned());
                match path {
                    Some(path) => self.wizard_path(&path, at),
                    None => self.wizard_start(at),
                }
                String::new()
            }
            "nt" => {
                self.wizard.awaiting = Awaiting::Path;
                let rows: Rows = vec![vec![btn("Cancel", "nx", "", "")]];
                self.show(at, "Send the folder: a path or a saved name (<code>work/api</code> works too).", &rows);
                String::new()
            }
            "nf" => {
                self.wizard.awaiting = Awaiting::Flags;
                let rows: Rows = vec![vec![btn("Cancel", "nx", "", "")]];
                self.show(at, "Send the flags, for example <code>--model opus</code>", &rows);
                String::new()
            }
            "ns" => {
                self.wizard_launch(at, "new");
                String::new()
            }
            "nc" => {
                self.wizard_launch(at, "continue");
                String::new()
            }
            "nk" => {
                self.wizard_launch(at, "pick");
                String::new()
            }
            "s" => {
                // Leaving a "the next message is …" step without sending anything.
                self.renaming = None;
                self.hinting = None;
                self.card(at, &p.sid);
                String::new()
            }
            "f" => self.focus_on(&p.sid),
            // No argument: a new message. e: in place. f: in place, with every key. b<n>: in place,
            // the page n lines further up. pu / pd / pl: Claude's own scroll keys (its full-screen
            // mode), then the screen in place.
            "sc" => {
                let scroll_key = match p.arg.as_str() {
                    "pu" => Some(Key::PageUp),
                    "pd" => Some(Key::PageDown),
                    "pl" => Some(Key::Bottom),
                    _ => None,
                };
                if let Some(key) = scroll_key {
                    match input::send_key(&self.ctx, &p.sid, key, "telegram") {
                        Ok(()) => {
                            self.later(350, &p.sid, "", at);
                            String::new()
                        }
                        Err(e) => head(&e.to_string(), 180),
                    }
                } else {
                    let back = p.arg.strip_prefix('b').and_then(|n| n.parse::<u32>().ok()).unwrap_or(0);
                    self.screen_page(&p.sid, "", if p.arg.is_empty() { None } else { at }, None, p.arg == "f", back);
                    String::new()
                }
            }
            // Claude's "send now" keys: what is queued is taken right away.
            "sn" => match input::send_key(&self.ctx, &p.sid, Key::SendNow, "telegram") {
                Ok(()) => {
                    self.touch(&p.sid);
                    "sent now: Claude takes what was queued right away".into()
                }
                Err(e) => head(&e.to_string(), 180),
            },
            // The prompt Claude suggested.
            "sg" => match self.suggested.remove(&p.sid) {
                Some(text) => {
                    self.type_into(&p.sid, &text, false);
                    String::new()
                }
                None => {
                    self.show(at, "That suggestion is gone.", &Vec::new());
                    String::new()
                }
            },
            "hc" => {
                self.hints_view(at, &p.sid, "/");
                String::new()
            }
            "hf" => {
                self.hints_view(at, &p.sid, "@");
                String::new()
            }
            "hx" => self.take_hint(at, &p.sid, &p.arg),
            "hm" => {
                if self.hinted.0 == p.sid {
                    let word = self.hinted.1.clone();
                    self.hints_list(at, &p.sid, &word, true);
                    String::new()
                } else {
                    self.show(at, "That list is out of date. Open it again from the session.", &vec![vec![btn("Back to the session", "s", &p.sid, "")]]);
                    String::new()
                }
            }
            "pk" => self.pick(&p, at),
            "dx" | "dw" | "dc" => self.draft_button(&p, at),
            "ha" => {
                self.attach = None;
                self.card(at, &p.sid);
                "not used".into()
            }
            "fr" => {
                self.full_result(&p.sid);
                String::new()
            }
            "le" => {
                self.ended(at);
                String::new()
            }
            // The next permission mode (Shift+Tab). Not while a dialog is open.
            "md" => match control::next_mode(&self.ctx, &p.sid, "telegram") {
                Ok(mode) => {
                    self.touch(&p.sid);
                    self.card(at, &p.sid);
                    head(&format!("mode: {mode}"), 180)
                }
                Err(e) => head(&format!("not changed: {e}"), 180),
            },
            // Claude's own list of models, on the session's screen.
            "ml" => {
                let tag = self.view(&p.sid).map(|v| v.tag()).unwrap_or_else(|| p.sid.clone());
                let id = self.say(
                    &format!(
                        "<b>{}</b> · model\n<i>Claude saves the one you choose as this account's default.</i>",
                        escape(&tag)
                    ),
                    None,
                );
                self.remember(id, &p.sid);
                self.type_into(&p.sid, "/model", false);
                String::new()
            }
            "rn" => {
                self.renaming = Some(p.sid.clone());
                let current = self.view(&p.sid).map(|v| v.name).unwrap_or_default();
                let rows: Rows = vec![vec![btn("Cancel", "s", &p.sid, "")]];
                self.show(
                    at,
                    &format!("Send the new name for <b>{}</b> (now: {}). <code>-</code> = Claude's own.", escape(&p.sid), escape(&current)),
                    &rows,
                );
                String::new()
            }
            "rs" => {
                self.resume(at, &p.sid);
                String::new()
            }
            // Move: which account, then the move itself.
            "mv" => {
                self.move_menu(at, &p.sid);
                String::new()
            }
            "mvt" => {
                self.move_session(at, &p.sid, &p.arg);
                String::new()
            }
            "fa" => {
                let rows: Rows = vec![vec![btn("Yes, forget all", "fay", "", ""), btn("No", "le", "", "")]];
                self.show(at, "Forget every closed session? They can then no longer be resumed from here.", &rows);
                String::new()
            }
            "fay" => {
                let n = registry::forget_ended(&self.ctx);
                self.ended(at);
                format!("forgot {n}")
            }
            "fg" => match registry::forget(&self.ctx, &p.sid) {
                Ok(()) => {
                    self.ended(at);
                    "forgotten".into()
                }
                Err(e) => head(&e.to_string(), 180),
            },
            "cx" => match input::cancel(&self.ctx, &p.sid, "telegram") {
                Ok(true) => {
                    self.later(700, &p.sid, "", None);
                    "stopped the running turn".into()
                }
                Ok(false) => "nothing is running".into(),
                Err(e) => head(&e.to_string(), 180),
            },
            "cl" => {
                let tag = self.view(&p.sid).map(|v| v.tag()).unwrap_or_else(|| p.sid.clone());
                let rows: Rows = vec![vec![btn("Yes, close it", "cy", &p.sid, ""), btn("No", "s", &p.sid, "")]];
                self.show(at, &format!("Close <b>{}</b>? The Claude process on the Mac ends.", escape(&tag)), &rows);
                String::new()
            }
            "cy" => {
                self.close(at, &p.sid);
                String::new()
            }
            "k" => self.key(&p, at),
            "fs" => {
                match p.arg.parse::<u64>().ok().and_then(|n| self.held.remove(&n)) {
                    Some((sid, text)) if sid == p.sid => {
                        self.type_into(&sid, &text, true);
                        "sent".into()
                    }
                    _ => "that text is no longer kept; send it again".into(),
                }
            }
            _ => "unknown button".into(),
        };
        if !slow {
            let _ = self.api.answer_callback(query, &toast);
        }
    }

    // ---- views ---------------------------------------------------------------------------------

    /// The menu: an overview with one row per open session, then the buttons.
    fn menu_view(&self, views: &[SessionView], live: bool) -> (String, Rows) {
        let spaces = self.workspaces(views);
        let current = self.current_workspace(views);
        let open: Vec<SessionView> =
            views.iter().filter(|v| v.status != Status::Exited).filter(|v| current.as_ref().map_or(true, |w| w.has(v))).cloned().collect();
        let waiting = open.iter().filter(|v| v.status.is_waiting() || v.status == Status::NeedsAttention).count();
        let mut text = String::from("<b>clb</b>");
        if let Some(space) = &current {
            text.push_str(&format!(" · <b>{}</b>", escape(&space.name)));
        }
        text.push_str(&match open.len() {
            0 => " · no session is open".to_string(),
            1 => " · 1 open session".to_string(),
            n => format!(" · {n} open sessions"),
        });
        if waiting > 0 {
            text.push_str(&format!(" · {waiting} waiting for you"));
        }
        if !open.is_empty() {
            text.push_str(&format!("\n{}", pre(&board_rows(&open))));
        }
        let focus = self.focused().and_then(|sid| open.iter().find(|v| v.meta.id == sid)).map(|v| escape(&v.tag())).unwrap_or_else(|| "none".to_string());
        text.push_str(&format!("\nWorking in: <b>{focus}</b>"));
        if !live {
            text.push_str("\n<i>Not updating any more. /menu</i>");
        }
        // One small button per session (its id), then the menu itself.
        let mut rows: Rows = open.chunks(4).map(|group| group.iter().map(|v| btn(&v.meta.id, "s", &v.meta.id, "")).collect()).collect();
        // Sessions of more than one folder: shift between the workspaces.
        if spaces.len() > 1 {
            let shown = current.as_ref().map_or("All workspaces".to_string(), |w| format!("▣ {}", one_line(&w.name, 22)));
            rows.push(vec![btn("◀", "wp", "", ""), (shown, data("wl", "", 0, "")), btn("▶", "wn", "", "")]);
        }
        rows.push(vec![btn("Sessions", "ls", "", ""), btn("New session", "n", "", "")]);
        rows.push(vec![btn("Closed sessions", "le", "", ""), btn("Accounts", "ac", "", "")]);
        rows.push(vec![btn("Guide", "gd", "", ""), btn("Lock", "lk", "", "")]);
        (text, rows)
    }

    fn menu(&mut self, at: Option<i64>) {
        let views = registry::list(&self.ctx, false);
        let (text, rows) = self.menu_view(&views, true);
        let message = self.show(at, &text, &rows);
        let now = Instant::now();
        self.board = (message != 0).then(|| Board { message, text, until: now + BOARD_LIVE, edited: now });
    }

    /// Keep the overview in the menu message true: edit it when a state, a name or the set of
    /// open sessions changed (not more often than every few seconds).
    fn refresh_board(&mut self, views: &[SessionView]) {
        let Some(board) = &self.board else { return };
        let live = Instant::now() < board.until;
        if live && board.edited.elapsed() < Duration::from_secs(3) {
            return;
        }
        let (text, rows) = self.menu_view(views, live);
        let (message, changed) = (board.message, text != board.text);
        if changed {
            if let Err(e) = self.api.edit(self.chat, message, &text, true, Some(&keyboard(&rows))) {
                eprintln!("telegram: {e}");
            }
        }
        if !live {
            self.board = None;
        } else if changed {
            if let Some(board) = &mut self.board {
                board.text = text;
                board.edited = Instant::now();
            }
        }
    }

    fn sessions(&mut self, at: Option<i64>) {
        let mut views = registry::list(&self.ctx, false);
        let focused = self.focused();
        let mut text = String::from("<b>Sessions</b>");
        // Of the chosen workspace only.
        if let Some(space) = self.current_workspace(&views) {
            views.retain(|v| space.has(v));
            text.push_str(&format!(" · {}", escape(&space.name)));
        }
        let mut rows: Rows = Vec::new();
        if views.is_empty() {
            text.push_str("\nNone are running.");
        }
        for v in &views {
            let mark = if focused.as_deref() == Some(v.meta.id.as_str()) { "✎ " } else { "" };
            rows.push(vec![btn(&format!("{mark}{} · {} · {}", v.meta.id, one_line(&v.name, 26), one_line(&v.status.label(), 16)), "s", &v.meta.id, "")]);
        }
        rows.push(vec![btn("New session", "n", "", ""), btn("Other sessions", "ot", "", "")]);
        rows.push(vec![btn("Closed sessions", "le", "", ""), btn("Refresh", "ls", "", ""), btn("Menu", "m", "", "")]);
        self.show(at, &head(&text, 3900), &rows);
    }

    /// The closed sessions, newest first. Each has its own Resume and Forget button right here;
    /// its id opens the card with its last result.
    fn ended(&mut self, at: Option<i64>) {
        let mut views: Vec<SessionView> = registry::list(&self.ctx, true).into_iter().filter(|v| v.status == Status::Exited).collect();
        views.sort_by_key(|v| std::cmp::Reverse((v.last_ts / 1000).max(v.meta.created_at)));
        let mut text = String::from("<b>Closed sessions</b> · kept 30 days\n");
        let mut rows: Rows = Vec::new();
        if views.is_empty() {
            text.push_str("\nThere are none.");
        }
        for v in views.iter().take(10) {
            text.push_str(&format!(
                "\n<b>{}</b>\n{} · closed {} ago\n",
                escape(&v.tag()),
                escape(&short_path(Path::new(&v.meta.cwd))),
                crate::cli::age(v)
            ));
            let mut row = Vec::new();
            if v.resume_id().is_some() {
                row.push(btn(&format!("Resume {}", v.meta.id), "rs", &v.meta.id, ""));
            }
            row.push(btn(&format!("Result {}", v.meta.id), "s", &v.meta.id, ""));
            row.push(btn(&format!("Forget {}", v.meta.id), "fg", &v.meta.id, ""));
            rows.push(row);
        }
        if views.len() > 10 {
            text.push_str(&format!("\n… and {} older ones (see `clb ls --all` on the Mac).", views.len() - 10));
        }
        if !views.is_empty() {
            rows.push(vec![btn("Forget all", "fa", "", "")]);
        }
        rows.push(vec![btn("Sessions", "ls", "", ""), btn("Menu", "m", "", "")]);
        self.show(at, &head(&text, 3900), &rows);
    }

    /// Give a session the name that was just sent (`-` takes the user's name away again).
    fn rename(&mut self, sid: &str, typed: &str) {
        let wanted = if typed == "-" { "" } else { typed };
        let rows: Rows = vec![vec![btn("Session", "s", sid, ""), btn("Sessions", "ls", "", "")]];
        match naming::rename(&self.ctx, sid, wanted, "telegram") {
            Ok(done) => {
                let mut text = if wanted.is_empty() {
                    format!("Back to the automatic name: <b>{}</b>", escape(&done.name))
                } else {
                    format!("The session is now named <b>{}</b>.", escape(&done.name))
                };
                if let Some(note) = done.note {
                    text.push_str(&format!("\n<i>{}</i>", escape(&note)));
                }
                let id = self.say(&text, Some(&rows));
                self.remember(id, sid);
            }
            Err(e) => {
                self.say(&format!("Not renamed: {}", escape(&e.to_string())), Some(&rows));
            }
        }
    }

    /// Open an ended session again and make it the focused one.
    fn resume(&mut self, at: Option<i64>, sid: &str) {
        match launch::resume(&self.ctx, sid, "telegram", false) {
            Ok(meta) => {
                eprintln!("resumed session {sid} as {}", meta.id);
                self.focus = Some((meta.id.clone(), Instant::now()));
                self.alive.insert(meta.id.clone());
                self.flagged.insert(meta.id.clone());
                let tag = self.view(&meta.id).map(|v| v.tag()).unwrap_or_else(|| meta.tag());
                let rows: Rows = vec![vec![btn("Screen", "sc", &meta.id, ""), btn("Session", "s", &meta.id, "")]];
                let id = self.show(at, &format!("Resumed as <b>{}</b>. It is now the focused session.", escape(&tag)), &rows);
                self.remember(id, &meta.id);
                self.later(3500, &meta.id, "This is the resumed session.", None);
            }
            Err(e) => {
                let rows: Rows = vec![vec![btn("Sessions", "ls", "", ""), btn("Menu", "m", "", "")]];
                self.show(at, &format!("Not resumed: {}", escape(&e.to_string())), &rows);
            }
        }
    }

    /// The accounts a session can go on under: shown in clb, not its own, and not one that runs
    /// headless only (Claude's question about the move needs a screen).
    fn move_menu(&mut self, at: Option<i64>, sid: &str) {
        let Some(v) = self.view(sid) else {
            self.show(at, "That session no longer exists.", &vec![vec![btn("Sessions", "ls", "", "")]]);
            return;
        };
        let now = now_secs();
        let others: Vec<(String, String)> = self
            .ctx
            .cfg
            .shown()
            .filter(|a| a.name != v.meta.account && !a.headless)
            .map(|a| (a.name.clone(), crate::limits::usage_of(&self.ctx, a, now).short()))
            .collect();
        let mut rows: Rows = Vec::new();
        for pair in others.chunks(2) {
            rows.push(pair.iter().map(|(name, short)| btn(&format!("{name} · {short}"), "mvt", sid, name)).collect());
        }
        rows.push(vec![btn("Cancel", "s", sid, "")]);
        let text = if others.is_empty() {
            format!("There is no other account to move <b>{}</b> to.", escape(&v.tag()))
        } else {
            format!(
                "Move <b>{}</b> to which account?\n\nIt goes on there with the same conversation, in the same folder, with the same name.{} \
                 Claude then asks once whether to go on with it under that account: tap “Copy to … and continue”, then “Continue”.",
                escape(&v.tag()),
                if v.alive { " It is closed first: a turn that is running stops." } else { "" }
            )
        };
        self.show(at, &text, &rows);
    }

    fn move_session(&mut self, at: Option<i64>, sid: &str, account: &str) {
        match crate::transfer::move_to(&self.ctx, sid, account, "telegram", false) {
            Ok(moved) => {
                eprintln!("moved session {sid} to {account} as {}", moved.meta.id);
                let id = moved.meta.id.clone();
                self.focus = Some((id.clone(), Instant::now()));
                self.alive.insert(id.clone());
                self.flagged.insert(id.clone());
                let tag = self.view(&id).map(|v| v.tag()).unwrap_or_else(|| moved.meta.tag());
                let rows: Rows = vec![vec![btn("Screen", "sc", &id, ""), btn("Session", "s", &id, "")]];
                let shown = self.show(at, &format!("Moved from {} to <b>{}</b>. It is now the focused session.", escape(&moved.from), escape(&tag)), &rows);
                self.remember(shown, &id);
                let note = if moved.asks {
                    "Claude asks whether to go on with this conversation under this account: tap “Copy to … and continue”, then “Continue”."
                } else {
                    "This is the moved session."
                };
                self.later(3500, &id, note, None);
            }
            Err(e) => {
                let rows: Rows = vec![vec![btn("Session", "s", sid, ""), btn("Sessions", "ls", "", "")]];
                self.show(at, &format!("Not moved: {}", escape(&e.to_string())), &rows);
            }
        }
    }

    fn card(&mut self, at: Option<i64>, sid: &str) {
        let Some(v) = self.view(sid) else {
            self.show(at, "That session no longer exists.", &vec![vec![btn("Sessions", "ls", "", "")]]);
            return;
        };
        // Opening a running session is choosing to work in it: messages go there from now on.
        if v.alive {
            self.focus = Some((sid.to_string(), Instant::now()));
        }
        let now = now_secs();
        let usage_line = self
            .ctx
            .cfg
            .accounts
            .iter()
            .find(|a| a.name == v.meta.account)
            .map(|a| crate::limits::usage_of(&self.ctx, a, now).line(now))
            .unwrap_or_default();
        let mut text = format!(
            "<b>{}</b>{} · {}\n<code>{}</code>\n{}\n",
            escape(&v.tag()),
            if v.meta.headless { " · headless" } else { "" },
            escape(&v.status.label()),
            escape(&short_path(Path::new(&v.meta.cwd))),
            escape(&usage_line)
        );
        if v.alive {
            text.push_str(&format!(
                "Model: {} · Mode: {}\n",
                escape(v.model.as_deref().unwrap_or("not known yet")),
                escape(&control::mode(&self.ctx, &v).unwrap_or_else(|| "not known yet".to_string()))
            ));
        }
        if let Some(pending) = &v.pending {
            text.push_str(&format!("Waiting for: {}\n", escape(pending)));
        }
        if let Some(result) = &v.last_result {
            text.push_str(&format!("\n{}", escape(&head(result, 500))));
        }
        if v.alive {
            text.push_str("\n\n<i>Messages go here.</i>");
        }
        let mut rows: Rows = Vec::new();
        // It can go on under another account (`clb move`).
        let movable = !v.meta.headless && v.resume_id().is_some();
        if v.alive || self.ctx.tmux().has_session(&v.meta.tmux_name()) {
            rows.push(vec![btn("Screen", "sc", sid, ""), btn("/ Commands", "hc", sid, ""), btn("@ Files", "hf", sid, "")]);
            rows.push(vec![btn("Full result", "fr", sid, ""), btn("Stop turn", "cx", sid, ""), btn("Close", "cl", sid, "")]);
            if v.alive {
                let mut row = vec![btn("Model", "ml", sid, ""), btn("Next mode", "md", sid, "")];
                if movable {
                    row.push(btn("Move", "mv", sid, ""));
                }
                rows.push(row);
            }
        } else {
            // An ended session: read its result, open it again, or forget it.
            let mut row = vec![btn("Full result", "fr", sid, "")];
            if v.resume_id().is_some() {
                row.insert(0, btn("Resume", "rs", sid, ""));
            }
            if movable {
                row.push(btn("Move", "mv", sid, ""));
            }
            row.push(btn("Forget", "fg", sid, ""));
            rows.push(row);
        }
        rows.push(vec![btn("Rename", "rn", sid, ""), btn("Refresh", "s", sid, ""), btn("Sessions", "ls", "", "")]);
        let id = self.show(at, &text, &rows);
        self.remember(id, sid);
    }

    fn accounts(&mut self, at: Option<i64>) {
        let now = now_secs();
        let views = registry::list(&self.ctx, false);
        let mut text = String::from("<b>Accounts</b>\n");
        let limits = crate::limits::load(&self.ctx);
        if self.ctx.cfg.shown().next().is_none() {
            text.push_str("\nNo account is shown in clb. <i>All accounts</i> lists every one on the Mac.\n");
        }
        for a in self.ctx.cfg.shown() {
            let u = crate::limits::usage_of(&self.ctx, a, now);
            let n = views.iter().filter(|v| v.meta.account == a.name).count();
            // An account that pays per use: what it spent, and what is left of its credit.
            let numbers = if a.headless && u.five_hour.is_none() && u.seven_day.is_none() { crate::credit::spent(&self.ctx, &a.name).line() } else { u.line(now) };
            text.push_str(&format!("\n<b>{}</b> · {n} session(s)\n{}\n", escape(&a.name), escape(&numbers)));
            // The Fable models' own weekly limit, as last read off Claude's /usage screen.
            if let Some((read, bar)) = limits.get(&a.name).and_then(|read| crate::limits::fable(&read.bars).map(|bar| (read, bar))) {
                let resets = bar.resets_at.filter(|&at| at > now).map(|at| format!(" · resets in {}", crate::util::fmt_dur(at - now))).unwrap_or_default();
                text.push_str(&format!("Fable week {:.0}%{resets} · read {} ago\n", bar.pct, crate::util::fmt_dur(now.saturating_sub(read.read_at))));
            }
        }
        let hidden = self.ctx.cfg.accounts.iter().filter(|a| a.hidden).count();
        if hidden > 0 {
            text.push_str(&format!("\n<i>{hidden} hidden: see All accounts.</i>"));
        }
        let rows: Rows = vec![
            vec![btn("All accounts: show / hide", "aa", "", ""), btn("New account", "an", "", ""), btn("New Codex", "acx", "", "")],
            vec![btn("New session", "n", "", ""), btn("Menu", "m", "", "")],
        ];
        self.show(at, &text, &rows);
    }

    /// Every Claude account on the Mac (`clb accounts --all`): shown in clb or not, its command,
    /// folder and login. A button per account shows or hides it.
    fn all_accounts(&mut self, at: Option<i64>, note: &str) {
        let found = accounts::all(&self.ctx.cfg);
        let logins = accounts::logins(&self.ctx.cfg, &found);
        let views = registry::list(&self.ctx, false);
        let mut text = String::from("<b>Claude accounts on the Mac</b>\n✅ shown in clb · ⬜ hidden. Tap one to switch it.\n");
        let mut rows: Rows = Vec::new();
        let mut buttons: Vec<(String, String)> = Vec::new();
        for (f, login) in found.iter().zip(&logins) {
            let mark = if f.shown() { "✅" } else { "⬜" };
            let running = views.iter().filter(|v| v.alive && f.in_config && v.meta.account == f.name).count();
            let command = f.command.as_deref().map(|c| format!(" · <code>{}</code>", escape(c))).unwrap_or_default();
            let mut line = if f.exists { login.line() } else { "never used".to_string() };
            if running > 0 {
                line.push_str(&format!(" · {running} running"));
            }
            text.push_str(&format!("\n{mark} <b>{}</b>{command} · <code>{}</code>\n      {}", escape(&f.name), escape(&f.folder()), escape(&line)));
            if f.name.len() <= NAME_IN_BUTTON {
                buttons.push((format!("{mark} {}", f.name), data("at", "", 0, &f.name)));
                if login.logged_in != Some(true) {
                    rows.push(vec![(format!("🔑 Log in {} on the Mac", f.name), data("al", "", 0, &f.name))]);
                }
            }
        }
        if found.is_empty() {
            text.push_str("\nNo Claude account was found on the Mac.");
        }
        if !note.is_empty() {
            text.push_str(&format!("\n\n{note}"));
        }
        let mut grid: Rows = buttons.chunks(2).map(|pair| pair.to_vec()).collect();
        grid.extend(rows);
        grid.push(vec![btn("New account", "an", "", ""), btn("New Codex", "acx", "", ""), btn("Check again", "aa", "", "")]);
        grid.push(vec![btn("Accounts", "ac", "", ""), btn("Menu", "m", "", "")]);
        self.show(at, &text, &grid);
    }

    /// "New account": the name it gets (the next free claudeN, or the one sent), its folder and
    /// its shell command, to confirm.
    fn account_new(&mut self, at: Option<i64>, typed: Option<&str>) {
        let name = match typed {
            Some(n) => n.trim().to_string(),
            None => accounts::next_for(&self.ctx.cfg, self.new_provider),
        };
        if !accounts::valid_name(&name) {
            self.wizard.awaiting = Awaiting::AccountName;
            let rows: Rows = vec![vec![btn("Cancel", "aa", "", "")]];
            self.say(&format!("<code>{}</code> cannot be a name: a letter, then letters, digits, - or _. Send another one.", escape(&name)), Some(&rows));
            return;
        }
        let home = crate::util::home_dir();
        let folder = short_path(&accounts::folder_for(&home, &name, self.new_provider));
        let command = match shell::rc_file(&home) {
            Some(rc) => format!("the command <code>{}</code> in <code>{}</code>", escape(&name), escape(&short_path(&rc))),
            None => "no shell command (clb writes them for zsh and bash only)".to_string(),
        };
        self.new_account = Some(name.clone());
        let rows: Rows = vec![vec![btn(&format!("Create {name}"), "ay", "", ""), btn("Another name", "ao", "", "")], vec![btn("Cancel", "aa", "", "")]];
        self.show(
            at,
            &format!("<b>New account</b> · <b>{}</b>\nIts own config folder <code>{}</code>, {command}, and a place in clb. Nothing is logged in yet: that comes next, on the Mac.", escape(&name), escape(&folder)),
            &rows,
        );
    }

    fn account_create(&mut self, at: Option<i64>, name: Option<&str>) {
        let Some(name) = name else {
            return self.account_new(at, None);
        };
        let write_command = shell::rc_file(&crate::util::home_dir()).is_some();
        match accounts::create(&self.ctx, Some(name), None, write_command, self.new_provider) {
            Ok(made) => {
                self.reload_config();
                let a = &made.account;
                let command = match &made.command {
                    Some((c, Some(rc))) => format!("\nThe command <code>{}</code> is in <code>{}</code> (a new terminal has it).", escape(c), escape(&short_path(rc))),
                    Some((c, None)) => format!("\nThe command <code>{}</code> runs it already.", escape(c)),
                    None => String::new(),
                };
                let command = command + &made.feed.note(&a.name).map(|n| format!("\n{}", escape(&n))).unwrap_or_default();
                let rows: Rows = vec![
                    vec![(format!("🔑 Log in {} on the Mac", a.name), data("al", "", 0, &a.name))],
                    vec![btn("All accounts", "aa", "", ""), btn("Menu", "m", "", "")],
                ];
                self.show(
                    at,
                    &format!(
                        "<b>{}</b> is added, with its own folder <code>{}</code>.{command}\n\nLog in to it next. Claude's login opens in a Terminal window on the Mac and goes on in the browser there.",
                        escape(&a.name),
                        escape(&short_path(Path::new(&a.config_dir)))
                    ),
                    &rows,
                );
            }
            Err(e) => {
                let rows: Rows = vec![vec![btn("Another name", "ao", "", ""), btn("All accounts", "aa", "", "")]];
                self.show(at, &format!("Not added: {}", escape(&e.to_string())), &rows);
            }
        }
    }

    fn others(&mut self) {
        let views = registry::list(&self.ctx, false);
        let found = agents::others(&self.ctx, &views);
        let mut text = String::from("<b>Not started by clb</b> · view only\n");
        if found.is_empty() {
            text.push_str("\nNone.");
        }
        for (account, a) in found.iter().take(30) {
            text.push_str(&format!(
                "\n{} · {} · {}",
                escape(account),
                escape(&a.status),
                escape(&short_path(Path::new(&a.cwd)))
            ));
        }
        let rows: Rows = vec![vec![btn("Sessions", "ls", "", ""), btn("Menu", "m", "", "")]];
        self.say(&head(&text, 3900), Some(&rows));
    }

    fn focus_on(&mut self, sid: &str) -> String {
        match self.view(sid) {
            Some(v) if v.alive => {
                self.focus = Some((sid.to_string(), Instant::now()));
                let id = self.say(&format!("Working in <b>{}</b>.", escape(&v.tag())), None);
                self.remember(id, sid);
                "focused".into()
            }
            _ => "that session is not running".into(),
        }
    }

    fn screen_with(&mut self, sid: &str, note: &str, edit: Option<i64>, extra: Option<(String, String)>) {
        self.screen_view(sid, note, edit, extra, false)
    }

    /// A session's screen, with buttons under it: the open dialog's own choices in Claude's words,
    /// the common keys, and (with `all_keys`) every key.
    fn screen_view(&mut self, sid: &str, note: &str, edit: Option<i64>, extra: Option<(String, String)>, all_keys: bool) {
        self.screen_page(sid, note, edit, extra, all_keys, 0)
    }

    /// `back`: how many lines further up in the terminal's earlier lines the shown page ends.
    fn screen_page(&mut self, sid: &str, note: &str, edit: Option<i64>, extra: Option<(String, String)>, all_keys: bool, back: u32) {
        let Some(v) = self.view(sid) else {
            self.say("That session no longer exists.", None);
            return;
        };
        let tag = escape(&v.tag());
        if !self.ctx.tmux().has_session(&v.meta.tmux_name()) {
            self.say(&format!("<b>{tag}</b> has ended."), Some(&vec![vec![btn("Session", "s", sid, "")]]));
            return;
        }
        let pane = self.ctx.tmux().panes().get(&v.meta.tmux_name()).cloned();
        let scroll = Scroll {
            fullscreen: pane.as_ref().map_or(false, |p| p.alternate && !p.dead),
            kept: pane.as_ref().map_or(0, |p| p.history),
            back: back.min(pane.as_ref().map_or(0, |p| p.history)),
        };
        let (whole, shown) = match screen::page(&self.ctx, &v.meta.tmux_name(), scroll.back, self.ctx.cfg.rows as usize) {
            Ok(text) => (text.clone(), screen::tail(&text, SCREEN_BUDGET)),
            Err(e) => (String::new(), format!("(the screen could not be read: {e})")),
        };
        // A dialog: one reported by Claude, or one of its own lists (models, …). Only the screen
        // itself has one, not a page of earlier lines.
        let open = scroll.back == 0 && (v.status.is_waiting() || dialog::looks_open(&whole));
        let found = if open { dialog::read(&whole) } else { dialog::Dialog::default() };
        let mut text = format!("<b>{tag}</b> · {}", escape(&v.status.label()));
        if scroll.back > 0 {
            text.push_str(&format!(" · {} of {} earlier lines up", scroll.back, scroll.kept));
        }
        if let Some(pending) = &v.pending {
            text.push_str(&format!("\n{}", escape(pending)));
        }
        if !note.is_empty() {
            text.push_str(&format!("\n<i>{}</i>", escape(&head(note, 300))));
        }
        text.push_str(&format!("\n{}", pre(if shown.is_empty() { "(empty screen)" } else { &shown })));
        if found.own_answer.is_some() {
            text.push_str("\nTap a choice, or send your own answer.");
        } else if !found.choices.is_empty() {
            text.push_str("\nTap a choice.");
        }
        let mut rows = screen_keys(sid, v.dialog_seq, &found.choices, all_keys, scroll);
        if let Some(button) = extra {
            rows.insert(0, vec![button]);
        }
        let id = self.show(edit, &text, &rows);
        self.remember(id, sid);
    }

    /// What Claude suggests for a `/command` or an `@file`, as buttons.
    fn hints_view(&mut self, at: Option<i64>, sid: &str, word: &str) {
        self.hints_list(at, sid, word, false)
    }

    /// With `more`: further down Claude's list (it shows about five rows at a time).
    fn hints_list(&mut self, at: Option<i64>, sid: &str, word: &str, more: bool) {
        let tag = self.view(sid).map(|v| v.tag()).unwrap_or_else(|| sid.to_string());
        let kind = if word.starts_with('@') { '@' } else { '/' };
        let cancel: Rows = vec![vec![btn("Back to the session", "s", sid, "")]];
        let found = match hints::fetch(&self.ctx, sid, word, "telegram", more) {
            Ok(found) => found,
            Err(e) => {
                self.show(at, &format!("<b>{}</b> · no hints: {}", escape(&tag), escape(&e.to_string())), &cancel);
                return;
            }
        };
        let found: Vec<hints::Hint> = found.into_iter().filter(|h| h.kind != "other").collect();
        let mut rows: Rows = found
            .iter()
            .enumerate()
            .map(|(i, h)| {
                let label = if kind == '@' { format!("@{}", h.value) } else if h.description.is_empty() { h.value.clone() } else { format!("{} — {}", h.value, h.description) };
                vec![(crate::util::truncate(&label, 60), data("hx", sid, 0, &i.to_string()))]
            })
            .collect();
        if !more && found.len() >= 2 {
            rows.push(vec![btn("More…", "hm", sid, "")]);
        }
        rows.extend(cancel);
        let none = if found.is_empty() { "\nNothing." } else { "" };
        let text = format!("<b>{}</b> · what Claude suggests for <code>{}</code>{none}\n<i>Send letters to search.</i>", escape(&tag), escape(word));
        self.hinted = (sid.to_string(), word.to_string(), found);
        self.hinting = Some((sid.to_string(), kind, Instant::now()));
        self.show(at, &text, &rows);
    }

    /// One of the suggestion buttons was tapped.
    fn take_hint(&mut self, at: Option<i64>, sid: &str, index: &str) -> String {
        let hint = index.parse::<usize>().ok().and_then(|i| self.hinted.2.get(i).cloned()).filter(|_| self.hinted.0 == sid);
        let Some(hint) = hint else {
            self.show(at, "That list is out of date. Open it again from the session.", &vec![vec![btn("Back to the session", "s", sid, "")]]);
            return String::new();
        };
        if hint.kind == "command" {
            self.hinting = None;
            self.type_into(sid, &hint.value, false);
            return format!("{} sent", hint.value);
        }
        if hint.value.ends_with('/') {
            // A folder: what is inside it.
            self.hints_view(at, sid, &format!("@{}", hint.value));
            return String::new();
        }
        self.hinting = None;
        let path = format!("@{}", hint.value);
        self.attach = Some((sid.to_string(), path.clone(), Instant::now()));
        let tag = self.view(sid).map(|v| v.tag()).unwrap_or_else(|| sid.to_string());
        let rows: Rows = vec![vec![btn("Do not use it", "ha", sid, ""), btn("Back to the session", "s", sid, "")]];
        self.show(
            at,
            &format!(
                "<code>{}</code> goes in front of your next message to <b>{}</b>.",
                escape(&path),
                escape(&tag)
            ),
            &rows,
        );
        String::new()
    }

    /// A button of a dialog whose choices have no numbers: `place.label-number`.
    fn pick(&mut self, p: &Press, at: Option<i64>) -> String {
        let Some(v) = self.view(&p.sid) else { return "that session no longer exists".into() };
        let parts = p.arg.split_once('.').and_then(|(n, h)| Some((n.parse::<usize>().ok()?, u16::from_str_radix(h, 16).ok()?)));
        let Some((number, made_for)) = parts else { return "unknown button".into() };
        if v.dialog_seq != p.bind {
            self.screen_with(&p.sid, "Out of date, nothing picked. Now:", at, None);
            return "out of date: nothing was picked".into();
        }
        match input::choose(&self.ctx, &p.sid, number, Some(made_for), "telegram") {
            Ok(label) => {
                self.touch(&p.sid);
                self.later(900, &p.sid, "", at);
                head(&format!("picked: {label}"), 180)
            }
            Err(e) => {
                self.screen_with(&p.sid, &e.to_string(), at, None);
                String::new()
            }
        }
    }

    fn key(&mut self, p: &Press, at: Option<i64>) -> String {
        let Some(key) = Key::parse(&p.arg) else { return "unknown key".into() };
        let Some(v) = self.view(&p.sid) else { return "that session no longer exists".into() };
        if v.dialog_seq != p.bind {
            // Something opened or finished since these buttons were shown. Press nothing.
            self.screen_with(&p.sid, "Out of date, nothing pressed. Now:", at, None);
            return "out of date: nothing was pressed".into();
        }
        match input::send_key(&self.ctx, &p.sid, key, "telegram") {
            Ok(()) => {
                self.touch(&p.sid);
                self.later(500, &p.sid, "", at);
                format!("pressed {}", key.label())
            }
            Err(e) => head(&e.to_string(), 180),
        }
    }

    fn full_result(&mut self, sid: &str) {
        let Some(v) = self.view(sid) else { return };
        let tag = v.tag();
        let Some(result) = v.last_result else {
            self.say("No result yet.", None);
            return;
        };
        // With a table in it: as a rich message, in which Telegram draws the table.
        if crate::table::has_table(&result) {
            if let Some(id) = self.rich(&format!("**{}**\n\n{result}", md_escape(&tag)), None) {
                self.remember(id, sid);
                return;
            }
        }
        let parts = chunks(&result, 3800);
        let total = parts.len();
        for (i, part) in parts.into_iter().enumerate() {
            let text = if total > 1 && i == 0 { format!("[{tag}] part 1 of {total}\n\n{part}") } else { part };
            // Plain text: the result is shown exactly as Claude wrote it.
            let id = self.send(&head(&text, 4090), false, None);
            self.remember(id, sid);
        }
    }

    fn close(&mut self, at: Option<i64>, sid: &str) {
        let tag = self.view(sid).map(|v| v.tag()).unwrap_or_else(|| sid.to_string());
        self.alive.remove(sid);
        let outcome = match close::close(&self.ctx, sid, "telegram") {
            Ok(done) if !done.gone => "could NOT be stopped. Check it on the Mac".to_string(),
            Ok(done) if done.forced => "is closed (it did not leave by itself and was stopped)".to_string(),
            Ok(_) => "is closed".to_string(),
            Err(e) => format!("could not be closed: {e}"),
        };
        if self.focused().as_deref() == Some(sid) {
            self.focus = None;
        }
        let rows: Rows = vec![vec![btn("Sessions", "ls", "", ""), btn("Menu", "m", "", "")]];
        self.show(at, &format!("<b>{}</b> {}.", escape(&tag), escape(&outcome)), &rows);
    }

    // ---- new session ---------------------------------------------------------------------------

    fn wizard_start(&mut self, at: Option<i64>) {
        self.wizard = Wizard::default();
        // Folders used from the terminal or the web page since the last time are offered too.
        let mut recent = crate::recent::load(&self.ctx);
        for path in &self.recent {
            if !recent.contains(path) {
                recent.push(path.clone());
            }
        }
        recent.truncate(8);
        self.recent = recent;
        let now = now_secs();
        let mut rows: Rows = Vec::new();
        // Config order, always: the list is not sorted by usage and nothing is preselected. Hidden
        // accounts are not offered.
        self.pickable = self.ctx.cfg.shown().map(|a| a.name.clone()).collect();
        for (i, a) in self.ctx.cfg.shown().enumerate() {
            let u = crate::limits::usage_of(&self.ctx, a, now);
            rows.push(vec![(format!("{} — {}", a.name, u.short()), data("na", "", 0, &i.to_string()))]);
        }
        if self.pickable.is_empty() {
            rows.push(vec![btn("No account is shown: All accounts", "aa", "", "")]);
        }
        rows.push(vec![btn("Cancel", "nx", "", "")]);
        self.show(at, "<b>New session</b>\nWhich account?", &rows);
    }

    fn wizard_account(&mut self, at: Option<i64>, arg: &str) {
        let Some(account) = arg.parse::<usize>().ok().and_then(|i| self.pickable.get(i)).cloned() else {
            return self.wizard_start(at);
        };
        self.wizard.account = Some(account.clone());
        self.saved = crate::folders::load(&self.ctx);
        let mut rows: Rows = Vec::new();
        // The chosen workspace's own folder first (a group of the user's own has no folder).
        if let Some(space) = self.current_workspace(&registry::list(&self.ctx, false)).filter(|w| !w.group) {
            rows.push(vec![(format!("▣ {} · this workspace", one_line(&space.name, 30)), data("nw", "", 0, ""))]);
        }
        // Saved folders first, by name; then the folders used most recently.
        for (i, folder) in self.saved.iter().enumerate() {
            rows.push(vec![(format!("★ {} — {}", folder.name, one_line(&short_path(Path::new(&folder.path)), 30)), data("nv", "", 0, &i.to_string()))]);
        }
        for (i, path) in self.recent.iter().enumerate() {
            if self.saved.iter().any(|f| &f.path == path) {
                continue;
            }
            rows.push(vec![(one_line(&short_path(Path::new(path)), 44), data("np", "", 0, &i.to_string()))]);
        }
        rows.push(vec![btn("Type a path or a name", "nt", "", ""), btn("Cancel", "nx", "", "")]);
        self.show(at, &format!("<b>New session</b> · <b>{}</b>\nWhich folder?", escape(&account)), &rows);
    }

    fn wizard_confirm(&mut self, at: Option<i64>) {
        let account = self.wizard.account.clone().unwrap_or_default();
        let path = self.wizard.path.clone().unwrap_or_default();
        let saved = self.wizard.label.as_ref().map(|name| format!("★ <b>{}</b> · ", escape(name))).unwrap_or_default();
        let flags = if self.wizard.flags.is_empty() { String::new() } else { format!("\nFlags: <code>{}</code>", escape(&self.wizard.flags.join(" "))) };
        let rows: Rows = vec![
            vec![btn("Start", "ns", "", ""), btn("Folders inside", "nb", "", "")],
            // An earlier Claude conversation of this folder instead of a new one.
            vec![btn("Continue the last one", "nc", "", ""), btn("Pick an earlier one", "nk", "", "")],
            vec![btn("Add flags", "nf", "", ""), btn("Cancel", "nx", "", "")],
        ];
        self.show(
            at,
            &format!("Start a session under <b>{}</b> in {saved}<code>{}</code>?{flags}", escape(&account), escape(&short_path(Path::new(&path)))),
            &rows,
        );
    }

    /// Show the folders inside the chosen folder, to go one level deeper (or back up) by button.
    fn wizard_browse(&mut self, at: Option<i64>) {
        let Some(path) = self.wizard.path.clone() else { return self.wizard_start(at) };
        const SHOWN: usize = 24;
        let (found, total) = crate::folders::children(Path::new(&path), SHOWN);
        self.browse = found.iter().map(|p| p.display().to_string()).collect();
        let mut rows: Rows = Vec::new();
        let buttons: Vec<(String, String)> = found
            .iter()
            .enumerate()
            .map(|(i, p)| (one_line(&p.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default(), 28), data("nd", "", 0, &i.to_string())))
            .collect();
        for pair in buttons.chunks(2) {
            rows.push(pair.to_vec());
        }
        let mut last = vec![btn("Use this folder", "nu", "", "")];
        if Path::new(&path).parent().is_some() {
            last.push(btn("Up", "nq", "", ""));
        }
        last.push(btn("Cancel", "nx", "", ""));
        rows.push(last);
        let count = match total {
            0 => "There are no folders inside it.".to_string(),
            n if n > SHOWN => format!("{n} folders are inside it; the first {SHOWN} are shown."),
            1 => "1 folder is inside it.".to_string(),
            n => format!("{n} folders are inside it."),
        };
        self.show(at, &format!("<b>New session</b> · folder\n<code>{}</code>\n{count}", escape(&short_path(Path::new(&path)))), &rows);
    }

    /// Take a folder from what was typed or chosen: a path, a saved name, or a name and a folder inside it.
    fn wizard_path(&mut self, typed: &str, at: Option<i64>) {
        if self.wizard.account.is_none() {
            return self.wizard_start(at);
        }
        match launch::resolve_dir(&self.ctx, typed) {
            Ok((dir, saved)) => {
                self.wizard.path = Some(dir.display().to_string());
                self.wizard.label = saved;
                self.wizard.awaiting = Awaiting::Nothing;
                self.wizard_confirm(at);
            }
            Err(e) => {
                self.wizard.awaiting = Awaiting::Path;
                let rows: Rows = vec![vec![btn("Cancel", "nx", "", "")]];
                self.say(&format!("{}. Send another path or a saved name.", escape(&e.to_string())), Some(&rows));
            }
        }
    }

    fn wizard_flags(&mut self, typed: &str) {
        let flags: Vec<String> = typed.split_whitespace().map(str::to_string).collect();
        match launch::check_flags(&flags, true) {
            Ok(()) => {
                self.wizard.flags = flags;
                self.wizard.awaiting = Awaiting::Nothing;
                self.wizard_confirm(None);
            }
            Err(e) => {
                let rows: Rows = vec![vec![btn("Cancel", "nx", "", "")]];
                self.say(&format!("{}. Send other flags.", escape(&e.to_string())), Some(&rows));
            }
        }
    }

    fn wizard_launch(&mut self, at: Option<i64>, mode: &str) {
        let (Some(account), Some(path)) = (self.wizard.account.clone(), self.wizard.path.clone()) else {
            return self.menu(at);
        };
        let mut flags = std::mem::take(&mut self.wizard.flags);
        flags.extend(launch::conversation_flags(mode).unwrap_or_default());
        let first_screen = match mode {
            "pick" => "Choose a conversation (↑ ↓, Enter).",
            "continue" => "The last conversation, continued.",
            _ => "Its first screen:",
        };
        // A saved folder is started by its name, so the session is listed under that name.
        let path = self.wizard.label.clone().unwrap_or(path);
        self.wizard = Wizard::default();
        let request = launch::NewSession { account: &account, path: &path, name: None, claude_args: &flags, origin: "telegram", allow_risky: false, headless: false, prompt: None };
        match launch::launch(&self.ctx, request) {
            Ok(meta) => {
                eprintln!("started session {} ({})", meta.id, meta.account);
                self.focus = Some((meta.id.clone(), Instant::now()));
                self.alive.insert(meta.id.clone());
                // The first screen is sent below, so the "still starting" notice is not needed.
                self.flagged.insert(meta.id.clone());
                let rows: Rows = vec![vec![btn("Screen", "sc", &meta.id, ""), btn("Session", "s", &meta.id, "")]];
                let id = self.show(
                    at,
                    &format!("Started <b>{}</b> in <code>{}</code>.", escape(&meta.tag()), escape(&short_path(Path::new(&meta.cwd)))),
                    &rows,
                );
                self.remember(id, &meta.id);
                self.later(3500, &meta.id, first_screen, None);
            }
            Err(e) => {
                let rows: Rows = vec![vec![btn("Menu", "m", "", "")]];
                self.show(at, &format!("Could not start: {}", escape(&e.to_string())), &rows);
            }
        }
    }

    // ---- what the bot sends by itself ----------------------------------------------------------

    /// Called a few times a second: report what happened in the sessions since the last call.
    pub fn tick(&mut self) {
        self.reload_config();
        let fresh = self.cache.refresh(&self.ctx);
        if self.ctx.paths.lock_flag().exists() {
            self.delayed.clear();
            return;
        }
        // With nothing new and nothing due, looking at the sessions about once a second is enough.
        let due_now = self.delayed.iter().any(|d| d.due <= Instant::now());
        if fresh.is_empty() && !due_now && self.last_scan.elapsed() < Duration::from_millis(1200) {
            return;
        }
        self.last_scan = Instant::now();
        let views = self.cache.views(&self.ctx, true);
        for (sid, event) in &fresh {
            if event.src != "hook" {
                continue;
            }
            let Some(v) = views.iter().find(|v| &v.meta.id == sid) else { continue };
            // Someone is sitting at this session on the Mac; they can see it themselves.
            if v.attached {
                continue;
            }
            self.on_event(v, event);
        }
        for v in &views {
            if v.status == Status::NeedsAttention && !v.attached && self.flagged.insert(v.meta.id.clone()) {
                self.later(0, &v.meta.id, "Not started yet. It probably asks about the folder:", None);
            }
        }
        self.refresh_board(&views);
        self.refresh_live(&views);
        self.offer_suggestions(&views);
        let alive_now: HashSet<String> = views.iter().filter(|v| v.alive).map(|v| v.meta.id.clone()).collect();
        let ended: Vec<String> = self.alive.difference(&alive_now).cloned().collect();
        for sid in ended {
            if let Some(v) = views.iter().find(|v| v.meta.id == sid) {
                let why = match &v.status {
                    Status::Error(e) => format!("stopped: {e}"),
                    _ => "has ended".to_string(),
                };
                let rows: Rows = vec![vec![btn("Session", "s", &sid, ""), btn("Sessions", "ls", "", "")]];
                self.say(&format!("<b>{}</b> {}.", escape(&v.tag()), escape(&why)), Some(&rows));
            }
            if self.focused().as_deref() == Some(sid.as_str()) {
                self.focus = None;
            }
        }
        self.alive = alive_now;

        let now = Instant::now();
        let (due, waiting): (Vec<Delayed>, Vec<Delayed>) = std::mem::take(&mut self.delayed).into_iter().partition(|d| d.due <= now);
        self.delayed = waiting;
        for d in due {
            self.screen_with(&d.sid, &d.note, d.edit, None);
        }

        // An interrupted turn or an open picker fires no hook; the CLI's own list knows.
        let active = views.iter().any(|v| v.alive && matches!(v.status, Status::Busy | Status::Waiting(_)));
        if active && self.last_probe.elapsed() > PROBE_EVERY {
            agents::reconcile(&self.ctx, &views, true);
            self.last_probe = Instant::now();
        }
    }

    fn on_event(&mut self, v: &SessionView, event: &Event) {
        let sid = v.meta.id.clone();
        let tag = escape(&v.tag());
        match event.event.as_str() {
            "Stop" => {
                let result = event.str("last_assistant_message").unwrap_or("");
                // Claude's suggested next prompt shows up some seconds after a turn.
                self.suggest_due.retain(|(s, _, _)| s != &sid);
                self.suggest_due.push((sid.clone(), Instant::now() + Duration::from_secs(8), 4));
                // A result with a table: as a rich message, in which Telegram draws the table.
                if crate::table::has_table(result) {
                    let rows: Rows = vec![vec![btn("Screen", "sc", &sid, ""), btn("Session", "s", &sid, "")]];
                    if let Some(id) = self.rich(&format!("**{}** · done\n\n{result}", md_escape(&v.tag())), Some(&rows)) {
                        self.remember(id, &sid);
                        return;
                    }
                }
                let shown = head(result, RESULT_HEAD);
                let mut row = vec![btn("Screen", "sc", &sid, ""), btn("Session", "s", &sid, "")];
                let mut text = if result.trim().is_empty() {
                    format!("<b>{tag}</b> · done (no text)")
                } else {
                    // (An ordinary message cannot hold a table: it is drawn with fixed-width text.)
                    format!("<b>{tag}</b> · done\n\n{}", tables_html(&shown))
                };
                let more = result.chars().count().saturating_sub(shown.chars().count());
                if more > 0 {
                    text.push_str(&format!("\n\n… {more} more characters"));
                    row.insert(0, btn("Full result", "fr", &sid, ""));
                }
                let id = self.say(&text, Some(&vec![row]));
                self.remember(id, &sid);
            }
            "StopFailure" => {
                let error = event.str("error").unwrap_or("unknown error");
                let rows: Rows = vec![vec![btn("Screen", "sc", &sid, ""), btn("Session", "s", &sid, "")]];
                let id = self.say(&format!("<b>{tag}</b> · the turn failed: {}", escape(error)), Some(&rows));
                self.remember(id, &sid);
            }
            // (A question is reported as a permission request too; it is announced as a question.)
            "PermissionRequest" if event.str("tool_name") != Some("AskUserQuestion") => {
                self.later(700, &sid, "Claude asks for permission.", None)
            }
            "PreToolUse" if event.str("tool_name") == Some("AskUserQuestion") => {
                self.later(700, &sid, "Claude asks a question.", None)
            }
            _ => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_overview_has_one_narrow_row_per_session() {
        use crate::state::SessionMeta;
        let view = |id: &str, account: &str, name: &str, status: Status| SessionView {
            name: name.to_string(),
            named_by: "claude",
            meta: SessionMeta { id: id.into(), account: account.into(), config_dir: String::new(), cwd: "/p".into(), name: "p".into(), argv: vec![], created_at: 0, origin: "local".into(), headless: false },
            status,
            alive: true,
            pid: Some(1),
            attached: false,
            claude_ids: vec![],
            last_prompt: None,
            last_result: None,
            last_result_ts: 0,
            pending: None,
            dialog_seq: 0,
            last_ts: 0,
            model: None,
            permission_mode: None,
        };
        let rows = board_rows(&[
            view("my42", "claude4", "Fix the login test on the payment page", Status::Busy),
            view("k3f9", "claude3", "shop-api", Status::Waiting("permission".into())),
            view("ab12", "claude", "رزومه", Status::Idle),
            view("zz99", "a-very-long-account", "x", Status::NeedsAttention),
        ]);
        let lines: Vec<&str> = rows.lines().collect();
        assert_eq!(lines[0], "busy     my42 claude4 Fix the login t…");
        assert_eq!(lines[1], "waiting  k3f9 claude3 shop-api");
        assert_eq!(lines[2], "idle     ab12 claude  رزومه");
        assert_eq!(lines[3], "look!    zz99 a-very… x");
        assert!(lines.iter().all(|l| l.chars().count() <= 38), "a row fits a phone's width");
        assert_eq!(board_rows(&[]), "");
    }

    #[test]
    fn head_counts_the_way_telegram_does() {
        assert_eq!(head("hello", 3), "hel");
        assert_eq!(head("🙂🙂🙂", 4), "🙂🙂");
        assert_eq!(head("سلام", 10), "سلام");
    }
}
