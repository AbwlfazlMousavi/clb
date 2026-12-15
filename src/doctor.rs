//! `clb doctor`: check that everything clb needs is in place, and say what to do when it is not.
//! The same checks are shown by the page.

use crate::accounts;
use crate::config::{Config, Ctx};
use crate::usage;
use crate::util::now_secs;
use std::path::Path;
use std::process::{Command, Stdio};

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Level {
    Ok,
    Problem,
    Note,
}

impl Level {
    pub fn word(&self) -> &'static str {
        match self {
            Level::Ok => "ok",
            Level::Problem => "problem",
            Level::Note => "note",
        }
    }
}

#[derive(Clone, Debug)]
pub struct Check {
    pub level: Level,
    pub text: String,
}

pub struct Report {
    pub checks: Vec<Check>,
    /// Each account and whether the CLI says it is logged in (`None` = it could not be asked).
    pub logins: Vec<(String, Option<bool>)>,
}

impl Report {
    pub fn problems(&self) -> usize {
        self.checks.iter().filter(|c| c.level == Level::Problem).count()
    }
}

fn version(bin: &str, arg: &str) -> Option<String> {
    let out = Command::new(bin).arg(arg).stdin(Stdio::null()).stderr(Stdio::null()).output().ok()?;
    out.status.success().then(|| String::from_utf8_lossy(&out.stdout).trim().to_string())
}

pub fn report(ctx: &Ctx) -> Report {
    let mut checks = Vec::new();
    let mut check = |ok: bool, good: String, bad: String| {
        checks.push(if ok { Check { level: Level::Ok, text: good } } else { Check { level: Level::Problem, text: bad } });
    };

    let tmux = version(&ctx.cfg.tmux_bin, "-V");
    check(
        tmux.is_some(),
        format!("{} ({})", tmux.clone().unwrap_or_default(), ctx.cfg.tmux_bin),
        format!("tmux was not found at {} (install it: brew install tmux)", ctx.cfg.tmux_bin),
    );

    if ctx.cfg.shown().any(|a| a.provider == crate::config::Provider::Codex) {
        let codex = version(&ctx.cfg.codex_bin, "--version");
        check(codex.is_some(), format!("{} ({})", codex.unwrap_or_default(), ctx.cfg.codex_bin),
            format!("codex was not found at {} (set codex_bin in the config)", ctx.cfg.codex_bin));
    }
    if ctx.cfg.shown().any(|a| a.provider == crate::config::Provider::Claude) {
        let claude = version(&ctx.cfg.claude_bin, "--version");
        check(
            claude.is_some(),
            format!("claude {} ({})", claude.unwrap_or_default(), ctx.cfg.claude_bin),
            format!("claude was not found at {} (set claude_bin in the config)", ctx.cfg.claude_bin),
        );
    }

    let hidden = ctx.cfg.accounts.iter().filter(|a| a.hidden).count();
    check(
        ctx.cfg.shown().next().is_some(),
        format!(
            "{} accounts shown in clb{}",
            ctx.cfg.shown().count(),
            if hidden > 0 { format!(" ({hidden} hidden: `clb accounts --all`)") } else { String::new() }
        ),
        "no account is shown in clb (`clb accounts --all` lists them; `clb accounts show <name>`)".to_string(),
    );
    let now = now_secs();
    let usage_dir = Path::new(&ctx.cfg.usage_dir);
    let mut logins = Vec::new();
    for account in ctx.cfg.shown() {
        let logged_in = accounts::logged_in(&ctx.cfg, account);
        logins.push((account.name.clone(), logged_in));
        let numbers = usage::read(usage_dir, &account.usage_key, now).line(now);
        check(
            logged_in != Some(false),
            format!("account {}: {} · {numbers}", account.name, if logged_in == Some(true) { "logged in" } else { "login not checked" }),
            format!("account {} is not logged in (`clb accounts login {}`, or hide it: `clb accounts hide {}`)", account.name, account.name, account.name),
        );
        // The usage feed writes an account's numbers only while its status line runs through it.
        if account.provider == crate::config::Provider::Claude && crate::feed::wired(&ctx.cfg, &account.config_dir) == Some(false) {
            check(
                false,
                String::new(),
                format!(
                    "account {}: its status line does not go through the usage feed (~/.claude-usage/feed), so clb has no usage for it; `clb accounts show {}` puts it through",
                    account.name, account.name
                ),
            );
        }
    }
    check(
        usage_dir.is_dir(),
        format!("usage numbers are read from {}", usage_dir.display()),
        format!("{} does not exist, so no usage numbers can be shown", usage_dir.display()),
    );

    let private = Config::is_private(&ctx.paths);
    check(
        private,
        format!("{} is private", ctx.paths.config().display()),
        format!("{} can be read by other users (fix: chmod 600 {})", ctx.paths.config().display(), ctx.paths.config().display()),
    );

    let mut note = |text: &str| checks.push(Check { level: Level::Note, text: text.to_string() });
    let tg = &ctx.cfg.telegram;
    if tg.token.is_empty() {
        note("Telegram: no bot token yet (put it in the config, then `clb pair`)");
    } else if tg.chat_id == 0 {
        note("Telegram: the token is set; run `clb pair` to connect your chat");
    } else if crate::daemon::service_running(ctx) {
        note("Telegram: token set, a chat is paired, and the bot is running in the background");
    } else {
        note("Telegram: token set and a chat is paired (start the bot with `clb serve`)");
    }
    if ctx.paths.lock_flag().exists() {
        note("the Telegram bot is frozen (`clb unlock`)");
    }
    note("if a session cannot open files in Desktop, Documents or Downloads, give Full Disk Access to the terminal app that starts clb (System Settings → Privacy & Security)");
    Report { checks, logins }
}

pub fn run(ctx: &Ctx) -> i32 {
    let report = report(ctx);
    for check in &report.checks {
        let label = match check.level {
            Level::Ok => "ok      ",
            Level::Problem => "PROBLEM ",
            Level::Note => "note    ",
        };
        println!("{label} {}", check.text);
    }
    match report.problems() {
        0 => {
            println!("\nall good");
            0
        }
        n => {
            println!("\n{n} problem(s)");
            1
        }
    }
}
