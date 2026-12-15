//! `clb ui`: the full-screen list. Accounts with their usage on top, the sessions on the left, a
//! live look at the selected session's screen on the right.

use crate::config::Ctx;
use crate::state::{SessionView, Status};
use crate::usage::Usage;
use crate::util::{expand_tilde, fmt_dur, now_secs, one_line, short_path};
use crate::folders::{self, Folder};
use crate::{agents, cli, close, input, launch, naming, recent, registry, screen, usage};
use anyhow::Result;
use ratatui::crossterm::event::{self, DisableBracketedPaste, EnableBracketedPaste, Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use ratatui::crossterm::execute;
use ratatui::layout::{Constraint, Layout, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, List, ListItem, ListState, Paragraph};
use ratatui::{DefaultTerminal, Frame};
use std::path::Path;
use std::time::{Duration, Instant};

enum Mode {
    List,
    /// Choosing the account for a new session (the index in the config's order).
    PickAccount(usize),
    /// Typing the folder for a new session under this account.
    PathInput(String, String),
    /// Typing the name to save a folder under (account, folder, name).
    SaveFolder(String, String, String),
    /// Typing a message for this session.
    SendInput(String, String),
    ConfirmClose(String),
    /// Typing a new name for this session.
    Rename(String, String),
    ConfirmForget(String),
}

struct App {
    ctx: Ctx,
    cache: registry::Cache,
    views: Vec<SessionView>,
    selected: usize,
    preview: String,
    usages: Vec<(String, Usage)>,
    mode: Mode,
    message: String,
    refreshed: Instant,
    probed: Instant,
    /// What ↑ and ↓ offer while a folder is typed: saved folders, then recent ones.
    /// Each is (what goes in the box, what is shown in the list).
    choices: Vec<(String, String)>,
    choice: Option<usize>,
    /// Whether the list also shows the sessions that have ended (to read or resume them).
    show_ended: bool,
    /// When the config file was last read: an account shown or hidden elsewhere is seen here too.
    config_seen: Option<std::time::SystemTime>,
}

fn config_time(ctx: &Ctx) -> Option<std::time::SystemTime> {
    std::fs::metadata(ctx.paths.config()).and_then(|m| m.modified()).ok()
}

fn bar(pct: f64) -> String {
    let filled = ((pct / 10.0).round() as usize).min(10);
    format!("{}{}", "█".repeat(filled), "░".repeat(10 - filled))
}

fn usage_color(pct: f64) -> Color {
    if pct >= 90.0 {
        Color::Red
    } else if pct >= 70.0 {
        Color::Yellow
    } else {
        Color::Green
    }
}

fn status_color(status: &Status) -> Color {
    match status {
        Status::Busy | Status::Background(_) => Color::Cyan,
        Status::Waiting(_) | Status::NeedsAttention => Color::Yellow,
        Status::Error(_) => Color::Red,
        Status::Running => Color::Cyan,
        Status::Idle => Color::Green,
        Status::Starting | Status::Exited => Color::DarkGray,
    }
}

fn common_prefix(names: &[String]) -> String {
    let mut common = names.first().cloned().unwrap_or_default();
    for name in names {
        common = common.chars().zip(name.chars()).take_while(|(a, b)| a == b).map(|(a, _)| a).collect();
    }
    common
}

/// Complete a typed folder as far as possible (like Tab in a shell): a saved name, or a path on
/// disk, which may begin with a saved name.
fn complete_dir(typed: &str, saved: &[Folder]) -> String {
    if !typed.is_empty() && !typed.starts_with(['/', '~', '.']) {
        match typed.split_once('/') {
            None => {
                let names: Vec<String> = saved.iter().map(|f| f.name.clone()).filter(|n| n.starts_with(typed)).collect();
                return match names.len() {
                    0 => typed.to_string(),
                    // The whole name: the next Tab looks inside the folder.
                    1 => format!("{}/", names[0]),
                    _ => common_prefix(&names),
                };
            }
            Some((first, _)) if saved.iter().any(|f| f.name == first) => {
                // Continue on disk; the box then shows the real path.
                let mut real = folders::expand(saved, typed).0.display().to_string();
                if typed.ends_with('/') {
                    real.push('/');
                }
                return complete_dir(&real, &[]);
            }
            Some(_) => {}
        }
    }
    let expanded = expand_tilde(typed);
    let (parent, prefix) = if typed.ends_with('/') {
        (expanded.clone(), String::new())
    } else {
        match (expanded.parent(), expanded.file_name()) {
            (Some(parent), Some(name)) => (parent.to_path_buf(), name.to_string_lossy().to_string()),
            _ => return typed.to_string(),
        }
    };
    let Ok(entries) = std::fs::read_dir(&parent) else { return typed.to_string() };
    let mut names: Vec<String> = entries
        .flatten()
        .filter(|e| e.path().is_dir())
        .map(|e| e.file_name().to_string_lossy().to_string())
        .filter(|n| n.starts_with(&prefix) && (prefix.starts_with('.') || !n.starts_with('.')))
        .collect();
    names.sort();
    if names.is_empty() {
        return typed.to_string();
    }
    let common = common_prefix(&names);
    if common.chars().count() <= prefix.chars().count() {
        return typed.to_string();
    }
    let mut done = parent.join(&common).display().to_string();
    if names.len() == 1 {
        done.push('/');
    }
    // Keep the `~` the user typed.
    if typed.starts_with('~') {
        let home = crate::util::home_dir().display().to_string();
        if let Some(rest) = done.strip_prefix(&home) {
            return format!("~{rest}");
        }
    }
    done
}

impl App {
    fn new(ctx: Ctx) -> App {
        let long_ago = Instant::now() - Duration::from_secs(3600);
        App {
            ctx,
            cache: registry::Cache::new(),
            views: Vec::new(),
            selected: 0,
            preview: String::new(),
            usages: Vec::new(),
            mode: Mode::List,
            message: String::new(),
            refreshed: long_ago,
            probed: Instant::now(),
            choices: Vec::new(),
            choice: None,
            show_ended: false,
            config_seen: None,
        }
    }

    /// The saved folders, then the folders used most recently, for the folder step.
    fn load_choices(&mut self) {
        let saved = folders::load(&self.ctx);
        let mut choices: Vec<(String, String)> = saved
            .iter()
            .map(|f| (f.name.clone(), format!("★ {:<14} {}", f.name, short_path(Path::new(&f.path)))))
            .collect();
        for path in recent::load(&self.ctx) {
            if !saved.iter().any(|f| f.path == path) {
                let short = short_path(Path::new(&path));
                choices.push((short.clone(), format!("  {short}")));
            }
        }
        self.choices = choices;
        self.choice = None;
    }

    fn current(&self) -> Option<&SessionView> {
        self.views.get(self.selected)
    }

    fn refresh(&mut self) {
        let seen = config_time(&self.ctx);
        if seen != self.config_seen {
            self.config_seen = seen;
            if let Ok(cfg) = crate::config::Config::load(&self.ctx.paths) {
                self.ctx.cfg = cfg;
            }
        }
        self.cache.refresh(&self.ctx);
        let keep = self.current().map(|v| v.meta.id.clone());
        self.views = self.cache.views(&self.ctx, self.show_ended);
        if let Some(id) = keep {
            if let Some(i) = self.views.iter().position(|v| v.meta.id == id) {
                self.selected = i;
            }
        }
        self.selected = self.selected.min(self.views.len().saturating_sub(1));
        let now = now_secs();
        self.usages = self
            .ctx
            .cfg
            .shown()
            .map(|a| (a.name.clone(), crate::limits::usage_of(&self.ctx, a, now)))
            .collect();
        self.preview = match self.current() {
            // An ended session has no screen any more: show its last result.
            Some(v) if v.status == Status::Exited => {
                format!("This session is closed. Enter opens it again (resume); f forgets it.\n\nLast result:\n{}", v.last_result.as_deref().unwrap_or("(none)"))
            }
            Some(v) => self.ctx.tmux().capture(&v.meta.tmux_name(), 0).map(|raw| screen::clean(&raw)).unwrap_or_default(),
            None => String::new(),
        };
        // A turn interrupted from the keyboard fires no hook; ask the CLI's own list now and then.
        let active = self.views.iter().any(|v| v.alive && matches!(v.status, Status::Busy | Status::Waiting(_)));
        if active && self.probed.elapsed() > Duration::from_secs(15) {
            agents::reconcile(&self.ctx, &self.views, true);
            self.probed = Instant::now();
        }
        self.refreshed = Instant::now();
    }

    fn draw(&self, f: &mut Frame) {
        let accounts_height = self.usages.len().max(1) as u16 + 2;
        let [top, middle, bottom] = Layout::vertical([Constraint::Length(accounts_height), Constraint::Min(6), Constraint::Length(3)]).areas(f.area());
        self.draw_accounts(f, top);
        let [left, right] = Layout::horizontal([Constraint::Percentage(40), Constraint::Percentage(60)]).areas(middle);
        self.draw_sessions(f, left);
        match &self.mode {
            Mode::PickAccount(index) => self.draw_picker(f, right, *index),
            Mode::PathInput(..) | Mode::SaveFolder(..) => self.draw_folders(f, right),
            _ => self.draw_preview(f, right),
        }
        self.draw_bottom(f, bottom);
    }

    fn draw_accounts(&self, f: &mut Frame, area: Rect) {
        let now = now_secs();
        let window = |label: &str, w: &Option<usage::Window>| -> Vec<Span<'static>> {
            match w {
                Some(w) => vec![
                    Span::raw(format!("  {label} ")),
                    Span::styled(bar(w.pct), Style::new().fg(usage_color(w.pct))),
                    Span::raw(format!(" {:>3.0}% resets in {:<8}", w.pct, fmt_dur(w.resets_at.saturating_sub(now)))),
                ],
                None => vec![Span::styled(format!("  {label} {:<34}", "–"), Style::new().fg(Color::DarkGray))],
            }
        };
        let lines: Vec<Line> = self
            .usages
            .iter()
            .map(|(name, u)| {
                let running = self.views.iter().filter(|v| &v.meta.account == name).count();
                let mut spans = vec![Span::styled(format!(" {name:<10}"), Style::new().add_modifier(Modifier::BOLD))];
                if u.seen == 0 {
                    spans.push(Span::styled("  no usage data yet", Style::new().fg(Color::DarkGray)));
                } else {
                    spans.extend(window("5h", &u.five_hour));
                    spans.extend(window("7d", &u.seven_day));
                    spans.push(Span::styled(format!(" seen {} ago", fmt_dur(now.saturating_sub(u.seen))), Style::new().fg(Color::DarkGray)));
                }
                if running > 0 {
                    spans.push(Span::raw(format!("  · {running} session(s)")));
                }
                Line::from(spans)
            })
            .collect();
        f.render_widget(Paragraph::new(lines).block(Block::bordered().title(" Accounts (you choose; clb never switches) ")), area);
    }

    fn draw_sessions(&self, f: &mut Frame, area: Rect) {
        let items: Vec<ListItem> = self
            .views
            .iter()
            .map(|v| {
                let status = v.status.label();
                ListItem::new(vec![
                    Line::from(vec![
                        Span::styled(format!("{} ", v.meta.id), Style::new().add_modifier(Modifier::BOLD)),
                        Span::raw(format!("{:<9} ", one_line(&v.meta.account, 9))),
                        Span::styled(one_line(&status, 24), Style::new().fg(status_color(&v.status))),
                    ]),
                    Line::from(Span::styled(
                        format!("     {} · {}", one_line(&v.name, 26), one_line(&short_path(Path::new(&v.meta.cwd)), 40)),
                        Style::new().fg(Color::DarkGray),
                    )),
                ])
            })
            .collect();
        let title = format!(" Sessions ({}) ", self.views.len());
        let list = List::new(items)
            .block(Block::bordered().title(title))
            .highlight_style(Style::new().add_modifier(Modifier::REVERSED))
            .highlight_symbol("▶ ");
        let mut state = ListState::default();
        if !self.views.is_empty() {
            state.select(Some(self.selected));
        }
        f.render_stateful_widget(list, area, &mut state);
    }

    fn draw_preview(&self, f: &mut Frame, area: Rect) {
        let Some(v) = self.current() else {
            let hint = "No sessions yet.\n\nPress n to start one: pick an account, then a folder.";
            f.render_widget(Paragraph::new(hint).block(Block::bordered().title(" Screen ")), area);
            return;
        };
        let room = area.height.saturating_sub(2) as usize;
        let lines: Vec<&str> = self.preview.lines().collect();
        let shown = lines[lines.len().saturating_sub(room)..].join("\n");
        let title = format!("{} · {}", v.tag(), v.status.label());
        let title = format!(" {} ", one_line(&title, area.width.saturating_sub(6) as usize));
        f.render_widget(Paragraph::new(shown).block(Block::bordered().title(title)), area);
    }

    fn draw_picker(&self, f: &mut Frame, area: Rect, index: usize) {
        let items: Vec<ListItem> = self
            .usages
            .iter()
            .map(|(name, u)| ListItem::new(format!("{name:<10} {}", u.short())))
            .collect();
        let list = List::new(items)
            .block(Block::bordered().title(" New session: which account? "))
            .highlight_style(Style::new().add_modifier(Modifier::REVERSED))
            .highlight_symbol("▶ ");
        let mut state = ListState::default();
        state.select(Some(index));
        f.render_stateful_widget(list, area, &mut state);
    }

    fn draw_folders(&self, f: &mut Frame, area: Rect) {
        let block = Block::bordered().title(" Saved folders (★) and recent ones ");
        if self.choices.is_empty() {
            let hint = "Nothing saved yet.\n\nType a folder below. Ctrl+S saves it under a name,\nso next time it is listed here.";
            f.render_widget(Paragraph::new(hint).block(block), area);
            return;
        }
        let items: Vec<ListItem> = self.choices.iter().map(|(_, label)| ListItem::new(label.clone())).collect();
        let list = List::new(items).block(block).highlight_style(Style::new().add_modifier(Modifier::REVERSED)).highlight_symbol("▶ ");
        let mut state = ListState::default();
        state.select(self.choice);
        f.render_stateful_widget(list, area, &mut state);
    }

    fn draw_bottom(&self, f: &mut Frame, area: Rect) {
        let (mut title, text) = match &self.mode {
            Mode::List => (
                if self.message.is_empty() { " Keys ".to_string() } else { format!(" {} ", one_line(&self.message, area.width.saturating_sub(4) as usize)) },
                if self.show_ended {
                    "n new · Enter open, or resume a closed one · f forget a closed one · s send · c stop · x close · R rename · e hide closed · q quit".to_string()
                } else {
                    "n new · Enter open (F12 comes back) · s send · c stop turn · x close · R rename · e show closed sessions · r refresh · q quit".to_string()
                },
            ),
            Mode::PickAccount(_) => (" New session ".to_string(), "↑ ↓ choose · Enter ok · Esc back".to_string()),
            Mode::PathInput(account, typed) => (
                format!(" Folder for {account} · ↑↓ saved · Tab completes · ^S save name · Enter starts · Esc back "),
                format!("{typed}█"),
            ),
            Mode::SaveFolder(_, path, name) => (format!(" Name for {} (one word) · Enter saves · Esc back ", one_line(path, 50)), format!("{name}█")),
            Mode::SendInput(sid, typed) => (format!(" Text for {sid} (Enter sends, Esc back) "), format!("{typed}█")),
            Mode::ConfirmClose(sid) => (" Close ".to_string(), format!("Close session {sid}? Its Claude process ends.  y = yes · any other key = no")),
            Mode::ConfirmForget(sid) => (" Forget ".to_string(), format!("Forget the closed session {sid}? It can then no longer be resumed from here.  y = yes · any other key = no")),
            Mode::Rename(sid, typed) => (format!(" Name for {sid} (Enter saves; empty = Claude's own name; Esc back) "), format!("{typed}█")),
        };
        // In the folder steps the last message (saved, not saved, not started) is shown in front.
        if matches!(self.mode, Mode::PathInput(..) | Mode::SaveFolder(..)) && !self.message.is_empty() {
            title = format!(" {} ·{}", one_line(&self.message, 40), title);
        }
        f.render_widget(Paragraph::new(text).block(Block::bordered().title(title)), area);
    }

    /// Returns true when the list should quit.
    fn on_key(&mut self, key: KeyEvent, terminal: &mut DefaultTerminal) -> Result<bool> {
        if key.modifiers.contains(KeyModifiers::CONTROL) && key.code == KeyCode::Char('c') {
            return Ok(true);
        }
        let mode = std::mem::replace(&mut self.mode, Mode::List);
        match mode {
            Mode::List => return self.on_list_key(key, terminal),
            Mode::PickAccount(index) => {
                let count = self.usages.len();
                match key.code {
                    KeyCode::Up | KeyCode::Char('k') => self.mode = Mode::PickAccount(index.saturating_sub(1)),
                    KeyCode::Down | KeyCode::Char('j') => self.mode = Mode::PickAccount((index + 1).min(count.saturating_sub(1))),
                    KeyCode::Enter => {
                        if let Some((name, _)) = self.usages.get(index) {
                            let here = std::env::current_dir().map(|d| short_path(&d)).unwrap_or_else(|_| "~".to_string());
                            let account = name.clone();
                            self.load_choices();
                            self.mode = Mode::PathInput(account, format!("{}/", here.trim_end_matches('/')));
                        }
                    }
                    KeyCode::Esc => {}
                    _ => self.mode = Mode::PickAccount(index),
                }
            }
            Mode::PathInput(account, mut typed) => match key.code {
                KeyCode::Esc => {}
                KeyCode::Enter => {
                    let request = launch::NewSession { account: &account, path: &typed, name: None, claude_args: &[], origin: "local", allow_risky: true, headless: false, prompt: None };
                    match launch::launch(&self.ctx, request) {
                        Ok(meta) => {
                            self.message = format!("started {}", meta.tag());
                            self.refresh();
                            if let Some(i) = self.views.iter().position(|v| v.meta.id == meta.id) {
                                self.selected = i;
                            }
                        }
                        Err(e) => {
                            self.message = format!("not started: {e}");
                            self.mode = Mode::PathInput(account, typed);
                        }
                    }
                }
                KeyCode::Tab => {
                    typed = complete_dir(&typed, &folders::load(&self.ctx));
                    self.choice = None;
                    self.mode = Mode::PathInput(account, typed);
                }
                KeyCode::Up | KeyCode::Down if !self.choices.is_empty() => {
                    let last = self.choices.len() - 1;
                    let next = match (self.choice, key.code) {
                        (None, KeyCode::Down) => 0,
                        (None, _) => last,
                        (Some(i), KeyCode::Down) => (i + 1).min(last),
                        (Some(i), _) => i.saturating_sub(1),
                    };
                    self.choice = Some(next);
                    self.mode = Mode::PathInput(account, self.choices[next].0.clone());
                }
                KeyCode::Char('s') if key.modifiers.contains(KeyModifiers::CONTROL) => {
                    self.mode = Mode::SaveFolder(account, typed, String::new());
                }
                KeyCode::Backspace => {
                    typed.pop();
                    self.choice = None;
                    self.mode = Mode::PathInput(account, typed);
                }
                KeyCode::Char(c) => {
                    typed.push(c);
                    self.choice = None;
                    self.mode = Mode::PathInput(account, typed);
                }
                _ => self.mode = Mode::PathInput(account, typed),
            },
            Mode::SaveFolder(account, path, mut name) => match key.code {
                KeyCode::Esc => self.mode = Mode::PathInput(account, path),
                KeyCode::Enter => match folders::add(&self.ctx, &name, &path) {
                    Ok((saved, existed)) => {
                        self.message = format!("{} {} → {}", if existed { "updated" } else { "saved" }, saved.name, short_path(Path::new(&saved.path)));
                        self.load_choices();
                        // The name goes in the box: the session is then listed under it.
                        self.mode = Mode::PathInput(account, saved.name);
                    }
                    Err(e) => {
                        self.message = format!("not saved: {e}");
                        self.mode = Mode::SaveFolder(account, path, name);
                    }
                },
                KeyCode::Backspace => {
                    name.pop();
                    self.mode = Mode::SaveFolder(account, path, name);
                }
                KeyCode::Char(c) => {
                    name.push(c);
                    self.mode = Mode::SaveFolder(account, path, name);
                }
                _ => self.mode = Mode::SaveFolder(account, path, name),
            },
            Mode::SendInput(sid, mut typed) => match key.code {
                KeyCode::Esc => {}
                KeyCode::Enter => {
                    self.message = match input::send_text(&self.ctx, &sid, &typed, "local", false) {
                        Ok(sent) if sent.queued => format!("{sid}: queued, Claude is busy"),
                        Ok(_) => format!("{sid}: sent"),
                        Err(e) => format!("{sid}: not sent: {e}"),
                    };
                }
                KeyCode::Backspace => {
                    typed.pop();
                    self.mode = Mode::SendInput(sid, typed);
                }
                KeyCode::Char(c) => {
                    typed.push(c);
                    self.mode = Mode::SendInput(sid, typed);
                }
                _ => self.mode = Mode::SendInput(sid, typed),
            },
            Mode::Rename(sid, mut typed) => match key.code {
                KeyCode::Esc => {}
                KeyCode::Enter => {
                    self.message = match naming::rename(&self.ctx, &sid, &typed, "local") {
                        Ok(done) => match done.note {
                            Some(note) => format!("{sid}: named {} ({note})", done.name),
                            None => format!("{sid}: named {}", done.name),
                        },
                        Err(e) => format!("{sid}: not renamed: {e}"),
                    };
                    self.refresh();
                }
                KeyCode::Backspace => {
                    typed.pop();
                    self.mode = Mode::Rename(sid, typed);
                }
                KeyCode::Char(c) => {
                    typed.push(c);
                    self.mode = Mode::Rename(sid, typed);
                }
                _ => self.mode = Mode::Rename(sid, typed),
            },
            Mode::ConfirmForget(sid) => {
                if key.code == KeyCode::Char('y') {
                    self.message = match registry::forget(&self.ctx, &sid) {
                        Ok(()) => format!("{sid}: forgotten"),
                        Err(e) => format!("{sid}: {e}"),
                    };
                    self.refresh();
                }
            }
            Mode::ConfirmClose(sid) => {
                if key.code == KeyCode::Char('y') {
                    self.message = match close::close(&self.ctx, &sid, "local") {
                        Ok(done) if !done.gone => format!("{sid}: the process is STILL running"),
                        Ok(done) if done.forced => format!("{sid}: closed (it had to be stopped)"),
                        Ok(_) => format!("{sid}: closed"),
                        Err(e) => format!("{sid}: {e}"),
                    };
                    self.refresh();
                }
            }
        }
        Ok(false)
    }

    fn on_list_key(&mut self, key: KeyEvent, terminal: &mut DefaultTerminal) -> Result<bool> {
        let selected = self.current().map(|v| v.meta.id.clone());
        match key.code {
            KeyCode::Char('q') | KeyCode::Esc => return Ok(true),
            KeyCode::Up | KeyCode::Char('k') => {
                self.selected = self.selected.saturating_sub(1);
                self.refresh();
            }
            KeyCode::Down | KeyCode::Char('j') => {
                self.selected = (self.selected + 1).min(self.views.len().saturating_sub(1));
                self.refresh();
            }
            KeyCode::Char('r') => {
                agents::reconcile(&self.ctx, &self.views, false);
                self.probed = Instant::now();
                self.refresh();
                self.message = "refreshed".to_string();
            }
            KeyCode::Char('n') => {
                if self.usages.is_empty() {
                    self.message = "there are no accounts in the config".to_string();
                } else {
                    self.mode = Mode::PickAccount(0);
                }
            }
            KeyCode::Char('e') => {
                self.show_ended = !self.show_ended;
                self.refresh();
                self.message = if self.show_ended { "closed sessions are shown: Enter resumes one, f forgets one".to_string() } else { String::new() };
            }
            KeyCode::Char('f') => {
                if let Some(v) = self.current().filter(|v| v.status == Status::Exited) {
                    self.mode = Mode::ConfirmForget(v.meta.id.clone());
                }
            }
            KeyCode::Char('R') => {
                if let Some(v) = self.current() {
                    // Start from the name it has; a name that is not the user's own starts empty.
                    let start = if v.named_by == "you" { v.name.clone() } else { String::new() };
                    self.mode = Mode::Rename(v.meta.id.clone(), start);
                }
            }
            KeyCode::Enter | KeyCode::Char('a') if self.current().map_or(false, |v| v.status == Status::Exited) => {
                if let Some(id) = selected {
                    match launch::resume(&self.ctx, &id, "local", true) {
                        Ok(meta) => {
                            self.message = format!("resumed {id} as {}", meta.id);
                            self.refresh();
                            if let Some(i) = self.views.iter().position(|v| v.meta.id == meta.id) {
                                self.selected = i;
                            }
                            self.refresh();
                        }
                        Err(e) => self.message = format!("not resumed: {e}"),
                    }
                }
            }
            KeyCode::Enter | KeyCode::Char('a') => {
                if let Some(id) = selected {
                    // Hand the terminal to the session, and take it back when the user leaves it.
                    let _ = execute!(std::io::stdout(), DisableBracketedPaste);
                    ratatui::restore();
                    let outcome = cli::attach_session(&self.ctx, &id);
                    *terminal = ratatui::init();
                    let _ = execute!(std::io::stdout(), EnableBracketedPaste);
                    self.message = match outcome {
                        Ok(_) => format!("back from {id}"),
                        Err(e) => format!("{id}: {e}"),
                    };
                    self.refresh();
                }
            }
            KeyCode::Char('s') => {
                if let Some(id) = selected {
                    self.mode = Mode::SendInput(id, String::new());
                }
            }
            KeyCode::Char('c') => {
                if let Some(id) = selected {
                    self.message = match input::cancel(&self.ctx, &id, "local") {
                        Ok(true) => format!("{id}: stopped the running turn"),
                        Ok(false) => format!("{id}: nothing is running"),
                        Err(e) => format!("{id}: {e}"),
                    };
                }
            }
            KeyCode::Char('x') => {
                if let Some(id) = selected {
                    self.mode = Mode::ConfirmClose(id);
                }
            }
            _ => {}
        }
        Ok(false)
    }

    fn on_paste(&mut self, pasted: String) {
        match &mut self.mode {
            Mode::PathInput(_, typed) => typed.push_str(pasted.trim()),
            Mode::SaveFolder(_, _, name) => name.push_str(pasted.trim()),
            Mode::SendInput(_, typed) => typed.push_str(&pasted),
            Mode::Rename(_, typed) => typed.push_str(pasted.trim()),
            _ => {}
        }
    }

    fn main_loop(&mut self, terminal: &mut DefaultTerminal) -> Result<()> {
        loop {
            if self.refreshed.elapsed() >= Duration::from_millis(1000) {
                self.refresh();
            }
            terminal.draw(|f| self.draw(f))?;
            if event::poll(Duration::from_millis(200))? {
                match event::read()? {
                    Event::Key(key) if key.kind == KeyEventKind::Press => {
                        if self.on_key(key, terminal)? {
                            return Ok(());
                        }
                    }
                    Event::Paste(text) => self.on_paste(text),
                    _ => {}
                }
            }
        }
    }
}

pub fn run(ctx: &Ctx) -> Result<i32> {
    use std::io::IsTerminal;
    if !std::io::stdout().is_terminal() || !std::io::stdin().is_terminal() {
        anyhow::bail!("the full-screen list needs a terminal; use `clb ls` here");
    }
    let mut app = App::new(ctx.clone());
    let mut terminal = ratatui::init();
    let _ = execute!(std::io::stdout(), EnableBracketedPaste);
    let outcome = app.main_loop(&mut terminal);
    let _ = execute!(std::io::stdout(), DisableBracketedPaste);
    ratatui::restore();
    outcome.map(|_| 0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bars_are_ten_cells() {
        assert_eq!(bar(0.0), "░░░░░░░░░░");
        assert_eq!(bar(32.0), "███░░░░░░░");
        assert_eq!(bar(100.0), "██████████");
        assert_eq!(bar(250.0).chars().count(), 10);
    }

    #[test]
    fn folder_completion() {
        let dir = tempfile::tempdir().unwrap();
        for name in ["project-one", "project-two", "other", ".hidden"] {
            std::fs::create_dir(dir.path().join(name)).unwrap();
        }
        std::fs::write(dir.path().join("project-file"), "x").unwrap();
        let base = dir.path().display().to_string();
        let done = |typed: &str| complete_dir(typed, &[]);
        assert_eq!(done(&format!("{base}/pro")), format!("{base}/project-"), "up to where the folders differ");
        assert_eq!(done(&format!("{base}/ot")), format!("{base}/other/"), "a single match is completed");
        assert_eq!(done(&format!("{base}/zzz")), format!("{base}/zzz"), "no match changes nothing");
        assert_eq!(done(&format!("{base}/.h")), format!("{base}/.hidden/"));
    }

    #[test]
    fn saved_names_complete_too() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(dir.path().join("api/v2")).unwrap();
        std::fs::create_dir(dir.path().join("web")).unwrap();
        let base = dir.path().display().to_string();
        let saved = vec![
            Folder { name: "work".into(), path: base.clone() },
            Folder { name: "world".into(), path: format!("{base}/web") },
            Folder { name: "api".into(), path: format!("{base}/api") },
        ];
        assert_eq!(complete_dir("a", &saved), "api/", "one saved name matches: it is completed");
        assert_eq!(complete_dir("w", &saved), "wor", "two match: up to where they differ");
        assert_eq!(complete_dir("x", &saved), "x");
        // After a saved name the completion goes on inside the real folder.
        assert_eq!(complete_dir("work/a", &saved), format!("{base}/api/"));
        assert_eq!(complete_dir("api/", &saved), format!("{base}/api/v2/"));
    }
}
