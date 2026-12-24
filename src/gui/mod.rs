//! `clb gui`: a web page for clb, served only on this Mac.
//!
//! The server listens on 127.0.0.1 and nowhere else. Every request that does something needs a
//! private key that only exists in the link `clb gui` opens; the key travels in a request header,
//! which a page from another site cannot send. The `Host` and `Origin` of every request are checked
//! too, so a web site cannot reach the server through a made-up name for this Mac.
//!
//! Like the rest of clb, the page only does what the person using it asks for: it never starts a
//! turn, answers a dialog or picks an account by itself.

use crate::config::{write_private, Config, Ctx};
use crate::keys::Key;
use crate::state::{SessionView, Status};
use crate::util::{fmt_dur, home_dir, now_secs, one_line, pid_alive, short_path, sleep_ms};
use crate::{accounts, agents, close, control, daemon, dialog, doctor, files, folders, hints, input, launch, naming, recent, registry, screen, shell, usage};
use anyhow::{anyhow, bail, Result};
use serde_json::{json, Value};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, RwLock};
use std::time::{Duration, Instant};
use tiny_http::{Header, Method, Request, Response, Server};

const INDEX: &str = include_str!("index.html");
const SCRIPT: &str = include_str!("app.js");
const STYLE: &str = include_str!("app.css");
const ICON: &str = include_str!("icon.svg");

/// The name of the tmux session that holds a server started with `clb gui -d`.
pub const SESSION: &str = "clb-gui";
/// The largest request body that is read (a long prompt fits many times over).
const MAX_BODY: usize = 256 * 1024;
const WORKERS: usize = 4;
/// The page's screen box, in characters: a session it shows is given this size, within these bounds.
const FIT_COLS: (u64, u64) = (40, 400);
const FIT_ROWS: (u64, u64) = (10, 200);
/// How long after the page last looked a session gets its own size back (`cols` and `rows` in the
/// config: the size the phone reads well). `CLB_PAGE_FIT_GRACE_MS` changes it, for the tests.
const FIT_GRACE: Duration = Duration::from_secs(45);
/// Another tab of the page that shows the same session, in a box of another size, waits this long
/// for its turn, so that two tabs do not resize the session back and forth.
const FIT_OTHER_TAB: Duration = Duration::from_secs(3);
/// Only this page's own files may load or run; nothing from anywhere else.
const CONTENT_POLICY: &str = "default-src 'none'; script-src 'self'; style-src 'self'; connect-src 'self'; img-src 'self' data: blob:; base-uri 'none'; form-action 'none'; frame-ancestors 'none'";

pub struct Options {
    pub detach: bool,
    pub stop: bool,
    pub no_open: bool,
    pub port: u16,
}

/// Where connecting the Telegram bot to a chat stands, when it was started from the page.
#[derive(Clone, Debug, Default)]
enum Pairing {
    #[default]
    Idle,
    Starting,
    /// The code is shown; waiting for it to arrive at the bot.
    Waiting { code: String, bot: String },
    Done { chat_id: i64 },
    Failed { error: String },
}

impl Pairing {
    fn json(&self) -> Value {
        match self {
            Pairing::Idle => json!({"step": "idle"}),
            Pairing::Starting => json!({"step": "starting"}),
            Pairing::Waiting { code, bot } => json!({"step": "waiting", "code": code, "bot": bot}),
            Pairing::Done { chat_id } => json!({"step": "done", "chat_id": chat_id}),
            Pairing::Failed { error } => json!({"step": "failed", "error": error}),
        }
    }
}

struct App {
    /// Read again after the page changes the config (a token, a pairing, new accounts).
    ctx: RwLock<Ctx>,
    key: String,
    port: u16,
    cache: Mutex<registry::Cache>,
    /// Set to end the server: by a signal, or by "stop the page" on the page itself.
    stop: Arc<AtomicBool>,
    pairing: Arc<Mutex<Pairing>>,
    pair_cancel: Arc<AtomicBool>,
    /// How busy this Mac (and the second machine, when there is one) is, read by a thread of its own.
    hardware: Arc<Mutex<Vec<crate::hardware::Machine>>>,
    /// When the config file was last read: one changed elsewhere (`clb accounts hide`, the bot) is read again.
    config_seen: Mutex<Option<std::time::SystemTime>>,
    /// The sessions sized to the page's screen box (by tmux name), and when the page last looked.
    fitted: Mutex<std::collections::HashMap<String, Fitted>>,
    fit_grace: Duration,
}

/// A session whose terminal the page sized to its screen box, as a Terminal window would.
struct Fitted {
    /// The tab of the page that asked (each tab names itself).
    viewer: String,
    size: (u16, u16),
    seen: Instant,
}

impl App {
    fn ctx(&self) -> Ctx {
        self.ctx.read().unwrap_or_else(|p| p.into_inner()).clone()
    }

    fn reload(&self) {
        let mut ctx = self.ctx.write().unwrap_or_else(|p| p.into_inner());
        *self.config_seen.lock().unwrap_or_else(|p| p.into_inner()) = config_time(&ctx);
        if let Ok(cfg) = Config::load(&ctx.paths) {
            ctx.cfg = cfg;
        }
    }

    /// Read the config again when it changed since it was last read.
    fn reload_if_changed(&self) {
        let now = config_time(&self.ctx());
        if now != *self.config_seen.lock().unwrap_or_else(|p| p.into_inner()) {
            self.reload();
        }
    }

    fn pairing(&self) -> Pairing {
        self.pairing.lock().unwrap_or_else(|p| p.into_inner()).clone()
    }
}

/// Everything that can be done with a `clb` command can be done on the page: each command, and the
/// request the page makes for it. A test fails when a command is added without an entry here, when
/// the server does not answer a listed request, or when the page's script never makes it.
pub const PARITY: &[(&str, &[&str])] = &[
    // `init` writes the first config; the page cannot run before it. What it does afterwards
    // (finding the accounts on this Mac) is "Look for new accounts".
    ("init", &["accounts-rescan"]),
    ("doctor", &["doctor"]),
    ("accounts", &["state", "doctor", "accounts-rescan", "accounts-all", "account-add", "account-login", "account-show", "account-auto-approve", "account-credit"]),
    ("new", &["new", "attach"]),
    ("ls", &["state", "others"]),
    ("ws", &["state", "ws-group", "ws-ungroup", "ws-rename", "ws-drop"]),
    ("hw", &["state"]),
    ("usage", &["usage-read"]),
    ("attach", &["attach"]),
    ("send", &["send"]),
    ("suggest", &["screen"]),
    ("key", &["key"]),
    ("answer", &["answer"]),
    ("choose", &["choose"]),
    ("hints", &["hints"]),
    ("screen", &["screen"]),
    ("result", &["result"]),
    ("cancel", &["cancel"]),
    ("close", &["close", "close-all"]),
    ("rm", &["forget", "forget-ended"]),
    ("mode", &["mode"]),
    ("model", &["model"]),
    ("rename", &["rename"]),
    ("resume", &["resume"]),
    ("move", &["move"]),
    ("folder", &["folder-add", "folder-rm", "state"]),
    // The full-screen list is the terminal's version of the page itself.
    ("ui", &["state", "screen"]),
    // Starting the page is how one gets here; stopping it is on the page.
    ("gui", &["stop-page"]),
    ("serve", &["telegram-start", "telegram-save", "telegram"]),
    ("stop", &["telegram-stop"]),
    ("pair", &["pair-start", "pair-status", "pair-cancel"]),
    ("lock", &["lock"]),
    ("unlock", &["unlock"]),
];

/// What an API call answers: a JSON value, or a status with a JSON error.
type Answer = std::result::Result<Value, (u16, Value)>;

fn config_time(ctx: &Ctx) -> Option<std::time::SystemTime> {
    std::fs::metadata(ctx.paths.config()).and_then(|m| m.modified()).ok()
}

fn fail(status: u16, message: impl std::fmt::Display) -> (u16, Value) {
    (status, json!({"error": message.to_string()}))
}

// ---- where a running server is written down ----------------------------------------------------

fn info_file(ctx: &Ctx) -> PathBuf {
    ctx.paths.run_dir().join("gui.json")
}

struct Info {
    port: u16,
    key: String,
    pid: i32,
}

fn read_info(ctx: &Ctx) -> Option<Info> {
    let value: Value = serde_json::from_str(&std::fs::read_to_string(info_file(ctx)).ok()?).ok()?;
    Some(Info {
        port: value.get("port")?.as_u64()? as u16,
        key: value.get("key")?.as_str()?.to_string(),
        pid: value.get("pid")?.as_i64()? as i32,
    })
}

/// The link to the page. The key is in the part after `#`, which a browser never sends anywhere.
pub fn link(port: u16, key: &str) -> String {
    format!("http://127.0.0.1:{port}/#k={key}")
}

fn answers(port: u16, key: &str) -> bool {
    ureq::AgentBuilder::new()
        .timeout(Duration::from_millis(1500))
        .build()
        .post(&format!("http://127.0.0.1:{port}/api/ping"))
        .set("X-Clb-Key", key)
        .send_string("{}")
        .is_ok()
}

fn open_in_browser(url: &str) {
    crate::util::open_with_system(url);
}

// ---- the command ---------------------------------------------------------------------------------

pub fn run(ctx: Ctx, options: Options) -> Result<i32> {
    if options.stop {
        return stop(&ctx);
    }
    if let Some(info) = read_info(&ctx) {
        if answers(info.port, &info.key) {
            let url = link(info.port, &info.key);
            println!("the page is already being served:\n\n    {url}\n");
            if !options.no_open {
                open_in_browser(&url);
            }
            return Ok(0);
        }
    }
    if options.detach {
        return start_detached(&ctx, &options);
    }
    serve(ctx, options.port, !options.no_open)
}

fn stop(ctx: &Ctx) -> Result<i32> {
    let tmux = ctx.tmux();
    let info = read_info(ctx);
    // Only a process that answers with this key is the page's server; nothing else is signalled.
    let serving = info.as_ref().map_or(false, |i| pid_alive(i.pid) && answers(i.port, &i.key));
    let mut stopped = false;
    if tmux.has_session(SESSION) {
        tmux.kill_session(SESSION)?;
        stopped = true;
    }
    if let (true, Some(info)) = (serving, &info) {
        stopped = true;
        unsafe { libc::kill(info.pid, libc::SIGTERM) };
        // Say "stopped" only once it really has: wait for the server to leave.
        for _ in 0..40 {
            if !pid_alive(info.pid) {
                break;
            }
            sleep_ms(100);
        }
        if pid_alive(info.pid) {
            unsafe { libc::kill(info.pid, libc::SIGKILL) };
            sleep_ms(200);
        }
    }
    let _ = std::fs::remove_file(info_file(ctx));
    println!("{}", if stopped { "the page is no longer served" } else { "the page was not being served" });
    Ok(0)
}

fn start_detached(ctx: &Ctx, options: &Options) -> Result<i32> {
    let tmux = ctx.tmux();
    if tmux.has_session(SESSION) {
        let _ = tmux.kill_session(SESSION);
    }
    let exe = crate::util::own_path()?;
    let argv = vec![
        "/usr/bin/env".to_string(),
        format!("CLB_HOME={}", ctx.paths.home.display()),
        exe.display().to_string(),
        "gui".to_string(),
        "--no-open".to_string(),
        "--port".to_string(),
        options.port.to_string(),
    ];
    let _ = std::fs::remove_file(info_file(ctx));
    tmux.new_session(SESSION, &ctx.paths.home, 100, 30, &argv)?;
    for _ in 0..40 {
        sleep_ms(150);
        if let Some(info) = read_info(ctx) {
            if answers(info.port, &info.key) {
                let url = link(info.port, &info.key);
                println!("the page is served in the background (`clb gui --stop` ends it):\n\n    {url}\n");
                if !options.no_open {
                    open_in_browser(&url);
                }
                return Ok(0);
            }
        }
        if tmux.panes().get(SESSION).map_or(true, |p| p.dead) {
            break;
        }
    }
    let text = screen::snapshot(ctx, SESSION, 0).unwrap_or_default();
    let _ = tmux.kill_session(SESSION);
    bail!("the page could not be started:\n{text}")
}

fn serve(ctx: Ctx, port: u16, open: bool) -> Result<i32> {
    let server = Server::http(("127.0.0.1", port)).map_err(|e| anyhow!("cannot listen on 127.0.0.1:{port}: {e}"))?;
    let port = server.server_addr().to_ip().map(|a| a.port()).ok_or_else(|| anyhow!("no port"))?;
    // A new key every time the server starts: an old link stops working when the server stops.
    let key = format!("{}{}", uuid::Uuid::new_v4().simple(), uuid::Uuid::new_v4().simple());
    let info = info_file(&ctx);
    write_private(&info, &json!({"port": port, "key": key, "pid": std::process::id()}).to_string())?;

    let url = link(port, &key);
    println!("clb page (only on this Mac):\n\n    {url}\n\nCtrl+C stops it; the sessions keep running.");
    if open {
        open_in_browser(&url);
    }

    let stop = Arc::new(AtomicBool::new(false));
    for signal in [signal_hook::consts::SIGINT, signal_hook::consts::SIGTERM, signal_hook::consts::SIGHUP] {
        signal_hook::flag::register(signal, stop.clone())?;
    }
    let server = Arc::new(server);
    let config_seen = Mutex::new(config_time(&ctx));
    let app = Arc::new(App {
        config_seen,
        ctx: RwLock::new(ctx),
        key,
        port,
        cache: Mutex::new(registry::Cache::new()),
        stop: stop.clone(),
        pairing: Arc::new(Mutex::new(Pairing::Idle)),
        pair_cancel: Arc::new(AtomicBool::new(false)),
        hardware: Arc::new(Mutex::new(Vec::new())),
        fitted: Mutex::new(std::collections::HashMap::new()),
        fit_grace: std::env::var("CLB_PAGE_FIT_GRACE_MS").ok().and_then(|ms| ms.parse().ok()).map_or(FIT_GRACE, Duration::from_millis),
    });
    // A session the page no longer shows gets its own size back.
    {
        let (app, stop) = (app.clone(), stop.clone());
        std::thread::spawn(move || {
            while !stop.load(Ordering::Relaxed) {
                give_back(&app, false);
                std::thread::sleep(Duration::from_millis(250));
            }
        });
    }
    // This Mac and the second machine every few seconds, each in its own thread, so that a slow or
    // unreachable second machine never holds up this Mac's reading. The second one is asked over one
    // ssh connection kept open (a reading takes about a second: the CPU is watched for one).
    let far: Arc<Mutex<Option<crate::hardware::Machine>>> = Arc::new(Mutex::new(None));
    {
        let (app, stop, far) = (app.clone(), stop.clone(), far.clone());
        std::thread::spawn(move || {
            let control = app.ctx().paths.run_dir().join("ssh-hw.sock");
            while !stop.load(Ordering::Relaxed) {
                // From the config each time, so that a change to it is seen without a restart.
                let reading = crate::hardware::remote(&app.ctx()).map(|remote| crate::hardware::ask_through(&remote, Some(&control)));
                *far.lock().unwrap_or_else(|p| p.into_inner()) = reading;
                for _ in 0..15 {
                    if stop.load(Ordering::Relaxed) {
                        break;
                    }
                    std::thread::sleep(Duration::from_millis(200));
                }
            }
        });
    }
    {
        let (app, stop) = (app.clone(), stop.clone());
        std::thread::spawn(move || {
            while !stop.load(Ordering::Relaxed) {
                let mut machines = vec![crate::hardware::here()];
                machines.extend(far.lock().unwrap_or_else(|p| p.into_inner()).clone());
                *app.hardware.lock().unwrap_or_else(|p| p.into_inner()) = machines;
                for _ in 0..10 {
                    if stop.load(Ordering::Relaxed) {
                        break;
                    }
                    std::thread::sleep(Duration::from_millis(200));
                }
            }
        });
    }
    let workers: Vec<_> = (0..WORKERS)
        .map(|_| {
            let (server, app, stop) = (server.clone(), app.clone(), stop.clone());
            std::thread::spawn(move || {
                while !stop.load(Ordering::Relaxed) {
                    if let Ok(Some(request)) = server.recv_timeout(Duration::from_millis(300)) {
                        handle(&app, request);
                    }
                }
            })
        })
        .collect();
    for worker in workers {
        let _ = worker.join();
    }
    // A pairing that is still waiting ends with the page, and so does every fitted size.
    app.pair_cancel.store(true, Ordering::Relaxed);
    give_back(&app, true);
    let _ = std::fs::remove_file(&info);
    println!("the page is no longer served");
    Ok(0)
}

// ---- requests ------------------------------------------------------------------------------------

fn header<'a>(request: &'a Request, name: &'static str) -> Option<&'a str> {
    request.headers().iter().find(|h| h.field.equiv(name)).map(|h| h.value.as_str())
}

fn respond(request: Request, status: u16, content_type: &str, body: String) {
    let mut response = Response::from_string(body).with_status_code(status);
    let headers = [
        ("Content-Type", content_type),
        ("Cache-Control", "no-store"),
        ("X-Content-Type-Options", "nosniff"),
        ("Referrer-Policy", "no-referrer"),
        ("X-Frame-Options", "DENY"),
        ("Content-Security-Policy", CONTENT_POLICY),
    ];
    for (name, value) in headers {
        if let Ok(h) = Header::from_bytes(name.as_bytes(), value.as_bytes()) {
            response.add_header(h);
        }
    }
    let _ = request.respond(response);
}

/// Compare two keys without stopping at the first different character.
fn same_key(given: &str, real: &str) -> bool {
    given.len() == real.len() && given.bytes().zip(real.bytes()).fold(0u8, |acc, (a, b)| acc | (a ^ b)) == 0
}

fn handle(app: &App, mut request: Request) {
    const TEXT: &str = "text/plain; charset=utf-8";
    // The page is only ever addressed as 127.0.0.1 or localhost. Any other name means a web site
    // is trying to reach this server through a name it controls.
    let own = [format!("127.0.0.1:{}", app.port), format!("localhost:{}", app.port)];
    if !header(&request, "Host").map_or(false, |h| own.iter().any(|o| o == h)) {
        return respond(request, 403, TEXT, "forbidden".into());
    }
    let path = request.url().split(['?', '#']).next().unwrap_or("").to_string();
    match (request.method().clone(), path.as_str()) {
        (Method::Get, "/") => respond(request, 200, "text/html; charset=utf-8", INDEX.to_string()),
        (Method::Get, "/app.js") => respond(request, 200, "text/javascript; charset=utf-8", SCRIPT.to_string()),
        (Method::Get, "/app.css") => respond(request, 200, "text/css; charset=utf-8", STYLE.to_string()),
        (Method::Get, "/icon.svg") => respond(request, 200, "image/svg+xml", ICON.to_string()),
        (Method::Post, p) if p.starts_with("/api/") => {
            const JSON: &str = "application/json; charset=utf-8";
            let send = |request: Request, (status, value): (u16, Value)| respond(request, status, JSON, value.to_string());
            // A request from another site carries that site's Origin.
            if let Some(origin) = header(&request, "Origin") {
                if !own.iter().any(|o| origin == format!("http://{o}")) {
                    return send(request, fail(403, "forbidden"));
                }
            }
            if !header(&request, "X-Clb-Key").map_or(false, |k| same_key(k, &app.key)) {
                return send(request, fail(401, "this link is no longer valid; run `clb gui` again"));
            }
            // A file put into a message: its bytes are the whole body, not JSON.
            if p == "/api/upload" {
                let answer = match upload(app, &mut request) {
                    Ok(value) => (200, value),
                    Err(failure) => failure,
                };
                return send(request, answer);
            }
            if request.body_length().map_or(false, |n| n > MAX_BODY) {
                return send(request, fail(413, "the text is too long"));
            }
            let mut raw = Vec::new();
            if request.as_reader().take(MAX_BODY as u64 + 1).read_to_end(&mut raw).is_err() || raw.len() > MAX_BODY {
                return send(request, fail(413, "the text is too long"));
            }
            let body: Value = if raw.is_empty() { json!({}) } else { serde_json::from_slice(&raw).unwrap_or(Value::Null) };
            if !body.is_object() {
                return send(request, fail(400, "the request is not valid"));
            }
            let answer = match api(app, &p[5..], &body) {
                Ok(value) => (200, value),
                Err(failure) => failure,
            };
            send(request, answer)
        }
        _ => respond(request, 404, TEXT, "not found".into()),
    }
}

/// Every request the page can make. Each terminal command has one here (see `PARITY`).
fn api(app: &App, name: &str, body: &Value) -> Answer {
    let ctx = app.ctx();
    let ctx = &ctx;
    let text = |key: &str| body.get(key).and_then(Value::as_str).unwrap_or("").trim().to_string();
    match name {
        "ping" => Ok(json!({"ok": true})),
        "state" => Ok(state(app)),
        "screen" => screen_of(app, body),
        "result" => {
            let view = session(app, body)?;
            Ok(json!({"id": view.meta.id, "text": view.last_result, "prompt": view.last_prompt}))
        }
        "send" => send_text(app, body),
        "key" => press_key(app, body),
        // `clb answer`: an answer in one's own words, into the question's "Type something." choice.
        "answer" => {
            let view = session(app, body)?;
            if body.get("bind").and_then(Value::as_u64) != Some(view.dialog_seq) {
                return Err((409, json!({"error": "the screen changed, so nothing was sent; look at it again", "stale": true})));
            }
            // A file in the answer is named by its path.
            let parts = files::parts(&ctx.paths, body.get("text").and_then(Value::as_str).unwrap_or(""), &marks(body)).map_err(|e| fail(400, e))?;
            match input::answer(ctx, &view.meta.id, &input::flat(&parts), "gui") {
                Ok(()) => Ok(json!({"ok": true})),
                Err(e) if e.downcast_ref::<input::DialogOpen>().is_some() => Err((409, json!({"error": e.to_string(), "dialog": true}))),
                Err(e) => Err(fail(400, e)),
            }
        }
        // `clb ws group`: sessions into a group of the user's own. By its handle (it must still be
        // there), or by a name (a new group when there is none by that name; no sessions makes an
        // empty one).
        "ws-group" => {
            let ids = session_ids(app, body)?;
            let key = body.get("key").and_then(Value::as_str).unwrap_or("").trim().to_string();
            let name = body.get("name").and_then(Value::as_str).unwrap_or("").to_string();
            let key = crate::layout::edit(&ctx.paths.home, |l| {
                if !key.is_empty() {
                    if l.find(&key).map(|g| g.key.clone()) != Some(key.clone()) {
                        anyhow::bail!("that group is no longer there");
                    }
                    return l.put(&key, &ids);
                }
                match l.find(&name) {
                    Some(g) if ids.is_empty() => anyhow::bail!("there is a group called {:?} already", g.name),
                    _ => l.put(&name, &ids),
                }
            })
            .map_err(|e| fail(400, e))?;
            Ok(json!({"key": key}))
        }
        // `clb ws ungroup`: back to their folders' workspaces.
        "ws-ungroup" => {
            let ids = session_ids(app, body)?;
            let taken = crate::layout::edit(&ctx.paths.home, |l| Ok(l.take_out(&ids))).map_err(|e| fail(400, e))?;
            Ok(json!({"taken": taken}))
        }
        "ws-rename" => {
            let key = body.get("key").and_then(Value::as_str).unwrap_or("");
            let name = body.get("name").and_then(Value::as_str).unwrap_or("");
            crate::layout::edit(&ctx.paths.home, |l| l.rename(key, name)).map_err(|e| fail(400, e))?;
            Ok(json!({"key": key}))
        }
        "ws-drop" => {
            let key = body.get("key").and_then(Value::as_str).unwrap_or("");
            let dropped = crate::layout::edit(&ctx.paths.home, |l| l.drop_group(key)).map_err(|e| fail(400, e))?;
            Ok(json!({"name": dropped.name, "sessions": dropped.sessions.len()}))
        }
        // The running sessions in the order the user dragged them into.
        "order-save" => {
            let ids = session_ids(app, body)?;
            crate::layout::edit(&ctx.paths.home, |l| {
                l.set_order(&ids);
                Ok(())
            })
            .map_err(|e| fail(400, e))?;
            Ok(json!({"saved": ids.len()}))
        }
        // What was sent to a session, newest first: ↑ in the message box goes back through it.
        "history" => {
            let view = session(app, body)?;
            Ok(json!({"id": view.meta.id, "prompts": crate::prompts::of(&ctx.paths.session_dir(&view.meta.id))}))
        }
        // The most sessions that may run at once (`max_sessions` in the config file).
        "max-sessions" => {
            let max = body.get("max").and_then(Value::as_u64).ok_or_else(|| fail(400, "expected max as a whole number"))? as usize;
            crate::config::Config::set_max_sessions(&ctx.paths, max).map_err(|e| fail(400, e))?;
            app.reload();
            Ok(json!({"max_sessions": max}))
        }
        // The page's own settings.
        "settings-save" => {
            let mut now = settings(ctx);
            for (key, _) in SETTINGS {
                if let Some(on) = body.get(*key).and_then(Value::as_bool) {
                    now[*key] = json!(on);
                }
            }
            std::fs::write(ctx.paths.home.join("ui.json"), now.to_string()).map_err(|e| fail(400, e))?;
            Ok(now)
        }
        // Snippets: text saved once under a name. The page lists names only; a snippet's text is
        // handed over when it is put into the prompt.
        "snippet-get" => {
            let name = body.get("name").and_then(Value::as_str).unwrap_or("");
            match crate::snippets::get(ctx, name) {
                Some(snippet) => Ok(json!({"name": snippet.name, "text": snippet.text, "secret": snippet.secret})),
                None => Err(fail(404, "there is no snippet with that name")),
            }
        }
        "snippet-save" => {
            let text = |key: &str| body.get(key).and_then(Value::as_str).unwrap_or("");
            let secret = body.get("secret").and_then(Value::as_bool).unwrap_or(false);
            crate::snippets::save(ctx, text("name"), text("text"), secret).map_err(|e| fail(400, e))?;
            Ok(json!({"ok": true}))
        }
        "snippet-rm" => {
            let removed = crate::snippets::remove(ctx, body.get("name").and_then(Value::as_str).unwrap_or("")).map_err(|e| fail(400, e))?;
            Ok(json!({"removed": removed}))
        }
        // `clb usage`: read the limits off Claude's own /usage screen, in a session of the account
        // that waits for a prompt.
        "usage-read" => {
            let account = body.get("account").and_then(Value::as_str).unwrap_or("");
            // An account that pays per use: Claude's screen has no limits for it, only what one
            // session cost. What all its sessions spent, and what is left of its credit.
            if ctx.cfg.accounts.iter().any(|a| a.name == account && a.headless) {
                return Ok(json!({"spent": spent_json(&crate::credit::spent(ctx, account), now_secs())}));
            }
            let Some(id) = crate::limits::session_for(ctx, account) else {
                return Err((409, json!({"error": format!("no session of {account} is waiting for a prompt; Claude's usage screen can only be opened in one that is")})));
            };
            let bars = crate::limits::read(ctx, &id, "gui").map_err(|e| fail(400, e))?;
            Ok(json!({"id": id, "bars": bars}))
        }
        // `clb accounts credit`: what the Console shows left of an API account's credit (or off).
        "account-credit" => {
            let account = body.get("account").and_then(Value::as_str).unwrap_or("");
            let account = ctx.account(account).map_err(|e| fail(400, e))?.name.clone();
            let usd = match body.get("usd") {
                Some(Value::Number(n)) => Some(n.as_f64().unwrap_or(-1.0)),
                Some(Value::String(text)) => crate::credit::parse_amount(text).map_err(|e| fail(400, e))?,
                _ => None,
            };
            crate::credit::set_credit(ctx, &account, usd).map_err(|e| fail(400, e))?;
            Ok(json!({"spent": spent_json(&crate::credit::spent(ctx, &account), now_secs())}))
        }
        // `clb choose`: a choice of the open dialog by its place, for the screen it was shown on.
        "choose" => {
            let view = session(app, body)?;
            if body.get("bind").and_then(Value::as_u64) != Some(view.dialog_seq) {
                return Err((409, json!({"error": "the screen changed, so nothing was picked; look at it again", "stale": true})));
            }
            let number = body.get("number").and_then(Value::as_u64).unwrap_or(0) as usize;
            let made_for = body.get("label").and_then(Value::as_str).map(dialog::label_hash);
            let label = input::choose(ctx, &view.meta.id, number, made_for, "gui").map_err(|e| fail(400, e))?;
            Ok(json!({"picked": label}))
        }
        // `clb hints`: what Claude itself suggests for a /command or an @file that is being typed.
        "hints" => {
            let view = session(app, body)?;
            let more = body.get("more").and_then(Value::as_bool).unwrap_or(false);
            match hints::fetch(ctx, &view.meta.id, body.get("text").and_then(Value::as_str).unwrap_or(""), "gui", more) {
                Ok(found) => Ok(json!({"hints": found.iter().map(|h| json!({"value": h.value, "description": h.description, "kind": h.kind})).collect::<Vec<_>>()})),
                Err(e) if e.downcast_ref::<input::DialogOpen>().is_some() => Err((409, json!({"error": e.to_string(), "dialog": true}))),
                Err(e) => Err(fail(400, e)),
            }
        }
        "cancel" => {
            let view = session(app, body)?;
            let stopped = input::cancel(ctx, &view.meta.id, "gui").map_err(|e| fail(400, e))?;
            Ok(json!({"stopped": stopped}))
        }
        "close" => {
            let view = session(app, body)?;
            let done = close::close(ctx, &view.meta.id, "gui").map_err(|e| fail(400, e))?;
            Ok(json!({"was_running": done.was_running, "forced": done.forced, "gone": done.gone}))
        }
        // `clb close --all`
        "close-all" => {
            let mut closed = Vec::new();
            let mut still_running = Vec::new();
            for view in registry::list(ctx, false) {
                match close::close(ctx, &view.meta.id, "gui") {
                    Ok(done) if done.gone => closed.push(view.meta.id),
                    _ => still_running.push(view.meta.id),
                }
            }
            Ok(json!({"closed": closed, "still_running": still_running}))
        }
        "forget" => {
            let view = session(app, body)?;
            registry::forget(ctx, &view.meta.id).map_err(|e| fail(400, e))?;
            Ok(json!({"ok": true}))
        }
        // `clb rm --ended`: every closed session at once.
        "forget-ended" => Ok(json!({"forgotten": registry::forget_ended(ctx)})),
        // `clb mode`: the next permission mode (Shift+Tab), or with `show` only which one it is.
        "mode" => {
            let view = session(app, body)?;
            if body.get("show").and_then(Value::as_bool).unwrap_or(false) {
                return Ok(json!({"mode": control::mode(ctx, &view)}));
            }
            match control::next_mode(ctx, &view.meta.id, "gui") {
                Ok(mode) => Ok(json!({"mode": mode})),
                Err(e) if e.downcast_ref::<input::DialogOpen>().is_some() => Err((409, json!({"error": e.to_string(), "dialog": true}))),
                Err(e) => Err(fail(400, e)),
            }
        }
        // `clb model`: with a name the model is changed; without one Claude shows its own list.
        "model" => {
            let view = session(app, body)?;
            let name = body.get("name").and_then(Value::as_str).map(str::trim).filter(|n| !n.is_empty());
            match control::set_model(ctx, &view.meta.id, name, "gui") {
                Ok(sent) => Ok(json!({"queued": sent.queued, "list": name.is_none()})),
                Err(e) if e.downcast_ref::<input::DialogOpen>().is_some() => Err((409, json!({"error": e.to_string(), "dialog": true}))),
                Err(e) => Err(fail(400, e)),
            }
        }
        // `clb rename`: an empty name goes back to the automatic one.
        "rename" => {
            let view = session(app, body)?;
            let done = naming::rename(ctx, &view.meta.id, body.get("name").and_then(Value::as_str).unwrap_or(""), "gui").map_err(|e| fail(400, e))?;
            Ok(json!({"name": done.name, "told_claude": done.told_claude, "note": done.note}))
        }
        // `clb resume`: an ended session, again. Flags that need a yes need it here too.
        "resume" => {
            let view = session(app, body)?;
            let risky = launch::risky_flags(&view.meta.argv);
            let confirmed = body.get("risky").and_then(Value::as_bool).unwrap_or(false);
            if !risky.is_empty() && !confirmed {
                return Err((409, json!({"error": format!("{} needs to be confirmed", risky.join(", ")), "risky": risky})));
            }
            let meta = launch::resume(ctx, &view.meta.id, "gui", confirmed).map_err(|e| fail(400, e))?;
            Ok(json!({"id": meta.id}))
        }
        // `clb move`: the session goes on under another account.
        "move" => {
            let view = session(app, body)?;
            let account = text("account");
            if account.is_empty() {
                return Err(fail(400, "choose the account to move it to"));
            }
            let risky = launch::risky_flags(&view.meta.argv);
            let confirmed = body.get("risky").and_then(Value::as_bool).unwrap_or(false);
            if !risky.is_empty() && !confirmed {
                return Err((409, json!({"error": format!("{} needs to be confirmed", risky.join(", ")), "risky": risky})));
            }
            let moved = crate::transfer::move_to(ctx, &view.meta.id, &account, "gui", confirmed).map_err(|e| fail(400, e))?;
            Ok(json!({"id": moved.meta.id, "from": moved.from, "account": account, "closed": moved.was_running, "asks": moved.asks}))
        }
        // `clb attach`: the real screen, in a Terminal window.
        "attach" => {
            let view = session(app, body)?;
            crate::cli::open_in_terminal(ctx, &view.meta.id).map_err(|e| fail(400, e))?;
            Ok(json!({"ok": true}))
        }
        "new" => new_session(app, body),
        "dirs" => Ok(suggest(&folders::load(ctx), body.get("path").and_then(Value::as_str).unwrap_or(""))),
        "folder-add" => {
            if text("path").is_empty() {
                return Err(fail(400, "choose the folder to save first"));
            }
            let (saved, existed) = folders::add(ctx, &text("name"), &text("path")).map_err(|e| fail(400, e))?;
            Ok(json!({"name": saved.name, "path": short_path(Path::new(&saved.path)), "existed": existed}))
        }
        "folder-rm" => {
            let name = body.get("name").and_then(Value::as_str).unwrap_or("");
            folders::remove(ctx, name).map_err(|e| fail(400, e))?;
            Ok(json!({"ok": true}))
        }
        "others" => {
            let views = registry::list(ctx, false);
            let found: Vec<Value> = agents::others(ctx, &views)
                .into_iter()
                .map(|(account, a)| json!({"account": account, "status": a.status, "cwd": short_path(Path::new(&a.cwd)), "name": a.name}))
                .collect();
            Ok(json!({"others": found}))
        }
        // `clb doctor` and `clb accounts --check`
        "doctor" => {
            let report = doctor::report(ctx);
            let checks: Vec<Value> = report.checks.iter().map(|c| json!({"level": c.level.word(), "text": c.text})).collect();
            let logins: Vec<Value> = report.logins.iter().map(|(name, ok)| json!({"name": name, "logged_in": ok})).collect();
            Ok(json!({"checks": checks, "logins": logins, "problems": report.problems()}))
        }
        // `clb accounts --rescan` (what `clb init` does for accounts, without touching the rest)
        "accounts-rescan" => {
            let added = accounts::rescan(ctx).map_err(|e| fail(400, e))?;
            app.reload();
            Ok(json!({"added": added.iter().map(|a| a.name.clone()).collect::<Vec<_>>()}))
        }
        // `clb accounts --all`: every Claude account on this Mac, shown in clb or not.
        "accounts-all" => Ok(all_accounts(ctx)),
        // `clb accounts show` / `clb accounts hide`
        "account-show" => {
            let shown = body.get("shown").and_then(Value::as_bool).ok_or_else(|| fail(400, "say whether to show it"))?;
            let done = accounts::set_shown(ctx, &text("name"), shown).map_err(|e| fail(400, e))?;
            app.reload();
            Ok(json!({"name": done.name, "shown": shown, "note": done.feed.note(&done.name)}))
        }
        "account-auto-approve" => {
            let on = body.get("on").and_then(Value::as_bool).ok_or_else(|| fail(400, "expected on as a boolean"))?;
            let account = ctx.account(&text("name")).map_err(|e| fail(400, e))?;
            crate::config::Config::set_auto_approve(&ctx.paths, account, on).map_err(|e| fail(400, e))?;
            app.reload();
            Ok(json!({"auto_approve": on}))
        }
        // `clb accounts add`
        "account-add" => {
            let write_command = body.get("command").and_then(Value::as_bool).unwrap_or(true);
            let provider = match text("provider").as_str() {
                "" | "claude" => crate::config::Provider::Claude,
                "codex" => crate::config::Provider::Codex,
                _ => return Err(fail(400, "unknown account provider")),
            };
            let made = accounts::create(ctx, Some(&text("name")), Some(&text("dir")), write_command, provider).map_err(|e| fail(400, e))?;
            app.reload();
            let (command, rc) = match &made.command {
                Some((command, rc)) => (json!(command), json!(rc.as_ref().map(|p| short_path(p)))),
                None => (Value::Null, Value::Null),
            };
            Ok(json!({"name": made.account.name, "folder": short_path(Path::new(&made.account.config_dir)), "command": command, "rc": rc, "folder_existed": made.folder_existed, "note": made.feed.note(&made.account.name)}))
        }
        // `clb accounts login`, in a Terminal window: Claude's login opens the browser on this Mac.
        "account-login" => {
            let found = accounts::find(&ctx.cfg, &text("name")).map_err(|e| fail(400, e))?;
            crate::cli::open_login_in_terminal(ctx, &found.name).map_err(|e| fail(400, e))?;
            Ok(json!({"name": found.name}))
        }
        "telegram" => Ok(telegram_status(app)),
        "telegram-save" => telegram_save(app, body),
        // `clb serve -d` and `clb stop`
        "telegram-start" => {
            let started = daemon::start_service(ctx).map_err(|e| fail(400, e))?;
            Ok(json!({"started": started, "telegram": telegram_status(app)}))
        }
        "telegram-stop" => {
            let stopped = daemon::stop_service(ctx).map_err(|e| fail(400, e))?;
            Ok(json!({"stopped": stopped, "telegram": telegram_status(app)}))
        }
        // `clb pair`
        "pair-start" => pair_start(app),
        "pair-status" => {
            // A pairing that just finished wrote the chat into the config.
            if matches!(app.pairing(), Pairing::Done { .. }) {
                app.reload();
            }
            Ok(json!({"pairing": app.pairing().json(), "telegram": telegram_status(app)}))
        }
        "pair-cancel" => {
            app.pair_cancel.store(true, Ordering::Relaxed);
            Ok(json!({"ok": true}))
        }
        // `clb lock` and `clb unlock`
        "lock" => {
            std::fs::write(ctx.paths.lock_flag(), format!("{}\n", now_secs())).map_err(|e| fail(400, e))?;
            Ok(json!({"telegram": telegram_status(app)}))
        }
        "unlock" => {
            let _ = std::fs::remove_file(ctx.paths.lock_flag());
            Ok(json!({"telegram": telegram_status(app)}))
        }
        // `clb gui --stop`: the answer is sent first, then the server leaves.
        "stop-page" => {
            app.stop.store(true, Ordering::Relaxed);
            Ok(json!({"ok": true}))
        }
        _ => Err(fail(404, "unknown request")),
    }
}

fn telegram_status(app: &App) -> Value {
    let ctx = app.ctx();
    let tg = &ctx.cfg.telegram;
    json!({
        // The token itself never leaves the config file.
        "token_set": !tg.token.trim().is_empty(),
        "paired": tg.chat_id != 0,
        "chat_id": tg.chat_id,
        "proxy": tg.proxy,
        "running": daemon::service_running(&ctx),
        "locked": ctx.paths.lock_flag().exists(),
        "pairing": app.pairing().json(),
    })
}

/// Put the bot token and the proxy in the config file (what is otherwise done in an editor).
fn telegram_save(app: &App, body: &Value) -> Answer {
    let ctx = app.ctx();
    let mut changed = Vec::new();
    if let Some(token) = body.get("token").and_then(Value::as_str).map(str::trim).filter(|t| !t.is_empty()) {
        // A bot token is digits, a colon and a long secret. Anything else is a typing mistake.
        let shaped = token.split_once(':').map_or(false, |(id, secret)| {
            !id.is_empty() && id.bytes().all(|b| b.is_ascii_digit()) && secret.len() >= 20 && secret.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
        });
        if !shaped || token.len() > 120 {
            return Err(fail(400, "that does not look like a bot token (it looks like 123456789:AA… and comes from @BotFather)"));
        }
        Config::set_telegram_text(&ctx.paths, "token", token).map_err(|e| fail(400, e))?;
        changed.push("token");
    }
    if let Some(proxy) = body.get("proxy").and_then(Value::as_str).map(str::trim) {
        if proxy != ctx.cfg.telegram.proxy {
            let probe = crate::config::Telegram { token: "0:probe".into(), chat_id: 0, proxy: proxy.to_string(), api_base: String::new() };
            crate::telegram::api::Api::new(&probe).map_err(|e| fail(400, e))?;
            Config::set_telegram_text(&ctx.paths, "proxy", proxy).map_err(|e| fail(400, e))?;
            changed.push("proxy");
        }
    }
    app.reload();
    Ok(json!({"changed": changed, "restart_needed": !changed.is_empty() && daemon::service_running(&ctx), "telegram": telegram_status(app)}))
}

/// Start connecting the bot to a chat. The code is shown on the page; the wait runs here.
fn pair_start(app: &App) -> Answer {
    {
        let mut pairing = app.pairing.lock().unwrap_or_else(|p| p.into_inner());
        if matches!(*pairing, Pairing::Starting | Pairing::Waiting { .. }) {
            return Ok(json!({"pairing": pairing.json()}));
        }
        *pairing = Pairing::Starting;
    }
    app.pair_cancel.store(false, Ordering::Relaxed);
    let ctx = app.ctx();
    let (state, cancel) = (app.pairing.clone(), app.pair_cancel.clone());
    let set = move |state: &Arc<Mutex<Pairing>>, value: Pairing| *state.lock().unwrap_or_else(|p| p.into_inner()) = value;
    std::thread::spawn(move || {
        let shown = state.clone();
        let mut show = |code: &str, bot: &str| set(&shown, Pairing::Waiting { code: code.to_string(), bot: bot.to_string() });
        match daemon::pair_flow(&ctx, &mut show, &cancel) {
            Ok(chat_id) => set(&state, Pairing::Done { chat_id }),
            Err(e) => set(&state, Pairing::Failed { error: e.to_string() }),
        }
    });
    // Give it a moment to reach Telegram, so the first answer usually has the code already.
    for _ in 0..30 {
        if !matches!(app.pairing(), Pairing::Starting) {
            break;
        }
        sleep_ms(100);
    }
    if matches!(app.pairing(), Pairing::Done { .. }) {
        app.reload();
    }
    Ok(json!({"pairing": app.pairing().json()}))
}

/// The session a request is about. The id is checked before it is used in any path.
fn session(app: &App, body: &Value) -> std::result::Result<SessionView, (u16, Value)> {
    let id = body.get("id").and_then(Value::as_str).unwrap_or("");
    if !registry::valid_id(id) {
        return Err(fail(400, "that is not a session id"));
    }
    registry::get(&app.ctx(), id).map_err(|_| fail(404, "that session no longer exists"))
}

/// The sessions a request names (`ids`): each one must be a session clb knows.
fn session_ids(app: &App, body: &Value) -> std::result::Result<Vec<String>, (u16, Value)> {
    let ctx = app.ctx();
    let mut ids = Vec::new();
    for id in body.get("ids").and_then(Value::as_array).into_iter().flatten() {
        let id = id.as_str().unwrap_or("");
        if !registry::valid_id(id) || !ctx.paths.session_dir(id).exists() {
            return Err(fail(400, format!("{id:?} is not a session")));
        }
        ids.push(id.to_string());
    }
    Ok(ids)
}

/// The page's own settings (`ui.json` in clb's home), each a yes or no, with its default:
/// `keyboard`: the keyboard's arrow keys, Tab and Space go to the session's screen;
/// `closed_open` / `others_open`: "Closed sessions" / "Not started by clb" are unfolded.
const SETTINGS: &[(&str, bool)] = &[("keyboard", true), ("closed_open", false), ("others_open", false)];

fn settings(ctx: &Ctx) -> Value {
    let saved: Value = std::fs::read_to_string(ctx.paths.home.join("ui.json")).ok().and_then(|text| serde_json::from_str(&text).ok()).unwrap_or_else(|| json!({}));
    let mut now = json!({});
    for (key, default) in SETTINGS {
        now[*key] = json!(saved.get(*key).and_then(Value::as_bool).unwrap_or(*default));
    }
    now
}

fn kind(status: &Status) -> &'static str {
    match status {
        Status::Starting => "starting",
        Status::NeedsAttention => "attention",
        Status::Running => "running",
        Status::Idle => "idle",
        Status::Busy => "busy",
        Status::Background(_) => "shell",
        Status::Waiting(_) => "waiting",
        Status::Error(_) => "error",
        Status::Exited => "ended",
    }
}

/// What an API account spent and has left, for the page.
fn spent_json(spent: &crate::credit::Spent, now: u64) -> Value {
    json!({
        "total": spent.total,
        "sessions": spent.sessions,
        "credit": spent.credit.as_ref().map(|c| c.usd),
        "credit_ago": spent.credit.as_ref().map(|c| fmt_dur(now.saturating_sub(c.set_at))),
        "since_credit": spent.since_credit,
        "left": spent.left(),
        "line": spent.line(),
    })
}

fn state(app: &App) -> Value {
    // A pairing that just finished changed the config; so may `clb accounts` or the bot.
    if matches!(app.pairing(), Pairing::Done { .. }) && app.ctx().cfg.telegram.chat_id == 0 {
        app.reload();
    }
    app.reload_if_changed();
    let ctx = app.ctx();
    let ctx = &ctx;
    let mut views = {
        let mut cache = app.cache.lock().unwrap_or_else(|p| p.into_inner());
        cache.refresh(ctx);
        cache.views(ctx, true)
    };
    // How the user arranged them: their groups, and the running sessions in their own order (the
    // ones never moved follow, oldest first). A forgotten session leaves both.
    let mut layout = crate::layout::load(&ctx.paths.home);
    if layout.prune(|id| registry::valid_id(id) && ctx.paths.session_dir(id).exists()) {
        let _ = crate::layout::save(&ctx.paths.home, &layout);
    }
    views.sort_by_key(|v| layout.position(&v.meta.id).unwrap_or(usize::MAX));
    let spaces = crate::workspace::named(&views, &folders::load(ctx), &layout);
    let saved_folders = folders::load(ctx);
    let now = now_secs();
    // `from_screen`: the number was read off Claude's /usage screen (the ⟳ on the card), being
    // newer than what the status line last reported.
    let window = |w: &Option<usage::Window>, from_screen: bool| match w {
        Some(w) => json!({"pct": w.pct, "resets_in": fmt_dur(w.resets_at.saturating_sub(now)), "from_screen": from_screen, "read_ago": fmt_dur(now.saturating_sub(w.changed))}),
        None => Value::Null,
    };
    let limits = crate::limits::load(ctx);
    // An account whose status line something took out of the usage feed reports nothing: put it back.
    crate::feed::keep_wired(&ctx.cfg);
    // The accounts in the config's order, hidden ones too (marked, so that their running sessions
    // keep their colour). Nothing here ranks or recommends one.
    let accounts: Vec<Value> = ctx
        .cfg
        .accounts
        .iter()
        .map(|a| {
            let read = limits.get(&a.name);
            let (u, from) = crate::limits::with_screen(usage::read(Path::new(&ctx.cfg.usage_dir), &a.usage_key, now), read, now);
            json!({
                "name": a.name,
                "provider": a.provider,
                "hidden": a.hidden,
                "auto_approve": a.auto_approve,
                "five_hour": window(&u.five_hour, from.five_hour),
                "seven_day": window(&u.seven_day, from.seven_day),
                "seen_ago": if u.seen == 0 { Value::Null } else { json!(fmt_dur(now.saturating_sub(u.seen))) },
                "short": u.short(),
                "sessions": views.iter().filter(|v| v.alive && v.meta.account == a.name).count(),
                // An account that pays per use (run headless): what it spent, and its credit.
                "api": a.headless,
                "spent": if a.headless { spent_json(&crate::credit::spent_of(ctx, &a.name, &views), now) } else { Value::Null },
                // What was last read off Claude's /usage screen: the Fable models' own weekly limit.
                "fable": limits.get(&a.name).and_then(|read| crate::limits::fable(&read.bars).map(|bar| {
                    // How long until it starts afresh: the same moment as the whole week's limit when
                    // Claude's screen said so (that one is known to the second), else its own words.
                    // Its own moment when Claude's words could be read as one (as "6d 5h").
                    let same_week = crate::limits::week(&read.bars).map_or(false, |week| week.resets == bar.resets);
                    let resets_in = match (bar.resets_at.filter(|&at| at > now), &u.seven_day, same_week) {
                        (Some(at), _, _) => fmt_dur(at - now),
                        (None, Some(week), true) => fmt_dur(week.resets_at.saturating_sub(now)),
                        _ => crate::limits::short_reset(&bar.resets),
                    };
                    json!({"pct": bar.pct, "label": bar.label, "resets": bar.resets, "resets_in": resets_in, "read_ago": fmt_dur(now.saturating_sub(read.read_at))})
                })),
            })
        })
        .collect();
    let sessions: Vec<Value> = views
        .iter()
        .map(|v| {
            json!({
                "id": v.meta.id,
                "name": v.name,
                "named_by": v.named_by,
                "resumable": !v.alive && v.resume_id().is_some(),
                // It can go on under another account (`clb move`): it has a conversation, and a
                // screen for Claude's question about it.
                "movable": !v.meta.headless && v.resume_id().is_some(),
                "model": v.model,
                "account": v.meta.account,
                // Claude runs headless (claude -p) in it: no screen of Claude's own, see `headless`.
                "headless": v.meta.headless,
                "cwd": short_path(Path::new(&v.meta.cwd)),
                // The sessions of one folder are one workspace (`clb ws`), unless it is in a group.
                "workspace": spaces.iter().find(|w| w.has(v)).map_or_else(|| crate::workspace::key(&v.meta.cwd), |w| w.key.clone()),
                "folder": crate::workspace::folder_name(&v.meta.cwd, &saved_folders),
                "folder_key": crate::workspace::key(&v.meta.cwd),
                "status": v.status.label(),
                "kind": kind(&v.status),
                "alive": v.alive,
                "attached": v.attached,
                "age": crate::cli::age(v),
                "pending": v.pending,
                "result": v.last_result.as_deref().map(|r| one_line(r, 140)),
            })
        })
        .collect();
    let recent: Vec<String> = recent::load(ctx).iter().map(|p| short_path(Path::new(p))).collect();
    let saved: Vec<Value> = folders::load(ctx)
        .iter()
        .map(|f| json!({"name": f.name, "path": short_path(Path::new(&f.path)), "exists": Path::new(&f.path).is_dir()}))
        .collect();
    let workspaces: Vec<Value> = spaces
        .iter()
        .map(|w| {
            let path = if w.group { String::new() } else { short_path(Path::new(&w.path)) };
            json!({"key": w.key, "name": w.name, "group": w.group, "path": path, "dir": w.path, "open": w.open, "working": w.working, "waiting": w.waiting, "closed": w.closed})
        })
        .collect();
    json!({
        "version": env!("CARGO_PKG_VERSION"),
        "max_sessions": ctx.cfg.max_sessions,
        "max_sessions_ceiling": crate::config::MAX_SESSIONS_CEILING,
        "accounts": accounts,
        "sessions": sessions,
        "workspaces": workspaces,
        "settings": settings(ctx),
        // Names only, and the start of a text that is not secret.
        "snippets": crate::snippets::load(&ctx.paths.home).iter().map(|s| json!({"name": s.name, "secret": s.secret, "preview": crate::snippets::preview(s)})).collect::<Vec<_>>(),
        // `clb hw`: how busy this Mac and the second machine are.
        "hardware": app.hardware.lock().unwrap_or_else(|p| p.into_inner()).iter().map(|m| m.to_json()).collect::<Vec<_>>(),
        "recent": recent,
        "folders": saved,
        "telegram": telegram_status(app),
    })
}

/// `clb accounts --all` for the page: each account with its login, and what a new one would be.
fn all_accounts(ctx: &Ctx) -> Value {
    let found = accounts::all(&ctx.cfg);
    let logins = accounts::logins(&ctx.cfg, &found);
    let views = registry::list(ctx, false);
    let list: Vec<Value> = found
        .iter()
        .zip(&logins)
        .map(|(f, login)| {
            json!({
                "name": f.name, "provider": f.provider,
                "command": f.command,
                "folder": f.folder(),
                "shown": f.shown(),
                "in_config": f.in_config,
                "auto_approve": f.in_config && ctx.account(&f.name).is_ok_and(|a| a.auto_approve),
                "exists": f.exists,
                "logged_in": login.logged_in,
                "email": login.email,
                "plan": login.plan,
                "running": views.iter().filter(|v| v.alive && f.in_config && v.meta.account == f.name).count(),
            })
        })
        .collect();
    let home = home_dir();
    let next = accounts::next_name(&ctx.cfg);
    json!({
        "accounts": list,
        "next_codex": accounts::next_for(&ctx.cfg, crate::config::Provider::Codex),
        // Where a new account's shell command is written (None: a shell clb does not write for).
        "rc": shell::rc_file(&home).map(|p| short_path(&p)),
        "next": {"name": next, "folder": short_path(&accounts::default_folder(&home, &next))},
    })
}

fn screen_of(app: &App, body: &Value) -> Answer {
    let view = session(app, body)?;
    let ctx = app.ctx();
    let name = view.meta.tmux_name();
    let on_screen = ctx.tmux().has_session(&name);
    // `clb screen --history N`: that many lines from before what is on the screen now.
    let mut pane = ctx.tmux().panes().get(&name).cloned();
    // The page says how many characters its screen box holds: the session's terminal gets that
    // width while the page shows it, as in a Terminal window. Rows: never fewer than the config's
    // (the box scrolls to the newest lines, as it always did), and more only in steps of four, so
    // that a notice or a row of buttons that comes and goes above the box resizes nothing.
    let wanted = box_size(body).map(|(cols, rows)| (cols, rows.div_ceil(4).saturating_mul(4).max(ctx.cfg.rows).min(FIT_ROWS.1 as u16)));
    if let (Some(found), Some(size)) = (pane.as_mut(), wanted) {
        if fit(app, &ctx, &name, found, body.get("viewer").and_then(Value::as_str).unwrap_or(""), size) {
            found.width = size.0;
            found.height = size.1;
        }
    }
    let kept = pane.as_ref().map_or(0, |p| p.history);
    let history = (body.get("history").and_then(Value::as_u64).unwrap_or(0).min(20000) as u32).min(kept);
    let text = match (on_screen, history) {
        (false, _) => String::new(),
        (true, 0) => screen::peek(&ctx, &name).unwrap_or_default(),
        (true, n) => ctx.tmux().capture(&name, n).map(|raw| screen::clean(&raw)).unwrap_or_default(),
    };
    Ok(json!({
        "id": view.meta.id,
        "text": text,
        "on_screen": on_screen,
        "status": view.status.label(),
        "kind": kind(&view.status),
        "pending": view.pending,
        "bind": view.dialog_seq,
        "history": history,
        // How many earlier lines the terminal has kept. None in Claude's full-screen mode, which
        // keeps the conversation inside Claude: there it is scrolled with Claude's own keys.
        "history_size": kept,
        "fullscreen": pane.as_ref().map_or(false, |p| p.alternate && !p.dead),
        // The terminal's size now, in characters.
        "size": pane.as_ref().map(|p| json!([p.width, p.height])),
        // `clb suggest`: the next prompt Claude suggests, when it shows one.
        "suggestion": screen::suggested(&ctx, &view),
        // The choices of an open dialog, as the CLI draws them, and whether one takes typed text.
        "dialog": if view.status.is_waiting() || dialog::looks_open(&text) {
            let found = dialog::read(&text);
            json!({
                // `key` is the digit that picks it, or "" for a dialog without numbers (those are
                // picked by `number`, the place in the list).
                "choices": found.choices.iter().enumerate().map(|(i, c)| json!({
                    "key": if c.key == 0 { String::new() } else { c.key.to_string() },
                    "number": i + 1,
                    "label": c.label,
                    "selected": c.selected,
                })).collect::<Vec<_>>(),
                "own_answer": found.own_answer.is_some(),
            })
        } else {
            Value::Null
        },
        // What the screen itself says the permission mode is, else what the last turn reported.
        "mode": control::mode_on_screen(&text).or_else(|| view.permission_mode.clone()),
        "model": view.model,
    }))
}

/// The page's screen box in characters (`cols`, `rows`), within the bounds clb gives a session.
fn box_size(body: &Value) -> Option<(u16, u16)> {
    let n = |key: &str| body.get(key).and_then(Value::as_u64);
    let (cols, rows) = (n("cols")?, n("rows")?);
    Some((cols.clamp(FIT_COLS.0, FIT_COLS.1) as u16, rows.clamp(FIT_ROWS.0, FIT_ROWS.1) as u16))
}

/// Give a session the size of the page's screen box. Not while a Terminal window is attached
/// (that window's size counts), and not while another tab of the page shows it in a box of
/// another size. Returns whether it was resized.
fn fit(app: &App, ctx: &Ctx, name: &str, pane: &crate::tmux::PaneInfo, viewer: &str, size: (u16, u16)) -> bool {
    let now = Instant::now();
    {
        let mut fitted = app.fitted.lock().unwrap_or_else(|p| p.into_inner());
        if let Some(other) = fitted.get(name) {
            if other.viewer != viewer && other.size != size && now.duration_since(other.seen) < FIT_OTHER_TAB {
                return false;
            }
        }
        fitted.insert(name.to_string(), Fitted { viewer: viewer.to_string(), size, seen: now });
    }
    if pane.attached || pane.dead || (pane.width, pane.height) == size {
        return false;
    }
    ctx.tmux().resize(name, size.0, size.1).is_ok()
}

/// The sessions the page has not looked at for a while (with `all`: every one) get their own
/// size back, unless a Terminal window is attached to them.
fn give_back(app: &App, all: bool) {
    let gone: Vec<String> = {
        let mut fitted = app.fitted.lock().unwrap_or_else(|p| p.into_inner());
        let names: Vec<String> = fitted.iter().filter(|(_, f)| all || f.seen.elapsed() >= app.fit_grace).map(|(name, _)| name.clone()).collect();
        for name in &names {
            fitted.remove(name);
        }
        names
    };
    if gone.is_empty() {
        return;
    }
    let ctx = app.ctx();
    let tmux = ctx.tmux();
    let panes = tmux.panes();
    for name in gone {
        if let Some(pane) = panes.get(&name).filter(|p| !p.attached && !p.dead) {
            if (pane.width, pane.height) != (ctx.cfg.cols, ctx.cfg.rows) {
                let _ = tmux.resize(&name, ctx.cfg.cols, ctx.cfg.rows);
            }
        }
    }
}

/// The files a message from the page names: each mark in its text (`[Image #1]`, `[File #2 a.pdf]`)
/// and the kept file it stands for (see `upload`).
fn marks(body: &Value) -> Vec<(String, String)> {
    body.get("files")
        .and_then(Value::as_object)
        .map(|files| files.iter().filter_map(|(mark, token)| Some((mark.clone(), token.as_str()?.to_string()))).collect())
        .unwrap_or_default()
}

/// A file dropped on the message box, pasted into it or attached: its bytes are the body, its
/// name is in the address (`/api/upload?name=…`). It is kept in `~/.clb/files`; the page puts a
/// mark for it into the message and names the kept file when the message is sent.
fn upload(app: &App, request: &mut Request) -> Answer {
    let name = query_value(request.url(), "name").unwrap_or_default();
    let too_large = || fail(413, format!("the file is larger than {} MB", files::MAX_SIZE / 1024 / 1024));
    if request.body_length().map_or(false, |n| n > files::MAX_SIZE) {
        return Err(too_large());
    }
    let mut raw = Vec::new();
    if request.as_reader().take(files::MAX_SIZE as u64 + 1).read_to_end(&mut raw).is_err() {
        return Err(fail(400, "the file could not be read"));
    }
    if raw.len() > files::MAX_SIZE {
        return Err(too_large());
    }
    if raw.is_empty() {
        return Err(fail(400, "the file is empty"));
    }
    let kept = files::keep(&app.ctx().paths, &name, &raw).map_err(|e| fail(400, e))?;
    Ok(json!({"file": kept.token, "image": kept.image, "size": raw.len(), "path": kept.path.display().to_string()}))
}

/// One value of the address's query, decoded (`%20` and `+` are spaces).
fn query_value(url: &str, key: &str) -> Option<String> {
    let query = url.split_once('?')?.1.split('#').next().unwrap_or("");
    let raw = query.split('&').find_map(|pair| {
        let (k, v) = pair.split_once('=').unwrap_or((pair, ""));
        (k == key).then_some(v)
    })?;
    let bytes = raw.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        let hex = bytes.get(i + 1..i + 3).and_then(|h| std::str::from_utf8(h).ok()).and_then(|h| u8::from_str_radix(h, 16).ok());
        match (bytes[i], hex) {
            (b'+', _) => out.push(b' '),
            (b'%', Some(b)) => {
                out.push(b);
                i += 2;
            }
            (b, _) => out.push(b),
        }
        i += 1;
    }
    Some(String::from_utf8_lossy(&out).to_string())
}

fn send_text(app: &App, body: &Value) -> Answer {
    let view = session(app, body)?;
    let text = body.get("text").and_then(Value::as_str).unwrap_or("");
    let force = body.get("force").and_then(Value::as_bool).unwrap_or(false);
    // `clb send --now`: with Claude's "send now" keys, so it is not queued behind the running step.
    let now = body.get("now").and_then(Value::as_bool).unwrap_or(false);
    let ctx = app.ctx();
    // Files in the message: a picture's path is pasted on its own, so Claude attaches the picture.
    let parts = files::parts(&ctx.paths, text, &marks(body)).map_err(|e| fail(400, e))?;
    let sent = input::send_parts(&ctx, &view.meta.id, &parts, "gui", force, now);
    match sent {
        Ok(sent) => Ok(json!({"queued": sent.queued, "command": sent.command, "confirmed": sent.confirmed})),
        // A dialog is open: the text was not typed. The page shows this and offers "send anyway".
        Err(e) if e.downcast_ref::<input::DialogOpen>().is_some() => Err((409, json!({"error": e.to_string(), "dialog": true}))),
        Err(e) => Err(fail(400, e)),
    }
}

fn press_key(app: &App, body: &Value) -> Answer {
    let view = session(app, body)?;
    let key = body.get("key").and_then(Value::as_str).and_then(Key::parse).ok_or_else(|| fail(400, "that is not a key clb can press"))?;
    // The button was drawn for one screen. If a dialog opened or a turn ended since then, the
    // press is for something the user has not seen: press nothing and let the page show the new screen.
    if body.get("bind").and_then(Value::as_u64) != Some(view.dialog_seq) {
        return Err((409, json!({"error": "the screen changed, so nothing was pressed; look at it again", "stale": true})));
    }
    input::send_key(&app.ctx(), &view.meta.id, key, "gui").map_err(|e| fail(400, e))?;
    Ok(json!({"pressed": key.code()}))
}

fn new_session(app: &App, body: &Value) -> Answer {
    let text = |key: &str| body.get(key).and_then(Value::as_str).unwrap_or("").trim().to_string();
    let (account, path, name) = (text("account"), text("path"), text("name"));
    if account.is_empty() {
        return Err(fail(400, "choose an account"));
    }
    if path.is_empty() {
        return Err(fail(400, "choose a folder"));
    }
    let mut flags: Vec<String> = text("flags").split_whitespace().map(str::to_string).collect();
    // `clb new --continue` / `--pick`: go on with an earlier Claude conversation of that folder.
    flags.extend(launch::conversation_flags(&text("mode")).map_err(|e| fail(400, e))?);
    // Flags that switch the permission prompts off are a deliberate choice: the page has to ask
    // the person and send the request again with `risky` set.
    let risky = launch::risky_flags(&flags);
    let confirmed = body.get("risky").and_then(Value::as_bool).unwrap_or(false);
    if !risky.is_empty() && !confirmed {
        return Err((409, json!({"error": format!("{} needs to be confirmed", risky.join(", ")), "risky": risky})));
    }
    let ctx = app.ctx();
    let request = launch::NewSession {
        account: &account,
        path: &path,
        name: if name.is_empty() { None } else { Some(name.as_str()) },
        claude_args: &flags,
        origin: "gui",
        allow_risky: confirmed,
        headless: body.get("headless").and_then(Value::as_bool).unwrap_or(false),
        prompt: None,
    };
    let meta = launch::launch(&ctx, request).map_err(|e| fail(400, e))?;
    // `clb new --attach`
    let mut opened = Value::Null;
    if body.get("attach").and_then(Value::as_bool).unwrap_or(false) {
        opened = json!(crate::cli::open_in_terminal(&ctx, &meta.id).is_ok());
    }
    Ok(json!({"id": meta.id, "opened": opened}))
}

/// What completes a typed folder, for the "new session" form: saved names that start with the
/// text, and the folders on disk that continue the path (which may begin with a saved name).
fn suggest(saved: &[folders::Folder], typed: &str) -> Value {
    let typed = typed.trim();
    let is_path = typed.starts_with(['/', '~', '.']);
    let mut items: Vec<String> = Vec::new();
    if !typed.is_empty() && !is_path && !typed.contains('/') {
        let wanted = typed.to_lowercase();
        items.extend(saved.iter().filter(|f| f.name.to_lowercase().starts_with(&wanted) && f.name != typed).map(|f| f.name.clone()));
    }
    let (expanded, exact) = if typed.is_empty() { (home_dir(), None) } else { folders::expand(saved, typed) };
    // A complete saved name, or a path that ends with `/`, is a folder to look inside.
    let (parent, prefix) = if typed.is_empty() || typed.ends_with('/') || exact.is_some() {
        (expanded, String::new())
    } else {
        match (expanded.parent(), expanded.file_name()) {
            (Some(parent), Some(name)) if !parent.as_os_str().is_empty() => (parent.to_path_buf(), name.to_string_lossy().to_string()),
            _ => return json!({"items": items}),
        }
    };
    let mut names: Vec<String> = std::fs::read_dir(&parent)
        .map(|entries| {
            entries
                .flatten()
                .filter(|e| e.path().is_dir())
                .map(|e| e.file_name().to_string_lossy().to_string())
                .filter(|n| n.to_lowercase().starts_with(&prefix.to_lowercase()) && (prefix.starts_with('.') || !n.starts_with('.')))
                .collect()
        })
        .unwrap_or_default();
    names.sort_by_key(|n| n.to_lowercase());
    items.extend(names.iter().take(40).map(|n| format!("{}/", short_path(&parent.join(n)))));
    json!({"items": items})
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keys_are_compared_in_full() {
        assert!(same_key("abc123", "abc123"));
        assert!(!same_key("abc124", "abc123"));
        assert!(!same_key("abc12", "abc123"));
        assert!(!same_key("", "abc123"));
    }

    #[test]
    fn the_key_is_in_the_part_of_the_link_that_is_never_sent() {
        let url = link(7717, "secret");
        assert_eq!(url, "http://127.0.0.1:7717/#k=secret");
        assert!(!url.split('#').next().unwrap().contains("secret"));
    }

    #[test]
    fn folder_suggestions() {
        let dir = tempfile::tempdir().unwrap();
        for name in ["Alpha", "alpine", "beta", ".hidden"] {
            std::fs::create_dir(dir.path().join(name)).unwrap();
        }
        std::fs::create_dir(dir.path().join("beta/inner")).unwrap();
        std::fs::write(dir.path().join("alfile"), "x").unwrap();
        let base = dir.path().display().to_string();
        let saved = vec![
            folders::Folder { name: "work".into(), path: base.clone() },
            folders::Folder { name: "web".into(), path: format!("{base}/beta") },
        ];
        // The last part of each suggestion (a folder's name, or a saved name).
        let items = |typed: &str| -> Vec<String> {
            suggest(&saved, typed)["items"]
                .as_array()
                .unwrap()
                .iter()
                .map(|v| v.as_str().unwrap().trim_end_matches('/').rsplit('/').next().unwrap().to_string())
                .collect()
        };
        assert_eq!(items(&format!("{base}/")), ["Alpha", "alpine", "beta"], "folders only, hidden ones left out");
        assert_eq!(items(&format!("{base}/al")), ["Alpha", "alpine"], "upper and lower case both match");
        assert_eq!(items(&format!("{base}/.h")), [".hidden"]);
        assert!(items(&format!("{base}/zzz")).is_empty());
        assert!(items("/definitely/not/here/x").is_empty());

        // Saved names complete like folders do, and a saved name can be looked into.
        assert_eq!(items("w"), ["work", "web"]);
        assert_eq!(items("wo"), ["work"]);
        assert_eq!(items("work"), ["Alpha", "alpine", "beta"], "a complete saved name shows what is inside it");
        assert_eq!(items("work/b"), ["beta"]);
        assert_eq!(items("web/"), ["inner"]);
        assert!(items("nothing-like-this").is_empty());
        let raw = suggest(&saved, "wo");
        assert_eq!(raw["items"][0], "work", "a saved name is suggested as the name itself");
    }

    #[test]
    fn a_file_name_in_the_address() {
        assert_eq!(query_value("/api/upload?name=Screen%20Shot%20%DA%AF.png", "name").as_deref(), Some("Screen Shot گ.png"));
        assert_eq!(query_value("/api/upload?x=1&name=a+b.txt", "name").as_deref(), Some("a b.txt"));
        assert_eq!(query_value("/api/upload?name=100%.txt%2", "name").as_deref(), Some("100%.txt%2"));
        assert_eq!(query_value("/api/upload", "name"), None);
        assert_eq!(query_value("/api/upload?other=1", "name"), None);
    }

    #[test]
    fn everything_the_command_line_does_is_on_the_page() {
        let server = include_str!("mod.rs");
        for command in crate::cli::command_names() {
            let Some((_, requests)) = PARITY.iter().find(|(name, _)| *name == command) else {
                panic!("`clb {command}` has no entry in PARITY: add what the page does for it");
            };
            assert!(!requests.is_empty(), "`clb {command}` maps to nothing");
            for request in *requests {
                assert!(server.contains(&format!("\"{request}\" =>")), "`clb {command}`: the server does not answer `{request}`");
                assert!(SCRIPT.contains(&format!("'{request}'")), "`clb {command}`: the page never asks for `{request}`");
            }
        }
        for (name, _) in PARITY {
            assert!(crate::cli::command_names().iter().any(|c| c == name), "PARITY lists `{name}`, which is not a command");
        }
    }

    #[test]
    fn every_key_the_command_line_can_press_is_on_the_page() {
        for key in Key::all() {
            let code = key.code();
            assert!(SCRIPT.contains(&format!("'{code}'")), "the page has no way to press `{code}`");
        }
        // And the keyboard itself: digits and the named keys.
        for needle in ["ArrowUp", "PageDown", "Backspace", "Escape", "[0-9]"] {
            assert!(SCRIPT.contains(needle), "{needle}");
        }
    }

    #[test]
    fn every_option_of_the_commands_has_its_place_on_the_page() {
        // `--all`, `--others`, `--history`, `--force`, `--attach`, `--name`, flags after `--`,
        // `--check`, `--rescan`, `--stop`: the page's own word or request for each.
        for (option, needle) in [
            ("close --all", "'close-all'"),
            ("rm --ended", "'forget-ended'"),
            ("ls --all", "'ended'"),
            ("ls --others", "'others'"),
            ("screen --history", "history: view.history"),
            ("send --force", "force: !!force"),
            ("send --now", "now: !!now"),
            ("new --attach", "attach: $('new-attach').checked"),
            ("new --name", "name: $('new-name').value"),
            ("new --continue / --pick", "mode: $('new-mode').value"),
            ("new -- flags", "flags: $('new-flags').value"),
            ("accounts --check", "login.logged_in"),
            ("accounts --rescan", "'accounts-rescan'"),
            ("accounts --all", "'accounts-all'"),
            ("accounts add", "'account-add'"),
            ("accounts add --dir", "dir: $('acc-dir').value"),
            ("accounts add --no-command", "command: $('acc-command').checked"),
            ("accounts login", "'account-login'"),
            ("accounts show / hide", "'account-show'"),
            ("gui --stop", "'stop-page'"),
        ] {
            assert!(SCRIPT.contains(needle), "`clb {option}` is not reachable on the page (looked for {needle})");
        }
        for id in ["btn-setup", "btn-telegram", "btn-terminal", "btn-close-all", "history", "new-attach", "tg-pair", "tg-start", "tg-stop", "tg-lock", "tg-unlock", "setup-rescan", "setup-stop", "btn-accounts", "dlg-accounts", "acc-list", "acc-add"] {
            assert!(INDEX.contains(&format!("id=\"{id}\"")), "the page has no element {id}");
            assert!(SCRIPT.contains(&format!("$('{id}')")), "the script never uses {id}");
        }
    }

    #[test]
    fn the_page_loads_nothing_from_outside() {
        // No file, link or frame from anywhere else, and no code or style written into the markup.
        // (The words "http://host:port" in the proxy hint are text, not something that is loaded.)
        for needle in ["src=\"http", "href=\"http", "src=\"//", "href=\"//", "<script>", "onclick=", "onerror=", "style=\"", "<iframe", "<img", "<object", "<embed"] {
            assert!(!INDEX.contains(needle), "index.html contains {needle}");
        }
        for needle in ["url(http", "@import"] {
            assert!(!STYLE.contains(needle), "app.css contains {needle}");
        }
        for (tag, own) in [("<script", "<script src=\"/app.js\">"), ("<link", "href=\"/")] {
            for line in INDEX.lines().filter(|l| l.contains(tag)) {
                assert!(line.contains(own), "only the page's own files may be loaded: {line}");
            }
        }
        // Text from a session is shown as text, never as markup.
        assert!(!SCRIPT.contains("innerHTML") && !SCRIPT.contains("insertAdjacentHTML") && !SCRIPT.contains("document.write"));
        assert!(!SCRIPT.contains("eval("));
    }
}
