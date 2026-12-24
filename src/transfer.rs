//! Moving a session to another account (`clb move`): its Claude conversation goes on there.
//!
//! The session is closed first, so that Claude has written all of the conversation. What Claude
//! keeps of it in the account's config folder is copied into the other account's: the
//! conversation itself (`projects/<folder>/<id>.jsonl`), the folder of the same name beside it
//! (long tool results), and `file-history/<id>` (the copies `/rewind` goes back to). Then the
//! session is opened under the other account with that conversation, in the same folder, under
//! the same name and in its place in the list.
//!
//! Claude sees that the conversation was started by another account and asks, once, what to do:
//! "This session belongs to another account" (Exit Claude Code / Change login / Copy to … and
//! continue), then "Copy this session to …?" (Continue / Go Back). clb never answers it: the page,
//! the bot and `clb choose` show it with its choices, like any other question of Claude's.
//! `settle` then tidies up after the answer:
//! - Continue: Claude goes on in a copy of its own, under a new conversation id (its hooks report
//!   it: `SessionStart` with `source: fork`). clb's copy is removed, so that the account does not
//!   list the conversation twice. The account it came from keeps the original.
//! - Exit, or the session ended before the question was answered: the move did not happen. clb's
//!   copy is removed, and the ended session belongs to the account it came from again, so that it
//!   resumes there.

use crate::config::Ctx;
use crate::feed::folder_of;
use crate::journal;
use crate::state::{Fold, PendingMove, SessionMeta, SessionView};
use crate::tmux::PaneInfo;
use crate::util::short_path;
use crate::{close, launch, registry};
use anyhow::{bail, Context, Result};
use serde_json::json;
use std::os::unix::fs::DirBuilderExt;
use std::path::{Path, PathBuf};

/// What to tell the user after a move that Claude will ask about.
pub fn question_note(id: &str) -> String {
    format!(
        "Claude asks once whether to go on with this conversation in this account: pick \"Copy to … and continue\", \
         then \"Continue\" (clb choose {id} 3, then clb choose {id} 1; or on the page, or in the bot). \
         \"Exit Claude Code\" leaves it where it was."
    )
}

pub struct Moved {
    /// The session as it runs now, under the other account.
    pub meta: SessionMeta,
    /// The account it came from.
    pub from: String,
    /// It was running, and was closed first.
    pub was_running: bool,
    /// The conversation was copied, so Claude asks whether to go on with it there. (Not when the
    /// account has that conversation already: the one it started in, after a move that did not
    /// happen.)
    pub asks: bool,
}

/// The folder name Claude keeps the conversations of a working folder under: every character
/// that is not a plain letter or digit becomes `-` (`/Users/me/my app` → `-Users-me-my-app`).
pub fn project_name(cwd: &str) -> String {
    cwd.chars().map(|c| if c.is_ascii_alphanumeric() { c } else { '-' }).collect()
}

fn same_folder(a: &Path, b: &Path) -> bool {
    a == b || matches!((a.canonicalize(), b.canonicalize()), (Ok(x), Ok(y)) if x == y)
}

/// Where Claude keeps a session's conversation in its account's folder: where its hooks said it
/// does, else in the folder named after the working folder, else in any project folder.
pub fn transcript(ctx: &Ctx, view: &SessionView, conversation: &str) -> Option<PathBuf> {
    let projects = folder_of(&view.meta.config_dir).join("projects");
    let file = format!("{conversation}.jsonl");
    let in_projects = |p: &Path| {
        p.is_file()
            && p.file_name().map_or(false, |n| n == file.as_str())
            && p.parent().and_then(Path::parent).map_or(false, |folder| same_folder(folder, &projects))
    };
    let said = journal::read_all(&ctx.paths.session_dir(&view.meta.id))
        .into_iter()
        .rev()
        .filter(|e| e.src == "hook" && e.str("session_id") == Some(conversation))
        .find_map(|e| e.str("transcript_path").map(PathBuf::from));
    if let Some(path) = said.filter(|p| in_projects(p)) {
        return Some(path);
    }
    let named = projects.join(project_name(&view.meta.cwd)).join(&file);
    if named.is_file() {
        return Some(named);
    }
    std::fs::read_dir(&projects).ok()?.flatten().map(|e| e.path().join(&file)).find(|p| p.is_file())
}

fn private_dir(path: &Path) -> Result<()> {
    std::fs::DirBuilder::new().recursive(true).mode(0o700).create(path).with_context(|| format!("cannot make {}", path.display()))
}

/// Copy a folder and everything in it. (On this Mac's disks a copy shares the blocks of the
/// original until one of them changes, so even a long conversation is copied at once.)
fn copy_tree(from: &Path, to: &Path) -> Result<()> {
    private_dir(to)?;
    for entry in std::fs::read_dir(from).with_context(|| format!("cannot read {}", from.display()))? {
        let entry = entry?;
        let kind = entry.file_type()?;
        let target = to.join(entry.file_name());
        if kind.is_dir() {
            copy_tree(&entry.path(), &target)?;
        } else if kind.is_file() {
            std::fs::copy(entry.path(), &target).with_context(|| format!("cannot copy {}", entry.path().display()))?;
        }
    }
    Ok(())
}

/// Copy a conversation from one account's folder into another's. Returns what was made there:
/// nothing when that account has the conversation already.
fn copy_conversation(source: &Path, into: &Path, conversation: &str) -> Result<Vec<PathBuf>> {
    let project_dir = source.parent().context("the conversation's file has no folder")?;
    let project = project_dir.file_name().context("the conversation's file has no folder")?;
    let from_root = project_dir.parent().and_then(Path::parent).context("the conversation is not in a config folder")?;
    let target_dir = into.join("projects").join(project);
    let target = target_dir.join(format!("{conversation}.jsonl"));
    if target.exists() {
        return Ok(Vec::new());
    }
    let mut made: Vec<PathBuf> = Vec::new();
    let result = (|| -> Result<()> {
        private_dir(&target_dir)?;
        std::fs::copy(source, &target).with_context(|| format!("cannot copy {}", source.display()))?;
        made.push(target.clone());
        let results = project_dir.join(conversation);
        let results_to = target_dir.join(conversation);
        if results.is_dir() && !results_to.exists() {
            made.push(results_to.clone());
            copy_tree(&results, &results_to)?;
        }
        let history = from_root.join("file-history").join(conversation);
        let history_to = into.join("file-history").join(conversation);
        if history.is_dir() && !history_to.exists() {
            made.push(history_to.clone());
            copy_tree(&history, &history_to)?;
        }
        Ok(())
    })();
    if let Err(e) = result {
        remove_copies(into, conversation, &made.iter().map(|p| p.display().to_string()).collect::<Vec<_>>());
        return Err(e);
    }
    Ok(made)
}

/// Remove what clb copied into an account's folder for a move: only the conversation's own file
/// and folders, and only inside that account's folder.
fn remove_copies(account_folder: &Path, conversation: &str, copied: &[String]) {
    if conversation.is_empty() {
        return;
    }
    let file = format!("{conversation}.jsonl");
    for path in copied.iter().map(PathBuf::from) {
        let named = path.file_name().map_or(false, |n| n == conversation || n == file.as_str());
        let inside = path.ancestors().skip(1).any(|a| same_folder(a, account_folder));
        if !named || !inside || path.components().any(|c| matches!(c, std::path::Component::ParentDir)) {
            continue;
        }
        if path.is_dir() {
            let _ = std::fs::remove_dir_all(&path);
        } else {
            let _ = std::fs::remove_file(&path);
        }
    }
}

/// Settle a move once Claude's question about it has been answered (see the top of this file).
/// Called whenever clb reads a session that has a move pending; `running` is whether its pane
/// is alive. Changes `meta` when the move is undone.
pub fn settle(ctx: &Ctx, meta: &mut SessionMeta, fold: &mut Fold, pane: Option<&PaneInfo>) {
    let Some(pending) = fold.moved.clone() else { return };
    let running = pane.map_or(false, |p| !p.dead);
    let dir = ctx.paths.session_dir(&meta.id);
    let account_folder = folder_of(&meta.config_dir);
    // Claude went on in a copy of its own.
    if let Some(fork) = fold.claude_ids.iter().find(|c| **c != pending.conversation).cloned() {
        remove_copies(&account_folder, &pending.conversation, &pending.copied);
        note_settled(&dir, fold, json!({"outcome": "copied", "conversation": fork}));
        return;
    }
    // It ended on the copied conversation: the move did not happen.
    if fold.closed && !running {
        remove_copies(&account_folder, &pending.conversation, &pending.copied);
        if !pending.from.is_empty() {
            undo(meta, &pending);
            let _ = crate::config::write_private(&dir.join("meta.json"), &serde_json::to_string_pretty(&*meta).unwrap_or_default());
        }
        note_settled(&dir, fold, json!({"outcome": "not moved", "account": pending.from}));
    }
}

/// The ended session belongs to the account it came from again.
fn undo(meta: &mut SessionMeta, pending: &PendingMove) {
    meta.account = pending.from.clone();
    meta.config_dir = pending.from_config_dir.clone();
    meta.argv.retain(|a| !a.starts_with("CLAUDE_CONFIG_DIR="));
    if !pending.from_config_dir.is_empty() {
        if let Some(at) = meta.argv.iter().position(|a| a.starts_with("CLB_SESSION=")) {
            meta.argv.insert(at, format!("CLAUDE_CONFIG_DIR={}", pending.from_config_dir));
        }
    }
}

fn note_settled(dir: &Path, fold: &mut Fold, payload: serde_json::Value) {
    let _ = journal::append(dir, "clb", "MoveSettled", payload);
    fold.moved = None;
}

/// Move a session to another account: closed if it runs, its conversation copied there, and
/// opened there again (see the top of this file).
pub fn move_to(ctx: &Ctx, id: &str, to: &str, origin: &str, allow_risky: bool) -> Result<Moved> {
    let old = registry::get(ctx, id)?;
    let target = ctx.account(to)?.clone();
    if target.name == old.meta.account {
        bail!("session {id} is on {} already", target.name);
    }
    if old.meta.is_codex() || target.provider == crate::config::Provider::Codex { bail!("moving conversations requires two Claude accounts"); }
    if target.hidden {
        bail!("the account {} is hidden in clb; show it first (`clb accounts show {}`, or its switch under All accounts on the page or in the bot)", target.name, target.name);
    }
    if old.meta.headless {
        bail!("{id} is a headless session: Claude asks a question before it goes on with a conversation under another account, and a headless session has no screen to answer it on");
    }
    if target.headless {
        bail!("{} runs headless sessions only, and Claude asks a question before it goes on with a conversation under another account: a headless session has no screen to answer it on", target.name);
    }
    for (name, folder) in [(&old.meta.account, folder_of(&old.meta.config_dir)), (&target.name, folder_of(&target.config_dir))] {
        if !folder.is_absolute() {
            bail!("the config folder of {name} ({}) is not a full path; give it as one in the config", folder.display());
        }
    }
    if same_folder(&folder_of(&old.meta.config_dir), &folder_of(&target.config_dir)) {
        bail!("{} and {} use the same config folder", old.meta.account, target.name);
    }
    let Some(conversation) = old.resume_id() else {
        bail!("session {id} never got as far as a Claude conversation, so there is nothing to move");
    };
    let Some(source) = transcript(ctx, &old, &conversation) else {
        bail!(
            "Claude's record of this conversation ({conversation}) is not in {} any more, so there is nothing to move",
            short_path(&folder_of(&old.meta.config_dir).join("projects"))
        );
    };
    // What would stop it from opening again is checked before anything is closed or copied.
    let risky = launch::risky_flags(&old.meta.argv);
    if !allow_risky && !risky.is_empty() {
        bail!("it was started with {}, which switch Claude's permission prompts off; move it from the page or the terminal", risky.join(", "));
    }
    if !Path::new(&ctx.cfg.claude_bin).exists() {
        bail!("claude was not found at {} (set claude_bin in the config)", ctx.cfg.claude_bin);
    }
    let running = registry::list(ctx, false).iter().filter(|s| s.alive).count();
    if !old.alive && running >= ctx.cfg.max_sessions {
        bail!("{running} sessions are already running (max_sessions = {}); close one first, or raise the limit (Settings on the page, or max_sessions in the config file)", ctx.cfg.max_sessions);
    }

    let was_running = old.alive;
    let before = old.meta.account.clone();
    if old.alive {
        let closed = close::close(ctx, id, origin)?;
        if !closed.gone {
            bail!("session {id} did not close, so it was not moved");
        }
    }
    // Read again: a move to this session that was still waiting for Claude's question is settled
    // now that it has ended (it was not made), so the session is back on the account it came from.
    let old = registry::get(ctx, id)?;
    let from = old.meta.account.clone();
    if old.meta.account == target.name {
        // Back where the conversation is already: no copy, no question.
        let meta = launch::reopen(ctx, &old, &target.name, origin, allow_risky)?;
        return Ok(Moved { meta, from: before, was_running, asks: false });
    }
    let source = transcript(ctx, &old, &conversation).unwrap_or(source);
    let into = folder_of(&target.config_dir);
    let copied = copy_conversation(&source, &into, &conversation)?;
    let meta = match launch::reopen(ctx, &old, &target.name, origin, allow_risky) {
        Ok(meta) => meta,
        Err(e) => {
            let made: Vec<String> = copied.iter().map(|p| p.display().to_string()).collect();
            remove_copies(&into, &conversation, &made);
            return Err(e.context(format!("not moved; {id} is closed and can be resumed on {from}")));
        }
    };
    let _ = journal::append(
        &ctx.paths.session_dir(&meta.id),
        "clb",
        "Moved",
        json!({
            "origin": origin,
            "from": from,
            "from_config_dir": old.meta.config_dir,
            "to": target.name,
            "conversation": conversation,
            "copied": copied.iter().map(|p| p.display().to_string()).collect::<Vec<_>>(),
        }),
    );
    Ok(Moved { meta, from: before, was_running, asks: !copied.is_empty() })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn claude_names_a_project_folder_after_the_path() {
        assert_eq!(project_name("/Users/me/Python-Scripts/Exchange/Paybeat-Rust"), "-Users-me-Python-Scripts-Exchange-Paybeat-Rust");
        assert_eq!(project_name("/Users/me/my app/v1.2_x"), "-Users-me-my-app-v1-2-x");
        assert_eq!(project_name("/Users/me/کار"), "-Users-me----");
    }

    #[test]
    fn a_conversation_is_copied_whole_and_only_once() {
        let tmp = tempfile::tempdir().unwrap();
        let from = tmp.path().join("one");
        let to = tmp.path().join("two");
        let project = from.join("projects/-work");
        std::fs::create_dir_all(project.join("c1/tool-results")).unwrap();
        std::fs::write(project.join("c1.jsonl"), "{\"a\":1}\n").unwrap();
        std::fs::write(project.join("c1/tool-results/r.txt"), "long").unwrap();
        std::fs::create_dir_all(from.join("file-history/c1")).unwrap();
        std::fs::write(from.join("file-history/c1/f@v1"), "old").unwrap();
        // Another conversation beside it is not touched.
        std::fs::write(project.join("c2.jsonl"), "{}\n").unwrap();

        let made = copy_conversation(&project.join("c1.jsonl"), &to, "c1").unwrap();
        assert_eq!(made, [to.join("projects/-work/c1.jsonl"), to.join("projects/-work/c1"), to.join("file-history/c1")]);
        assert_eq!(std::fs::read_to_string(to.join("projects/-work/c1.jsonl")).unwrap(), "{\"a\":1}\n");
        assert_eq!(std::fs::read_to_string(to.join("projects/-work/c1/tool-results/r.txt")).unwrap(), "long");
        assert_eq!(std::fs::read_to_string(to.join("file-history/c1/f@v1")).unwrap(), "old");
        assert!(!to.join("projects/-work/c2.jsonl").exists());
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(std::fs::metadata(to.join("projects/-work")).unwrap().permissions().mode() & 0o777, 0o700);

        // The account has it now: nothing is copied over it.
        std::fs::write(project.join("c1.jsonl"), "{\"a\":2}\n").unwrap();
        assert!(copy_conversation(&project.join("c1.jsonl"), &to, "c1").unwrap().is_empty());
        assert_eq!(std::fs::read_to_string(to.join("projects/-work/c1.jsonl")).unwrap(), "{\"a\":1}\n");

        // Taking the copies away leaves the original and everything else.
        let listed: Vec<String> = made.iter().map(|p| p.display().to_string()).collect();
        remove_copies(&to, "c1", &listed);
        assert!(!to.join("projects/-work/c1.jsonl").exists() && !to.join("projects/-work/c1").exists() && !to.join("file-history/c1").exists());
        assert!(to.join("projects/-work").is_dir());
        assert!(project.join("c1.jsonl").exists() && from.join("file-history/c1/f@v1").exists());
    }

    #[test]
    fn only_the_conversations_own_copies_are_ever_removed() {
        let tmp = tempfile::tempdir().unwrap();
        let account = tmp.path().join("two");
        let elsewhere = tmp.path().join("one");
        for folder in [&account, &elsewhere] {
            std::fs::create_dir_all(folder.join("projects/-work")).unwrap();
            std::fs::write(folder.join("projects/-work/c1.jsonl"), "x").unwrap();
            std::fs::write(folder.join("projects/-work/other.jsonl"), "x").unwrap();
        }
        let listed = [
            // Another account's folder, another file, a way out of the folder.
            elsewhere.join("projects/-work/c1.jsonl").display().to_string(),
            account.join("projects/-work/other.jsonl").display().to_string(),
            format!("{}/projects/../projects/-work/c1.jsonl", account.display()),
            account.join("projects").display().to_string(),
        ];
        remove_copies(&account, "c1", &listed);
        assert!(elsewhere.join("projects/-work/c1.jsonl").exists());
        assert!(account.join("projects/-work/other.jsonl").exists());
        assert!(account.join("projects/-work/c1.jsonl").exists());
        assert!(account.join("projects").is_dir());
        remove_copies(&account, "", &[account.join("projects/-work/c1.jsonl").display().to_string()]);
        assert!(account.join("projects/-work/c1.jsonl").exists(), "no conversation, nothing removed");
    }

    #[test]
    fn a_move_that_did_not_happen_goes_back_to_the_first_account() {
        let mut meta = SessionMeta {
            account: "two".into(),
            config_dir: "/a/two".into(),
            argv: ["/usr/bin/env", "CLAUDE_CONFIG_DIR=/a/two", "CLB_SESSION=k3f9", "claude"].map(String::from).to_vec(),
            ..SessionMeta::default()
        };
        let pending = PendingMove { conversation: "c1".into(), from: "one".into(), from_config_dir: "/a/one".into(), copied: vec![] };
        undo(&mut meta, &pending);
        assert_eq!((meta.account.as_str(), meta.config_dir.as_str()), ("one", "/a/one"));
        assert_eq!(meta.argv, ["/usr/bin/env", "CLAUDE_CONFIG_DIR=/a/one", "CLB_SESSION=k3f9", "claude"]);
        // Back to the default account: no CLAUDE_CONFIG_DIR at all.
        let pending = PendingMove { from: "main".into(), from_config_dir: String::new(), ..pending };
        undo(&mut meta, &pending);
        assert_eq!(meta.argv, ["/usr/bin/env", "CLB_SESSION=k3f9", "claude"]);
    }
}
