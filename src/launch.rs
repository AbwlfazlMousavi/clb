//! Starting a session: the real `claude` binary, in a tmux session of its own, in the chosen
//! folder, under the chosen account.

use crate::accounts::SCRUB;
use crate::config::{write_private, Ctx};
use crate::journal;
use crate::registry;
use crate::state::{SessionMeta, SessionView};
use crate::util::{now_secs, shell_quote};
use anyhow::{anyhow, bail, Context, Result};
use serde_json::{json, Map, Value};
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};

pub struct NewSession<'a> {
    pub account: &'a str,
    /// A path, a saved folder's name, or a saved name followed by a folder inside it.
    pub path: &'a str,
    pub name: Option<&'a str>,
    /// Extra flags for `claude`, passed through as they are.
    pub claude_args: &'a [String],
    /// `local` (a terminal on the Mac), `telegram` or `gui`.
    pub origin: &'a str,
    /// Whether flags that switch the permission prompts off may be used. Always in a terminal;
    /// from the page only after the person confirmed them; never from Telegram.
    pub allow_risky: bool,
    /// Run Claude headless (`claude -p`, see `headless`). Also when the account is set to it, or
    /// when `-p` / `--print` is among the flags.
    pub headless: bool,
    /// A first prompt for a headless session, sent as soon as it runs.
    pub prompt: Option<&'a str>,
}

/// Flags clb never passes on: it sets `--settings` itself, and a session runs in its own pane.
/// (`-p` / `--print` make the session headless instead: see `print_flags`.)
const NEVER: &[&str] = &["--settings", "--setting-sources", "--bg", "--background"];

/// The flags that ask for Claude's headless mode.
const PRINT: &[&str] = &["-p", "--print"];

/// Whether the flags ask for a headless session, and the flags without that request.
pub fn print_flags(args: &[String]) -> (bool, Vec<String>) {
    let rest: Vec<String> = args.iter().filter(|a| !PRINT.contains(&flag_name(a))).cloned().collect();
    (rest.len() != args.len(), rest)
}

/// Flags that switch off the permission prompts or load extra code. They are always refused from
/// Telegram. On the Mac they are allowed: in a terminal as typed, on the page after a confirmation.
const NOT_REMOTE: &[&str] = &[
    "--dangerously-skip-permissions",
    "--allow-dangerously-skip-permissions",
    "--mcp-config",
    "--plugin-dir",
    "--plugin",
    "--channels",
    "--dangerously-load-development-channels",
    "--remote-control",
    "--rc",
];

fn flag_name(arg: &str) -> &str {
    arg.split('=').next().unwrap_or(arg)
}

/// The flags among `args` that switch the permission prompts off or load extra code.
pub fn risky_flags(args: &[String]) -> Vec<String> {
    let mut found = Vec::new();
    for (i, arg) in args.iter().enumerate() {
        let name = flag_name(arg);
        if NOT_REMOTE.iter().any(|f| name == *f) || name.starts_with("--plugin") {
            found.push(name.to_string());
        }
        if name == "--permission-mode" {
            let value = arg.split_once('=').map(|(_, v)| v).or_else(|| args.get(i + 1).map(String::as_str));
            if value == Some("bypassPermissions") {
                found.push("--permission-mode bypassPermissions".to_string());
            }
        }
    }
    found
}

/// Why these flags cannot be used, or `Ok` when they can. With `restricted`, the risky ones are
/// refused: that is how every request from Telegram is checked, and a request from the page unless
/// the person there has confirmed them.
pub fn check_flags(args: &[String], restricted: bool) -> Result<()> {
    for arg in args {
        let name = flag_name(arg);
        if NEVER.contains(&name) {
            bail!("the flag {name} cannot be used with clb");
        }
        if crate::headless::MANAGED.contains(&name) {
            bail!("the flag {name} cannot be used with clb: it sets that itself for a headless session");
        }
    }
    if restricted {
        if let Some(flag) = risky_flags(args).first() {
            bail!("{flag} can only be used from the Mac itself, not from Telegram");
        }
    }
    Ok(())
}

fn has_flag(args: &[String], names: &[&str]) -> bool {
    args.iter().any(|a| names.contains(&flag_name(a)))
}

/// A short id that is easy to type on a phone.
fn new_id(ctx: &Ctx) -> String {
    const ALPHABET: &[u8] = b"abcdefghjkmnpqrstuvwxyz23456789";
    loop {
        let bytes = uuid::Uuid::new_v4().into_bytes();
        let id: String = bytes[..4].iter().map(|b| ALPHABET[*b as usize % ALPHABET.len()] as char).collect();
        if !ctx.paths.session_dir(&id).exists() {
            return id;
        }
    }
}

/// A permission rule pattern for everything under a folder.
fn deny_pattern(home: &Path) -> String {
    match home.strip_prefix(crate::util::home_dir()) {
        Ok(rest) => format!("~/{}/**", rest.display()),
        Err(_) => format!("/{}/**", home.display()),
    }
}

/// The settings a session is started with, on top of the account's own. It only adds: hooks that
/// report what happens (they cannot decide anything), and a rule that keeps the session out of
/// clb's own folder, where the bot token is.
pub fn session_settings(exe: &str, session_dir: &Path, clb_home: &Path) -> Value {
    let command = |event: &str| {
        format!("{} hook {} --dir {}", shell_quote(exe), event, shell_quote(&session_dir.display().to_string()))
    };
    let background = |event: &str| json!({"type": "command", "command": command(event), "async": true});
    let mut hooks = Map::new();
    for event in [
        "SessionStart",
        "UserPromptSubmit",
        "Stop",
        "StopFailure",
        "PermissionRequest",
        "PermissionDenied",
        "PostToolUse",
        "PostToolUseFailure",
        "Notification",
        // The model was changed inside the session (/model).
        "PostModelSwitch",
    ] {
        hooks.insert(event.to_string(), json!([{"hooks": [background(event)]}]));
    }
    hooks.insert(
        "PreToolUse".to_string(),
        json!([{"matcher": "AskUserQuestion", "hooks": [background("PreToolUse")]}]),
    );
    // The process is on its way out here, so this one runs to the end before exit.
    hooks.insert(
        "SessionEnd".to_string(),
        json!([{"hooks": [{"type": "command", "command": command("SessionEnd"), "timeout": 1}]}]),
    );
    let pattern = deny_pattern(clb_home);
    json!({
        "hooks": hooks,
        "permissions": {"deny": [format!("Read({pattern})"), format!("Edit({pattern})")]},
    })
}

/// The full command line of a session.
pub fn session_argv(ctx: &Ctx, config_dir: &str, id: &str, settings: &Path, name: Option<&str>, extra: &[String], runner: Option<(&str, &Path)>) -> Vec<String> {
    let mut argv = vec!["/usr/bin/env".to_string()];
    for var in SCRUB {
        argv.push("-u".into());
        argv.push((*var).into());
    }
    if !config_dir.is_empty() {
        argv.push(format!("CLAUDE_CONFIG_DIR={config_dir}"));
    }
    argv.push(format!("CLB_SESSION={id}"));
    if ctx.cfg.scrollback && runner.is_none() {
        // Claude's classic renderer: what it prints stays in the terminal's own scrollback (tmux
        // keeps it), instead of inside Claude's full-screen view where only Claude can scroll.
        argv.push("CLAUDE_CODE_DISABLE_ALTERNATE_SCREEN=1".into());
    }
    // A headless session: clb's runner starts claude and talks to it (see `headless`).
    if let Some((exe, dir)) = runner {
        argv.extend([exe.to_string(), "headless".into(), "--dir".into(), dir.display().to_string(), "--".into()]);
    }
    argv.push(ctx.cfg.claude_bin.clone());
    if runner.is_some() {
        argv.extend(crate::headless::claude_flags());
    }
    // A resumed session keeps its own id; a new one gets a fresh one.
    if !has_flag(extra, &["--session-id", "-r", "--resume", "-c", "--continue"]) {
        argv.push("--session-id".into());
        argv.push(uuid::Uuid::new_v4().to_string());
    }
    if let Some(name) = name {
        if !has_flag(extra, &["-n", "--name"]) {
            argv.push("--name".into());
            argv.push(name.to_string());
        }
    }
    argv.push("--settings".into());
    argv.push(settings.display().to_string());
    argv.extend(extra.iter().cloned());
    argv
}

/// The folder a session should start in, from what was typed: a path, a saved folder's name, or a
/// saved name followed by a folder inside it (`work/api`). Also returns the saved name when the
/// text was exactly that name.
pub fn resolve_dir(ctx: &Ctx, typed: &str) -> Result<(PathBuf, Option<String>)> {
    let (wanted, saved) = crate::folders::expand(&crate::folders::load(ctx), typed);
    let dir = std::fs::canonicalize(&wanted).map_err(|_| anyhow!("the folder {} does not exist", wanted.display()))?;
    if !dir.is_dir() {
        bail!("{} is not a folder", dir.display());
    }
    Ok((dir, saved))
}

pub fn launch(ctx: &Ctx, req: NewSession) -> Result<SessionMeta> {
    let account = ctx.account(req.account)?.clone();
    if account.hidden {
        bail!("the account {} is hidden in clb; show it first (`clb accounts show {}`, or its switch under All accounts on the page or in the bot)", account.name, account.name);
    }
    let codex = account.provider == crate::config::Provider::Codex;
    let (asked_print, claude_args) = if codex { (false, req.claude_args.to_vec()) } else { print_flags(req.claude_args) };
    let headless = req.headless || account.headless || asked_print;
    if codex {
        if headless { bail!("Codex sessions are interactive only"); }
        if req.origin != "local" && claude_args.iter().any(|a| !matches!(a.as_str(), "--continue" | "--resume")) {
            bail!("pass custom Codex arguments from the local terminal");
        }
        if !Path::new(&ctx.cfg.codex_bin).is_file() { bail!("codex was not found at {} (set codex_bin in the config)", ctx.cfg.codex_bin); }
    } else {
        check_flags(&claude_args, !req.allow_risky)?;
    }
    let prompt = req.prompt.map(str::trim).filter(|p| !p.is_empty());
    if headless && claude_args.iter().enumerate().any(|(i, a)| matches!(a.as_str(), "--resume" | "-r") && claude_args.get(i + 1).map_or(true, |v| v.starts_with('-'))) {
        bail!("a headless session has no list of earlier conversations to pick from: give the conversation's id (--resume <id>) or use --continue");
    }
    if prompt.is_some() && !headless {
        bail!("a first prompt is only for a headless session (--headless); send it to this one once it runs: clb send <id> …");
    }
    let (cwd, saved_name) = resolve_dir(ctx, req.path)?;
    if !codex && !Path::new(&ctx.cfg.claude_bin).exists() {
        bail!("claude was not found at {} (set claude_bin in the config)", ctx.cfg.claude_bin);
    }
    let alive = registry::list(ctx, false).iter().filter(|s| s.alive).count();
    if alive >= ctx.cfg.max_sessions {
        bail!("{alive} sessions are already running (max_sessions = {}); close one first, or raise the limit (Settings on the page, or max_sessions in the config file)", ctx.cfg.max_sessions);
    }

    let id = new_id(ctx);
    let dir = ctx.paths.session_dir(&id);
    std::fs::create_dir_all(&dir)?;
    std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700))?;

    let exe = crate::util::own_path().context("cannot find clb's own path")?;
    let settings_path = dir.join("settings.json");
    if !codex {
        let settings = session_settings(&exe.display().to_string(), &dir, &ctx.paths.home);
        write_private(&settings_path, &serde_json::to_string_pretty(&settings)?)?;
    }

    // The name shown in lists: the one given, else the saved folder's name, else the folder's own.
    let display_name = match (req.name, saved_name) {
        (Some(n), _) if !n.trim().is_empty() => n.trim().to_string(),
        (_, Some(saved)) => saved,
        _ => cwd.file_name().map(|s| s.to_string_lossy().to_string()).unwrap_or_else(|| "root".to_string()),
    };
    let exe_text = exe.display().to_string();
    let runner = headless.then_some((exe_text.as_str(), dir.as_path()));
    let argv = if codex {
        let mut args = vec!["/usr/bin/env".to_string()];
        for var in SCRUB.iter().chain(crate::accounts::codex_scrub()) {
            args.extend(["-u".into(), (*var).into()]);
        }
        args.extend([format!("CODEX_HOME={}", account.config_dir), format!("CLB_SESSION={id}"), ctx.cfg.codex_bin.clone(), "--no-alt-screen".into()]);
        // Respect an explicit approval policy supplied by the local caller.
        if account.auto_approve && !claude_args.iter().take_while(|a| a.as_str() != "--").any(|a| {
            a.starts_with("-a") || a == "--ask-for-approval" || a.starts_with("--ask-for-approval=")
        }) {
            args.extend(["--ask-for-approval".into(), "never".into()]);
        }
        for a in claude_args {
            match a.as_str() {
                "--continue" => args.extend(["resume".into(), "--last".into()]),
                "--resume" => args.push("resume".into()),
                _ => args.push(a),
            }
        }
        args
    } else {
        session_argv(ctx, &account.config_dir, &id, &settings_path, req.name.filter(|n| !n.trim().is_empty()), &claude_args, runner)
    };
    let meta = SessionMeta {
        id: id.clone(),
        account: account.name.clone(),
        config_dir: account.config_dir.clone(),
        cwd: cwd.display().to_string(),
        name: display_name,
        argv: argv.clone(),
        created_at: now_secs(),
        origin: req.origin.to_string(),
        headless,
    };
    write_private(&dir.join("meta.json"), &serde_json::to_string_pretty(&meta)?)?;
    journal::append(&dir, "clb", "Launched", json!({"origin": req.origin, "account": account.name, "cwd": meta.cwd, "headless": headless}))?;
    // The first prompt waits in the session's inbox; the runner takes it when it starts.
    if let Some(prompt) = prompt {
        let text = crate::input::sanitize(prompt);
        crate::headless::post(&dir, json!({"prompt": [{"text": text}]}))?;
        journal::append(&dir, "clb", "Send", json!({"origin": req.origin, "chars": text.chars().count(), "text": crate::util::truncate(&crate::snippets::redact(&ctx.paths.home, &text), 2000), "now": false}))?;
    }
    // A name given at the start is the user's own name for the session; Claude gets it too (--name).
    if let Some(given) = req.name.map(str::trim).filter(|n| !n.is_empty()) {
        journal::append(&dir, "clb", "Name", json!({"name": given, "synced": true, "origin": req.origin}))?;
    }

    if let Err(e) = ctx.tmux().new_session(&meta.tmux_name(), &cwd, ctx.cfg.cols, ctx.cfg.rows, &argv) {
        let _ = std::fs::remove_dir_all(&dir);
        return Err(e);
    }
    crate::recent::note(ctx, &meta.cwd);
    Ok(meta)
}

/// The flags for how a new session starts its conversation: a new one, the most recent one of
/// that folder, or one picked from Claude's own list of earlier conversations.
pub fn conversation_flags(mode: &str) -> Result<Vec<String>> {
    match mode {
        "" | "new" => Ok(Vec::new()),
        "continue" => Ok(vec!["--continue".to_string()]),
        "pick" => Ok(vec!["--resume".to_string()]),
        other => bail!("{other:?} is not a way to start: use new, continue or pick"),
    }
}

/// The flags a session was started with by the user, without the ones that say which
/// conversation to open and what to call it (a resume sets those itself).
fn carried_flags(argv: &[String]) -> Vec<String> {
    let Some(settings) = argv.iter().position(|a| a == "--settings") else { return Vec::new() };
    let extra = argv.get(settings + 2..).unwrap_or(&[]);
    let mut kept = Vec::new();
    let mut i = 0;
    while i < extra.len() {
        let name = flag_name(&extra[i]);
        let takes_value = matches!(name, "--resume" | "-r" | "--session-id" | "--name" | "-n");
        if takes_value || matches!(name, "--continue" | "-c" | "--fork-session") {
            // Skip the flag, and its value when it has one (`--resume` alone has none).
            let has_value = takes_value && !extra[i].contains('=') && extra.get(i + 1).map_or(false, |v| !v.starts_with('-'));
            i += if has_value { 2 } else { 1 };
            continue;
        }
        kept.push(extra[i].clone());
        i += 1;
    }
    kept
}

/// Open an ended session again: the same Claude conversation, in the same folder, under the same
/// account, with the same name. The ended session's record is replaced by the new one.
pub fn resume(ctx: &Ctx, id: &str, origin: &str, allow_risky: bool) -> Result<SessionMeta> {
    let old = registry::get(ctx, id)?;
    if old.alive {
        bail!("session {id} is still running; open it instead of resuming it");
    }
    let account = old.meta.account.clone();
    reopen(ctx, &old, &account, origin, allow_risky)
}

/// Open an ended session's conversation again under an account (its own, or the one it is moved
/// to, see `transfer`): in the same folder, with the same name and flags, in its place in the
/// list. The ended session's record is replaced by the new one.
pub fn reopen(ctx: &Ctx, old: &SessionView, account: &str, origin: &str, allow_risky: bool) -> Result<SessionMeta> {
    if old.meta.is_codex() || ctx.account(account)?.provider == crate::config::Provider::Codex {
        bail!("use clb new -a {account} -p <folder> --pick to pick a Codex conversation");
    }
    let id = &old.meta.id;
    let Some(conversation) = old.resume_id() else {
        bail!("session {id} never got as far as a Claude conversation, so there is nothing to resume");
    };
    let mut flags = vec!["--resume".to_string(), conversation];
    flags.extend(carried_flags(&old.meta.argv));
    // Started in a saved folder: start there by its name again, so the session keeps that name.
    let saved = crate::folders::load(ctx).into_iter().find(|f| f.name == old.meta.name && f.path == old.meta.cwd);
    let path = saved.map_or(old.meta.cwd.clone(), |f| f.name);
    let name = (old.named_by == "you").then(|| old.name.clone());
    let meta = launch(
        ctx,
        // A headless session comes back headless: its account may pay for nothing else.
        NewSession { account, path: &path, name: name.as_deref(), claude_args: &flags, origin, allow_risky, headless: old.meta.headless, prompt: None },
    )?;
    let dir = ctx.paths.session_dir(&meta.id);
    // Claude's own name is shown at once, before Claude has drawn its title again.
    if old.named_by == "claude" {
        let _ = journal::append(&dir, "clb", "Title", json!({"title": old.name}));
    }
    let _ = journal::append(&dir, "clb", "Resumed", json!({"origin": origin, "from": old.meta.id}));
    // What was sent to it can be gone back through again (↑ in the page's message box), and it
    // keeps its group and its place in the list.
    let prompts: Vec<String> = crate::prompts::of(&ctx.paths.session_dir(&old.meta.id)).into_iter().rev().collect();
    if !prompts.is_empty() {
        let _ = journal::append(&dir, "clb", "History", json!({"prompts": prompts}));
    }
    let _ = crate::layout::edit(&ctx.paths.home, |l| {
        l.replace(&old.meta.id, &meta.id);
        Ok(())
    });
    // A pane that stayed on screen after an error is closed with its record.
    let tmux = ctx.tmux();
    if tmux.has_session(&old.meta.tmux_name()) {
        let _ = tmux.kill_session(&old.meta.tmux_name());
    }
    let _ = std::fs::remove_dir_all(ctx.paths.session_dir(&old.meta.id));
    Ok(meta)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(list: &[&str]) -> Vec<String> {
        list.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn flags_that_are_never_allowed() {
        for bad in [&["--settings", "x.json"][..], &["--bg"], &["--settings=x"], &["--output-format", "json"], &["--input-format=text"]] {
            assert!(check_flags(&args(bad), false).is_err(), "{bad:?}");
            assert!(check_flags(&args(bad), true).is_err(), "{bad:?}");
        }
        // `-p` asks for a headless session; it is taken out, not refused.
        assert_eq!(print_flags(&args(&["-p", "--model", "haiku"])), (true, args(&["--model", "haiku"])));
        assert_eq!(print_flags(&args(&["--print"])), (true, Vec::new()));
        assert_eq!(print_flags(&args(&["--model", "opus"])), (false, args(&["--model", "opus"])));
        assert!(check_flags(&args(&["--model", "opus", "--permission-mode", "plan"]), false).is_ok());
    }

    #[test]
    fn dangerous_flags_only_from_the_mac() {
        let risky: [&[&str]; 6] = [
            &["--dangerously-skip-permissions"],
            &["--permission-mode", "bypassPermissions"],
            &["--permission-mode=bypassPermissions"],
            &["--mcp-config", "x.json"],
            &["--plugin-dir", "/tmp/p"],
            &["--channels", "plugin:x"],
        ];
        for flags in risky {
            assert!(check_flags(&args(flags), true).is_err(), "{flags:?}");
            assert!(check_flags(&args(flags), false).is_ok(), "{flags:?}");
            assert_eq!(risky_flags(&args(flags)).len(), 1, "{flags:?}");
        }
        assert!(check_flags(&args(&["--permission-mode", "plan", "--model", "fable"]), true).is_ok());
        assert!(risky_flags(&args(&["--permission-mode", "plan", "--model", "fable"])).is_empty());
    }

    #[test]
    fn the_flags_a_resumed_session_keeps() {
        let argv = args(&[
            "/usr/bin/env", "-u", "CLAUDECODE", "CLB_SESSION=k3f9", "/bin/claude", "--session-id", "old-id", "--name", "at start",
            "--settings", "/x/settings.json", "--model", "opus", "--resume", "abc", "--permission-mode", "plan", "--continue", "--name=x", "-n", "y",
        ]);
        assert_eq!(carried_flags(&argv), args(&["--model", "opus", "--permission-mode", "plan"]));
        // `--resume` with no id (Claude's own list) takes nothing with it.
        let picked = args(&["/bin/claude", "--settings", "s.json", "--resume", "--model", "fable"]);
        assert_eq!(carried_flags(&picked), args(&["--model", "fable"]));
        assert!(carried_flags(&args(&["/bin/claude"])).is_empty());
    }

    #[test]
    fn ways_to_start_a_conversation() {
        assert!(conversation_flags("new").unwrap().is_empty());
        assert!(conversation_flags("").unwrap().is_empty());
        assert_eq!(conversation_flags("continue").unwrap(), ["--continue"]);
        assert_eq!(conversation_flags("pick").unwrap(), ["--resume"]);
        assert!(conversation_flags("--dangerously-skip-permissions").is_err());
    }

    #[test]
    fn settings_only_add_observing_hooks_and_protect_clb() {
        let home = crate::util::home_dir().join(".clb");
        let s = session_settings("/a b/clb", &home.join("sessions/k3f9"), &home);
        let stop = &s["hooks"]["Stop"][0]["hooks"][0];
        assert_eq!(stop["async"], true, "a background hook cannot return a decision");
        assert!(stop["command"].as_str().unwrap().starts_with("'/a b/clb' hook Stop --dir '"));
        assert_eq!(s["hooks"]["PreToolUse"][0]["matcher"], "AskUserQuestion");
        assert!(s["hooks"]["SessionEnd"][0]["hooks"][0].get("async").is_none());
        assert_eq!(s["permissions"]["deny"][0], "Read(~/.clb/**)");
        assert_eq!(s["permissions"]["deny"][1], "Edit(~/.clb/**)");
        assert!(s.get("statusLine").is_none(), "the status line is left alone");

        let elsewhere = session_settings("/clb", Path::new("/tmp/h/sessions/x"), Path::new("/tmp/h"));
        assert_eq!(elsewhere["permissions"]["deny"][0], "Read(//tmp/h/**)");
    }
}
