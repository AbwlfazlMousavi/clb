//! A throw-away clb home for one test: its own config, its own tmux server, and `fake-claude` in
//! place of the real CLI. Nothing here touches ~/.clb or a real Claude session.

#![allow(dead_code)]

use serde_json::Value;
use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;
use std::process::{Command, Output, Stdio};
use serde_json::json;
use std::collections::VecDeque;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

pub const CLB: &str = env!("CARGO_BIN_EXE_clb");
pub const FAKE: &str = env!("CARGO_BIN_EXE_fake-claude");

pub struct Env {
    pub home: tempfile::TempDir,
    pub work: tempfile::TempDir,
}

impl Env {
    pub fn new() -> Env {
        Env::with(0, 3)
    }

    /// `port` is where the fake Telegram server listens (0 = none).
    pub fn with(port: u16, max_sessions: usize) -> Env {
        // A unix socket path may be about 100 bytes at most, so the home must be a short path.
        let home = tempfile::Builder::new().prefix("c").tempdir_in(env!("CARGO_TARGET_TMPDIR")).unwrap();
        let work = tempfile::tempdir().unwrap();
        let config = format!(
            r#"claude_bin = "{FAKE}"
usage_dir = "{usage}"
max_sessions = {max_sessions}
cols = 80
rows = 24

[[accounts]]
name = "main"
config_dir = ""
usage_key = "claude"

[[accounts]]
name = "second"
config_dir = "/fake/.claude-account-9"
usage_key = "claude-account-9"

[telegram]
token = "TESTTOKEN-secret"
chat_id = 42
api_base = "http://127.0.0.1:{port}"
"#,
            usage = home.path().join("usage").display(),
        );
        let path = home.path().join("config.toml");
        std::fs::write(&path, config).unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).unwrap();
        Env { home, work }
    }

    /// Two more accounts, `one` and `two`, each with a config folder of its own, where the fake CLI
    /// keeps its conversations as the real one does.
    pub fn two_accounts(&self) -> (PathBuf, PathBuf) {
        let one = self.home.path().join("acc-one");
        let two = self.home.path().join("acc-two");
        std::fs::create_dir_all(&one).unwrap();
        std::fs::create_dir_all(&two).unwrap();
        let mut config = std::fs::read_to_string(self.home.path().join("config.toml")).unwrap();
        for (name, folder) in [("one", &one), ("two", &two)] {
            config.push_str(&format!("\n[[accounts]]\nname = \"{name}\"\nconfig_dir = \"{}\"\nusage_key = \"{name}\"\n", folder.display()));
        }
        std::fs::write(self.home.path().join("config.toml"), config).unwrap();
        (one, two)
    }

    pub fn command(&self, args: &[&str]) -> Command {
        let mut c = Command::new(CLB);
        c.args(args).env("CLB_HOME", self.home.path()).env_remove("FAKE_CLAUDE_TRUST").stdin(Stdio::null());
        c
    }

    pub fn run(&self, args: &[&str]) -> Output {
        self.command(args).output().unwrap()
    }

    pub fn ok(&self, args: &[&str]) -> String {
        let out = self.run(args);
        assert!(
            out.status.success(),
            "clb {args:?} failed:\n{}\n{}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8_lossy(&out.stdout).to_string()
    }

    pub fn work_dir(&self) -> String {
        self.work.path().canonicalize().unwrap().display().to_string()
    }

    /// Start a session on the first account in the work folder and wait until it is ready.
    pub fn start(&self) -> String {
        let id = self.start_with(&["new", "-a", "main", "-p", &self.work_dir()], &[]);
        self.wait_state(&id, "idle");
        id
    }

    pub fn start_with(&self, args: &[&str], vars: &[(&str, &str)]) -> String {
        let mut c = self.command(args);
        for (k, v) in vars {
            c.env(k, v);
        }
        let out = c.output().unwrap();
        let text = String::from_utf8_lossy(&out.stdout).to_string();
        assert!(out.status.success(), "{text}\n{}", String::from_utf8_lossy(&out.stderr));
        // "started <id> · <name> · <account> in <folder>"
        text.split_whitespace().nth(1).expect("an id").to_string()
    }

    /// The STATE column of `clb ls --all` for one session.
    pub fn state(&self, id: &str) -> String {
        let listing = self.ok(&["ls", "--all"]);
        listing
            .lines()
            .find(|l| l.starts_with(id))
            .map(|l| l.chars().skip(17).take(30).collect::<String>().trim().to_string())
            .unwrap_or_else(|| "missing".to_string())
    }

    /// The NAME column of `clb ls --all` for one session.
    pub fn name(&self, id: &str) -> String {
        let listing = self.ok(&["ls", "--all"]);
        listing
            .lines()
            .find(|l| l.starts_with(id))
            .map(|l| l.chars().skip(55).take(26).collect::<String>().trim().to_string())
            .unwrap_or_else(|| "missing".to_string())
    }

    pub fn wait_name(&self, id: &str, wanted: &str) {
        let deadline = Instant::now() + Duration::from_secs(15);
        loop {
            let name = self.name(id);
            if name == wanted {
                return;
            }
            assert!(Instant::now() < deadline, "session {id} is named {name:?}, expected {wanted:?}\n{}", self.ok(&["ls", "--all"]));
            std::thread::sleep(Duration::from_millis(150));
        }
    }

    pub fn wait_state(&self, id: &str, wanted: &str) {
        let deadline = Instant::now() + Duration::from_secs(20);
        loop {
            let state = self.state(id);
            if state.starts_with(wanted) {
                return;
            }
            assert!(Instant::now() < deadline, "session {id} is {state:?}, expected {wanted:?}\n{}", self.ok(&["ls", "--all"]));
            std::thread::sleep(Duration::from_millis(150));
        }
    }

    /// What `clb result` shows now.
    #[allow(dead_code)]
    pub fn last_result(&self, id: &str) -> String {
        self.ok(&["result", id]).trim_end().to_string()
    }

    /// Wait until `clb result` shows this text.
    pub fn wait_result(&self, id: &str, wanted: &str) {
        let deadline = Instant::now() + Duration::from_secs(20);
        loop {
            let result = self.ok(&["result", id]);
            if result.trim_end() == wanted {
                return;
            }
            if Instant::now() >= deadline {
                let events: Vec<String> = self
                    .events(id)
                    .iter()
                    .map(|e| format!("{} {} {}", e["src"].as_str().unwrap_or(""), e["event"].as_str().unwrap_or(""), e["payload"]))
                    .collect();
                panic!("result of {id} is {result:?}, expected {wanted:?}\nevents:\n{}\nsessions:\n{}", events.join("\n"), self.ok(&["ls", "--all"]));
            }
            std::thread::sleep(Duration::from_millis(150));
        }
    }

    /// Every byte the fake CLI received from its terminal.
    pub fn typed(&self) -> Vec<u8> {
        std::fs::read(self.work.path().join(".fake-claude.log")).unwrap_or_default()
    }

    /// How the fake CLI was started.
    pub fn started(&self) -> Value {
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            if let Ok(text) = std::fs::read_to_string(self.work.path().join(".fake-claude.start")) {
                if let Ok(value) = serde_json::from_str(&text) {
                    return value;
                }
            }
            assert!(Instant::now() < deadline, "the fake CLI did not start");
            std::thread::sleep(Duration::from_millis(100));
        }
    }

    pub fn events(&self, id: &str) -> Vec<Value> {
        let path = self.home.path().join("sessions").join(id).join("events.jsonl");
        std::fs::read_to_string(path).unwrap_or_default().lines().filter_map(|l| serde_json::from_str(l).ok()).collect()
    }

    /// How a session was recorded when it was started (its folder, name, account).
    pub fn meta(&self, id: &str) -> Value {
        let path = self.home.path().join("sessions").join(id).join("meta.json");
        serde_json::from_str(&std::fs::read_to_string(path).expect("the session's record")).unwrap()
    }

    pub fn socket(&self) -> PathBuf {
        self.home.path().join("run/tmux.sock")
    }

    pub fn tmux(&self, args: &[&str]) -> String {
        let out = Command::new(tmux_bin()).arg("-S").arg(self.socket()).args(args).output().unwrap();
        String::from_utf8_lossy(&out.stdout).to_string()
    }

    pub fn pane_pid(&self, id: &str) -> i32 {
        self.tmux(&["list-panes", "-t", &format!("=clb-{id}:"), "-F", "#{pane_pid}"]).trim().parse().expect("a pid")
    }
}

impl Drop for Env {
    fn drop(&mut self) {
        // Leave nothing running, whatever the test did.
        let _ = Command::new(tmux_bin()).arg("-S").arg(self.socket()).arg("kill-server").output();
    }
}

pub fn tmux_bin() -> &'static str {
    if std::path::Path::new("/opt/homebrew/bin/tmux").exists() {
        "/opt/homebrew/bin/tmux"
    } else {
        "tmux"
    }
}

pub fn pid_alive(pid: i32) -> bool {
    Command::new("/bin/kill").args(["-0", &pid.to_string()]).stderr(Stdio::null()).status().map_or(false, |s| s.success())
}

pub fn contains(haystack: &[u8], needle: &[u8]) -> bool {
    haystack.windows(needle.len()).any(|w| w == needle)
}

// ---- a stand-in for api.telegram.org ---------------------------------------------------------------

/// The chat the test config is paired with.
pub const ME: i64 = 42;

pub fn now() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_secs()
}

#[derive(Default)]
pub struct Shared {
    queue: VecDeque<Value>,
    calls: Vec<(String, Value)>,
    next_update: i64,
    next_message: i64,
    /// Answer `sendRichMessage` as an API server that does not know the method.
    refuse_rich: bool,
}

/// A stand-in for api.telegram.org: it hands out queued updates and records every call.
pub struct FakeTelegram {
    pub shared: Arc<Mutex<Shared>>,
    pub port: u16,
}

impl FakeTelegram {
    pub fn start() -> FakeTelegram {
        let server = tiny_http::Server::http("127.0.0.1:0").unwrap();
        let port = server.server_addr().to_ip().unwrap().port();
        let shared = Arc::new(Mutex::new(Shared { next_update: 100, next_message: 1000, ..Default::default() }));
        let state = shared.clone();
        std::thread::spawn(move || {
            for mut request in server.incoming_requests() {
                let mut body = String::new();
                let _ = request.as_reader().read_to_string(&mut body);
                let body: Value = serde_json::from_str(&body).unwrap_or(Value::Null);
                let url = request.url().to_string();
                assert!(url.starts_with("/bot") && url.matches('/').count() == 2, "{url}");
                let method = url.rsplit('/').next().unwrap_or("").to_string();
                if method == "sendRichMessage" && state.lock().unwrap().refuse_rich {
                    state.lock().unwrap().calls.push(("sendRichMessage (refused)".to_string(), body.clone()));
                    let answer = json!({"ok": false, "error_code": 404, "description": "Not Found: method not found"}).to_string();
                    let _ = request.respond(tiny_http::Response::from_string(answer).with_status_code(404));
                    continue;
                }
                let result = {
                    let mut s = state.lock().unwrap();
                    match method.as_str() {
                        "getMe" => json!({"id": 1, "is_bot": true, "username": "clb_test_bot"}),
                        "getUpdates" => {
                            let offset = body["offset"].as_i64().unwrap_or(0);
                            // Like Telegram: asking from an offset confirms everything before it.
                            s.queue.retain(|u| offset < 0 || u["update_id"].as_i64().unwrap_or(0) >= offset);
                            if offset < 0 {
                                json!(s.queue.back().cloned().into_iter().collect::<Vec<_>>())
                            } else {
                                json!(s.queue.iter().cloned().collect::<Vec<_>>())
                            }
                        }
                        "sendMessage" | "sendRichMessage" => {
                            s.next_message += 1;
                            let id = s.next_message;
                            s.calls.push((method.clone(), body.clone()));
                            json!({"message_id": id})
                        }
                        _ => {
                            s.calls.push((method.clone(), body.clone()));
                            json!(true)
                        }
                    }
                };
                if method == "getUpdates" && result.as_array().map_or(true, |a| a.is_empty()) {
                    std::thread::sleep(Duration::from_millis(60));
                }
                let _ = request.respond(tiny_http::Response::from_string(json!({"ok": true, "result": result}).to_string()));
            }
        });
        FakeTelegram { shared, port }
    }

    pub fn push(&self, mut update: Value) {
        let mut s = self.shared.lock().unwrap();
        s.next_update += 1;
        update["update_id"] = json!(s.next_update);
        s.queue.push_back(update);
    }

    pub fn text_from(&self, chat: i64, kind: &str, text: &str, date: u64, reply_to: Option<i64>) {
        let mut message = json!({"message_id": 1, "date": date, "chat": {"id": chat, "type": kind}, "from": {"id": chat, "is_bot": false}, "text": text});
        if let Some(id) = reply_to {
            message["reply_to_message"] = json!({"message_id": id, "date": date, "chat": {"id": chat, "type": kind}});
        }
        self.push(json!({"message": message}));
    }

    pub fn text(&self, text: &str) {
        self.text_from(ME, "private", text, now(), None);
    }

    pub fn press_from(&self, from: i64, data: &str, on_message: i64) {
        self.push(json!({"callback_query": {"id": format!("q{data}"), "from": {"id": from, "is_bot": false},
            "message": {"message_id": on_message, "date": 1, "chat": {"id": from, "type": "private"}}, "data": data}}));
    }

    pub fn press(&self, data: &str) {
        self.press_from(ME, data, 1);
    }

    pub fn calls(&self) -> Vec<(String, Value)> {
        self.shared.lock().unwrap().calls.clone()
    }

    /// Wait for a call made after `from` that matches; returns its index and body.
    pub fn wait(&self, from: usize, what: &str, matches: impl Fn(&str, &Value) -> bool) -> (usize, Value) {
        let deadline = Instant::now() + Duration::from_secs(25);
        loop {
            let calls = self.calls();
            if let Some((i, (_, body))) = calls.iter().enumerate().skip(from).find(|(_, (m, b))| matches(m, b)) {
                return (i, body.clone());
            }
            if Instant::now() > deadline {
                let seen: Vec<String> = calls.iter().skip(from).map(|(m, b)| format!("{m}: {}", b["text"].as_str().unwrap_or(""))).collect();
                panic!("no call matched {what:?} after #{from}. Calls since then:\n{}", seen.join("\n---\n"));
            }
            std::thread::sleep(Duration::from_millis(80));
        }
    }

    /// Wait for a message (sent or edited in) whose text contains `part`.
    pub fn wait_text(&self, from: usize, part: &str) -> (usize, Value) {
        self.wait(from, part, |m, b| (m == "sendMessage" || m == "editMessageText") && b["text"].as_str().map_or(false, |t| t.contains(part)))
    }

    pub fn mark(&self) -> usize {
        self.calls().len()
    }

    #[allow(dead_code)]
    pub fn refuse_rich(&self, refuse: bool) {
        self.shared.lock().unwrap().refuse_rich = refuse;
    }
}

/// Where Claude (and the fake CLI) keeps a conversation in an account's config folder.
pub fn conversation_file(account: &std::path::Path, work: &str, conversation: &str) -> PathBuf {
    let project: String = work.chars().map(|c| if c.is_ascii_alphanumeric() { c } else { '-' }).collect();
    account.join("projects").join(project).join(format!("{conversation}.jsonl"))
}
