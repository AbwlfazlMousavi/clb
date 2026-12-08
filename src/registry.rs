//! The list of sessions: one folder per session under `sessions/`, combined with the live tmux panes.

use crate::config::Ctx;
use crate::journal::{self, Event};
use crate::state::{self, Fold, SessionMeta, SessionView};
use crate::tmux::{claude_title, PaneInfo};
use crate::util::{now_ms, now_secs};
use serde_json::json;
use anyhow::{anyhow, bail, Result};
use std::collections::BTreeMap;
use std::path::Path;

/// Ended sessions are forgotten after this long. Claude keeps a conversation for 30 days by
/// default, so an ended session can be resumed for about as long as it is listed.
const KEEP_ENDED_SECS: u64 = 30 * 86_400;

/// Claude's own name for a session is in its terminal title. When it changed, write it into the
/// session's record, so it is also known after the session has ended.
fn sync_title(dir: &Path, fold: &mut Fold, pane: Option<&PaneInfo>) {
    // A headless session draws no title: its runner reports Claude's name for it.
    if fold.headless {
        return;
    }
    let Some(title) = pane.filter(|p| !p.dead).and_then(|p| claude_title(&p.title)) else { return };
    if fold.title.as_deref() == Some(title.as_str()) {
        return;
    }
    let payload = json!({"title": title});
    if journal::append(dir, "clb", "Title", payload.clone()).is_ok() {
        fold.apply(&Event { ts: now_ms(), src: "clb".into(), event: "Title".into(), payload });
    }
}

/// The hooks report a prompt and the end of a turn. They do not report a shell that keeps running
/// in the background, Claude going on by itself when such work comes back, or a turn that was
/// interrupted at the keyboard. Claude's own status line shows all of it. When what it shows
/// differs from what is known, write it into the session's record.
fn sync_seen(ctx: &Ctx, dir: &Path, meta: &SessionMeta, fold: &mut Fold, pane: Option<&PaneInfo>) {
    // A headless session has no status line of Claude's; its runner reports the state.
    if meta.headless || !pane.map_or(false, |p| !p.dead) {
        return;
    }
    // A hook's word is trusted for a few seconds: the screen may not have followed it yet.
    let settled = now_ms().saturating_sub(fold.last_ts) > 5000;
    match fold.status {
        state::Status::Idle => {}
        state::Status::Busy if settled => {}
        _ => return,
    }
    let Some(seen) = ctx.tmux().capture(&meta.tmux_name(), 0).ok().and_then(|screen| crate::screen::seen(&screen)) else { return };
    let news = match fold.status {
        // Said to be working: only "it is not" is news.
        state::Status::Busy => !seen.working,
        _ => (seen.working, &seen.background) != (fold.seen_working, &fold.background),
    };
    if !news {
        return;
    }
    let payload = json!({"working": seen.working, "background": seen.background});
    if journal::append(dir, "clb", "Seen", payload.clone()).is_ok() {
        // (Applied with the time of the last event, so that looking does not count as activity.)
        fold.apply(&Event { ts: fold.last_ts, src: "clb".into(), event: "Seen".into(), payload });
    }
}

pub fn valid_id(id: &str) -> bool {
    (2..=16).contains(&id.len()) && id.chars().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit())
}

pub fn load_meta(dir: &Path) -> Option<SessionMeta> {
    let text = std::fs::read_to_string(dir.join("meta.json")).ok()?;
    serde_json::from_str(&text).ok()
}

struct Entry {
    meta: SessionMeta,
    fold: Fold,
    offset: u64,
}

/// Sessions read so far. A long-running command (the service, the full-screen list) keeps one and
/// calls `refresh`, so each event file is only read from where the last read stopped.
#[derive(Default)]
pub struct Cache {
    entries: BTreeMap<String, Entry>,
    titles_read: Option<std::time::Instant>,
}

impl Cache {
    pub fn new() -> Self {
        Self::default()
    }

    /// Read what is new in every session's event file. Returns the new events, oldest first per session.
    pub fn refresh(&mut self, ctx: &Ctx) -> Vec<(String, Event)> {
        let mut on_disk = Vec::new();
        if let Ok(dir) = std::fs::read_dir(ctx.paths.sessions_dir()) {
            for entry in dir.flatten() {
                let id = entry.file_name().to_string_lossy().to_string();
                if valid_id(&id) && entry.path().is_dir() {
                    on_disk.push(id);
                }
            }
        }
        self.entries.retain(|id, _| on_disk.contains(id));
        let mut fresh = Vec::new();
        for id in on_disk {
            let dir = ctx.paths.session_dir(&id);
            if !self.entries.contains_key(&id) {
                let Some(meta) = load_meta(&dir) else { continue };
                self.entries.insert(id.clone(), Entry { fold: Fold::for_meta(&meta), meta, offset: 0 });
            }
            let entry = self.entries.get_mut(&id).expect("just inserted");
            let (events, offset) = journal::read_from(&dir, entry.offset);
            entry.offset = offset;
            for event in events {
                entry.fold.apply(&event);
                // A move that did not happen gave the session back to the account it came from.
                if event.src == "clb" && event.event == "MoveSettled" {
                    if let Some(meta) = load_meta(&dir) {
                        entry.meta = meta;
                    }
                }
                fresh.push((id.clone(), event));
            }
        }
        // Claude's own session names, every couple of seconds.
        if self.titles_read.map_or(true, |at| at.elapsed() > std::time::Duration::from_secs(2)) {
            self.titles_read = Some(std::time::Instant::now());
            let panes = ctx.tmux().panes();
            for (id, entry) in self.entries.iter_mut() {
                let pane = panes.get(&entry.meta.tmux_name());
                sync_title(&ctx.paths.session_dir(id), &mut entry.fold, pane);
                sync_seen(ctx, &ctx.paths.session_dir(id), &entry.meta, &mut entry.fold, pane);
                if entry.fold.moved.is_some() {
                    crate::transfer::settle(ctx, &mut entry.meta, &mut entry.fold, pane);
                }
            }
        }
        fresh
    }

    /// The sessions as they are now, oldest first. Ended ones only when asked for.
    pub fn views(&self, ctx: &Ctx, include_ended: bool) -> Vec<SessionView> {
        let panes = ctx.tmux().panes();
        let now = now_secs();
        let mut views: Vec<SessionView> = self
            .entries
            .values()
            .map(|e| state::view(&e.meta, &e.fold, panes.get(&e.meta.tmux_name()), now))
            .filter(|v| include_ended || v.status != state::Status::Exited)
            .collect();
        views.sort_by(|a, b| (a.meta.created_at, &a.meta.id).cmp(&(b.meta.created_at, &b.meta.id)));
        views
    }

    pub fn view(&self, ctx: &Ctx, id: &str) -> Option<SessionView> {
        let entry = self.entries.get(id)?;
        let panes = ctx.tmux().panes();
        Some(state::view(&entry.meta, &entry.fold, panes.get(&entry.meta.tmux_name()), now_secs()))
    }
}

pub fn list(ctx: &Ctx, include_ended: bool) -> Vec<SessionView> {
    let mut cache = Cache::new();
    cache.refresh(ctx);
    cache.views(ctx, include_ended)
}

/// The session a user means by an id, the start of an id, or a name.
pub fn resolve(ctx: &Ctx, wanted: &str) -> Result<String> {
    let wanted = wanted.trim();
    let all = list(ctx, true);
    if let Some(exact) = all.iter().find(|v| v.meta.id == wanted) {
        return Ok(exact.meta.id.clone());
    }
    let matches: Vec<&SessionView> = all
        .iter()
        // The id's start, the name it is shown under, or the name it was started with.
        .filter(|v| !wanted.is_empty() && (v.meta.id.starts_with(wanted) || v.name == wanted || v.meta.name == wanted))
        .collect();
    // Prefer a running session when the same name was used before.
    let running: Vec<&&SessionView> = matches.iter().filter(|v| v.alive).collect();
    match (matches.len(), running.len()) {
        (0, _) => Err(anyhow!("no session matches {wanted:?} (see `clb ls --all`)")),
        (1, _) => Ok(matches[0].meta.id.clone()),
        (_, 1) => Ok(running[0].meta.id.clone()),
        _ => {
            let ids: Vec<&str> = matches.iter().map(|v| v.meta.id.as_str()).collect();
            bail!("{wanted:?} matches more than one session: {}", ids.join(", "))
        }
    }
}

pub fn get(ctx: &Ctx, id: &str) -> Result<SessionView> {
    if !valid_id(id) {
        bail!("{id:?} is not a session id");
    }
    let dir = ctx.paths.session_dir(id);
    let mut meta = load_meta(&dir).ok_or_else(|| anyhow!("no session with id {id}"))?;
    let mut fold = Fold::for_meta(&meta);
    for event in journal::read_all(&dir) {
        fold.apply(&event);
    }
    let panes = ctx.tmux().panes();
    let pane = panes.get(&meta.tmux_name());
    sync_title(&dir, &mut fold, pane);
    sync_seen(ctx, &dir, &meta, &mut fold, pane);
    if fold.moved.is_some() {
        crate::transfer::settle(ctx, &mut meta, &mut fold, pane);
    }
    Ok(state::view(&meta, &fold, pane, now_secs()))
}

/// Remove an ended session's folder.
pub fn forget(ctx: &Ctx, id: &str) -> Result<()> {
    let view = get(ctx, id)?;
    if view.alive || ctx.tmux().has_session(&view.meta.tmux_name()) {
        bail!("session {id} is still running; close it first");
    }
    // What it spent of an API credit still counts.
    crate::credit::keep(ctx, &view.meta.account, &ctx.paths.session_dir(id));
    std::fs::remove_dir_all(ctx.paths.session_dir(id))?;
    Ok(())
}

/// Forget every closed session at once. Returns how many there were.
pub fn forget_ended(ctx: &Ctx) -> usize {
    let mut forgotten = 0;
    for view in list(ctx, true) {
        if view.status == state::Status::Exited && forget(ctx, &view.meta.id).is_ok() {
            forgotten += 1;
        }
    }
    forgotten
}

/// Forget sessions that ended more than 30 days ago.
pub fn prune(ctx: &Ctx) {
    let now = now_secs();
    for view in list(ctx, true) {
        let last = (view.last_ts / 1000).max(view.meta.created_at);
        if view.status == state::Status::Exited && now.saturating_sub(last) > KEEP_ENDED_SECS {
            crate::credit::keep(ctx, &view.meta.account, &ctx.paths.session_dir(&view.meta.id));
            let _ = std::fs::remove_dir_all(ctx.paths.session_dir(&view.meta.id));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ids_cannot_be_paths() {
        assert!(valid_id("k3f9"));
        for bad in ["", "a", "../x", "K3F9", "a/b", "a b", "..", "abcdefghijklmnopq"] {
            assert!(!valid_id(bad), "{bad}");
        }
    }
}
