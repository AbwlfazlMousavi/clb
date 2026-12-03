//! `clb serve`: the Telegram bot's loop, and `clb pair`: connecting the bot to one chat.
//! Also starting and stopping the bot in the background, for the terminal and for the page.

use crate::config::{Config, Ctx};
use crate::util::{now_ms, sleep_ms};
use crate::telegram::api::{Api, TgError, Update};
use crate::telegram::bot::Bot;
use anyhow::{anyhow, bail, Result};
use serde_json::Value;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, RecvTimeoutError, Sender};
use std::sync::Arc;
use std::time::{Duration, Instant};

enum Polled {
    Updates(Vec<Value>),
    /// The loop cannot go on (another reader on the same token, or the token was refused).
    Fatal(String),
}

fn ready(ctx: &Ctx) -> Result<Api> {
    if ctx.cfg.telegram.token.trim().is_empty() {
        bail!("there is no bot token yet: create a bot with @BotFather and put its token in {}", ctx.paths.config().display());
    }
    if !Config::is_private(&ctx.paths) {
        bail!("{0} can be read by other users; run: chmod 600 {0}", ctx.paths.config().display());
    }
    Api::new(&ctx.cfg.telegram)
}

fn explain(e: TgError) -> anyhow::Error {
    match e.code {
        Some(401) | Some(404) => anyhow!("Telegram does not accept the bot token in the config"),
        Some(409) => anyhow!("another program is already reading this bot's messages; one token can only be used in one place"),
        None => anyhow!("{e} (if Telegram is not reachable from this network, set a proxy in the config)"),
        _ => anyhow!("{e}"),
    }
}

/// Ask Telegram for updates again and again, and hand them to the main loop.
fn poll_loop(api: Api, mut offset: i64, tx: Sender<Polled>) {
    let mut backoff = 1;
    loop {
        match api.get_updates(offset, 50) {
            Ok(list) => {
                backoff = 1;
                if list.is_empty() {
                    continue;
                }
                // Move past these before acting on them: an update is handled at most once.
                if let Some(last) = list.iter().filter_map(|u| u.get("update_id").and_then(Value::as_i64)).max() {
                    offset = last + 1;
                }
                if tx.send(Polled::Updates(list)).is_err() {
                    return;
                }
            }
            Err(e) if matches!(e.code, Some(401) | Some(404) | Some(409)) => {
                let _ = tx.send(Polled::Fatal(explain(e).to_string()));
                return;
            }
            Err(e) => {
                eprintln!("{e}; trying again in {backoff}s");
                std::thread::sleep(Duration::from_secs(backoff));
                backoff = (backoff * 2).min(30);
            }
        }
    }
}

pub fn serve(ctx: Ctx) -> Result<i32> {
    let api = ready(&ctx)?;
    if ctx.cfg.telegram.chat_id == 0 {
        bail!("no chat is paired yet: run `clb pair` first");
    }
    let me = api.get_me().map_err(explain)?;
    let offset = api.skip_backlog().map_err(explain)?;
    println!(
        "clb bot @{} is running. Only chat {} can use it. Ctrl+C stops it; the sessions keep running.",
        me.username.unwrap_or_default(),
        ctx.cfg.telegram.chat_id
    );

    let stop = Arc::new(AtomicBool::new(false));
    for signal in [signal_hook::consts::SIGINT, signal_hook::consts::SIGTERM, signal_hook::consts::SIGHUP] {
        signal_hook::flag::register(signal, stop.clone())?;
    }
    let (tx, rx) = mpsc::channel();
    let poller = api.clone();
    std::thread::spawn(move || poll_loop(poller, offset, tx));

    let mut bot = Bot::new(ctx, api);
    bot.startup();
    let mut code = 0;
    while !stop.load(Ordering::Relaxed) {
        match rx.recv_timeout(Duration::from_millis(400)) {
            Ok(Polled::Updates(list)) => {
                for update in &list {
                    bot.on_update(update);
                }
            }
            Ok(Polled::Fatal(why)) => {
                eprintln!("clb: {why}");
                code = 1;
                break;
            }
            Err(RecvTimeoutError::Timeout) => {}
            Err(RecvTimeoutError::Disconnected) => break,
        }
        bot.tick();
    }
    if code == 0 {
        bot.shutdown();
    }
    println!("the bot has stopped");
    Ok(code)
}

/// The name of the tmux session that holds a bot started in the background.
pub const SERVICE: &str = "clb-service";

/// Whether the bot is running in the background.
pub fn service_running(ctx: &Ctx) -> bool {
    ctx.tmux().panes().get(SERVICE).map_or(false, |pane| !pane.dead)
}

/// Start the bot in the background (`clb serve -d`). Returns false when it was running already.
pub fn start_service(ctx: &Ctx) -> Result<bool> {
    let tmux = ctx.tmux();
    if service_running(ctx) {
        return Ok(false);
    }
    if tmux.has_session(SERVICE) {
        let _ = tmux.kill_session(SERVICE);
    }
    let exe = crate::util::own_path()?;
    let argv = vec![
        "/usr/bin/env".to_string(),
        format!("CLB_HOME={}", ctx.paths.home.display()),
        exe.display().to_string(),
        "serve".to_string(),
    ];
    tmux.new_session(SERVICE, &ctx.paths.home, 100, 30, &argv)?;
    // A wrong token or a missing chat id ends it at once; say why instead of failing silently.
    let started = now_ms();
    while now_ms() - started < 2500 {
        sleep_ms(250);
        match tmux.panes().get(SERVICE) {
            None => bail!("the bot stopped right after starting; run `clb serve` in a terminal to see why"),
            Some(pane) if pane.dead => {
                let text = crate::screen::snapshot(ctx, SERVICE, 0).unwrap_or_default();
                let _ = tmux.kill_session(SERVICE);
                // Keep the reason, drop tmux's own "Pane is dead" line.
                let reason: Vec<&str> = text.lines().filter(|l| !l.starts_with("Pane is dead") && !l.trim().is_empty()).collect();
                bail!("the bot could not start: {}", reason.join(" ").trim_start_matches("clb: "));
            }
            Some(_) => {}
        }
    }
    Ok(true)
}

/// Stop a bot that runs in the background. Returns false when none was running.
pub fn stop_service(ctx: &Ctx) -> Result<bool> {
    let tmux = ctx.tmux();
    if !tmux.has_session(SERVICE) {
        return Ok(false);
    }
    tmux.kill_session(SERVICE)?;
    Ok(true)
}

fn pairing_code() -> String {
    const ALPHABET: &[u8] = b"ABCDEFGHJKLMNPQRSTUVWXYZ23456789";
    uuid::Uuid::new_v4().into_bytes()[..8].iter().map(|b| ALPHABET[*b as usize % ALPHABET.len()] as char).collect()
}

/// Connect the bot to one chat. `show` is given the code and the bot's name once; the chat that
/// then sends exactly that code to the bot becomes the only chat the bot listens to. Setting
/// `cancel` ends the wait. Returns the paired chat's id.
pub fn pair_flow(ctx: &Ctx, show: &mut dyn FnMut(&str, &str), cancel: &AtomicBool) -> Result<i64> {
    if service_running(ctx) {
        bail!("the bot is running; stop it first (one bot token can only be read in one place)");
    }
    let api = ready(ctx)?;
    let me = api.get_me().map_err(explain)?;
    let mut offset = api.skip_backlog().map_err(explain)?;
    let code = pairing_code();
    show(&code, &me.username.unwrap_or_default());
    let deadline = Instant::now() + Duration::from_secs(300);
    let mut wrong = 0;
    while Instant::now() < deadline {
        if cancel.load(Ordering::Relaxed) {
            bail!("pairing was cancelled");
        }
        let updates = match api.get_updates(offset, 4) {
            Ok(list) => list,
            Err(e) if matches!(e.code, Some(401) | Some(404) | Some(409)) => return Err(explain(e)),
            Err(e) => {
                eprintln!("{e}; trying again");
                std::thread::sleep(Duration::from_secs(3));
                continue;
            }
        };
        for raw in updates {
            if let Some(id) = raw.get("update_id").and_then(Value::as_i64) {
                offset = offset.max(id + 1);
            }
            let Ok(update) = serde_json::from_value::<Update>(raw) else { continue };
            let Some(message) = update.message else { continue };
            let from_person = message.from.as_ref().map_or(false, |u| !u.is_bot && u.id == message.chat.id);
            if message.chat.kind != "private" || !from_person {
                continue;
            }
            if message.text.as_deref().map(str::trim) == Some(code.as_str()) {
                Config::set_chat_id(&ctx.paths, message.chat.id)?;
                // Confirm the update so it is not read again by `clb serve`.
                let _ = api.get_updates(offset, 0);
                let _ = api.send(
                    message.chat.id,
                    "Paired. This chat is now the only one that can use this bot. Start the bot on the Mac (clb serve, or the Telegram panel of the page), then send /menu here.",
                    false,
                    None,
                    None,
                );
                return Ok(message.chat.id);
            }
            wrong += 1;
            if wrong >= 5 {
                bail!("too many wrong codes were sent to the bot; start pairing again for a new code");
            }
        }
    }
    bail!("no code arrived in 5 minutes; start pairing again")
}

/// `clb pair`: the pairing steps in a terminal.
pub fn pair(ctx: &Ctx) -> Result<i32> {
    let never = AtomicBool::new(false);
    let mut show = |code: &str, bot: &str| {
        println!("In Telegram, open @{bot} and send it this code within 5 minutes:\n\n    {code}\n");
        println!("Waiting…");
    };
    let chat = pair_flow(ctx, &mut show, &never)?;
    println!("paired with chat {chat}. Start the bot with `clb serve`.");
    Ok(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pairing_codes_are_long_and_different() {
        let a = pairing_code();
        let b = pairing_code();
        assert_eq!(a.len(), 8);
        assert_ne!(a, b);
        assert!(a.chars().all(|c| c.is_ascii_uppercase() || c.is_ascii_digit()));
    }
}
