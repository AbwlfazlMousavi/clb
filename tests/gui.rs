//! The web page's server end to end: the real `clb gui`, a private tmux server and `fake-claude`.
//! Nothing here talks to Claude, and the server only ever listens on 127.0.0.1.

mod common;

use common::{contains, now, pid_alive, Env, FakeTelegram, CLB};
use serde_json::{json, Value};
use std::os::unix::fs::PermissionsExt;
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

struct Page {
    child: Child,
    port: u16,
    key: String,
}

impl Drop for Page {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn info(env: &Env) -> Option<Value> {
    serde_json::from_str(&std::fs::read_to_string(env.home.path().join("run/gui.json")).ok()?).ok()
}

fn wait_info(env: &Env) -> Value {
    let deadline = Instant::now() + Duration::from_secs(15);
    loop {
        if let Some(value) = info(env) {
            return value;
        }
        assert!(Instant::now() < deadline, "the page did not start");
        std::thread::sleep(Duration::from_millis(80));
    }
}

fn answer(result: Result<ureq::Response, ureq::Error>) -> (u16, String) {
    match result {
        Ok(r) => (r.status(), r.into_string().unwrap_or_default()),
        Err(ureq::Error::Status(code, r)) => (code, r.into_string().unwrap_or_default()),
        Err(e) => panic!("no answer: {e}"),
    }
}

impl Page {
    fn start(env: &Env) -> Page {
        Page::start_with(env, &[])
    }

    fn start_with(env: &Env, vars: &[(&str, &str)]) -> Page {
        let child = Command::new(CLB)
            .args(["gui", "--no-open"])
            .env("CLB_HOME", env.home.path())
            // Nothing is really opened by the tests: no browser tab and no Terminal window.
            .env("CLB_OPEN", "/usr/bin/true")
            .envs(vars.iter().map(|(k, v)| (k.to_string(), v.to_string())))
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        let value = wait_info(env);
        let page = Page { child, port: value["port"].as_u64().unwrap() as u16, key: value["key"].as_str().unwrap().to_string() };
        // Wait until it answers.
        let deadline = Instant::now() + Duration::from_secs(10);
        while ureq::get(&page.url("/")).call().is_err() {
            assert!(Instant::now() < deadline, "the page does not answer");
            std::thread::sleep(Duration::from_millis(50));
        }
        page
    }

    fn url(&self, path: &str) -> String {
        format!("http://127.0.0.1:{}{path}", self.port)
    }

    /// An API call the way the page makes it.
    fn api(&self, name: &str, body: Value) -> (u16, Value) {
        let (status, text) = answer(ureq::post(&self.url(&format!("/api/{name}"))).set("X-Clb-Key", &self.key).send_string(&body.to_string()));
        (status, serde_json::from_str(&text).unwrap_or(Value::Null))
    }

    fn ok(&self, name: &str, body: Value) -> Value {
        let (status, value) = self.api(name, body.clone());
        assert_eq!(status, 200, "{name} {body}: {value}");
        value
    }

    fn session(&self, id: &str) -> Value {
        let state = self.ok("state", json!({}));
        state["sessions"].as_array().unwrap().iter().find(|s| s["id"] == id).cloned().unwrap_or(Value::Null)
    }

    fn wait_kind(&self, id: &str, kind: &str) {
        let deadline = Instant::now() + Duration::from_secs(20);
        loop {
            let s = self.session(id);
            if s["kind"] == kind {
                return;
            }
            assert!(Instant::now() < deadline, "session {id} is {s}, expected kind {kind}");
            std::thread::sleep(Duration::from_millis(120));
        }
    }

    fn wait_result(&self, id: &str, wanted: &str) {
        let deadline = Instant::now() + Duration::from_secs(20);
        loop {
            let r = self.ok("result", json!({"id": id}));
            if r["text"] == wanted {
                return;
            }
            assert!(Instant::now() < deadline, "result of {id} is {r}, expected {wanted:?}");
            std::thread::sleep(Duration::from_millis(120));
        }
    }
}

#[test]
fn the_page_is_only_for_this_mac_and_this_link() {
    let env = Env::new();
    let page = Page::start(&env);

    // The file that says where the page is can only be read by the user.
    let mode = std::fs::metadata(env.home.path().join("run/gui.json")).unwrap().permissions().mode() & 0o777;
    assert_eq!(mode, 0o600);

    // The page itself: nothing secret in it, and it may load nothing from anywhere else.
    let response = ureq::get(&page.url("/")).call().unwrap();
    let policy = response.header("Content-Security-Policy").unwrap().to_string();
    assert!(policy.contains("default-src 'none'") && policy.contains("script-src 'self'") && policy.contains("frame-ancestors 'none'"));
    assert_eq!(response.header("X-Frame-Options"), Some("DENY"));
    assert_eq!(response.header("Cache-Control"), Some("no-store"));
    let html = response.into_string().unwrap();
    assert!(html.contains("<title>clb</title>"));
    assert!(!html.contains(&page.key));
    for file in ["/app.js", "/app.css"] {
        let (status, body) = answer(ureq::get(&page.url(file)).call());
        assert_eq!(status, 200);
        assert!(!body.contains(&page.key));
    }

    // Without the key nothing can be asked or done.
    let state = page.url("/api/state");
    assert_eq!(answer(ureq::post(&state).send_string("{}")).0, 401);
    assert_eq!(answer(ureq::post(&state).set("X-Clb-Key", "wrong").send_string("{}")).0, 401);
    let almost = format!("{}x", &page.key[..page.key.len() - 1]);
    assert_eq!(answer(ureq::post(&state).set("X-Clb-Key", &almost).send_string("{}")).0, 401);
    // The key in the address does not count: it must be the header, which another site cannot send.
    assert_eq!(answer(ureq::post(&format!("{state}?k={}", page.key)).send_string("{}")).0, 401);
    assert_eq!(page.api("state", json!({})).0, 200);

    // A web site that points one of its own names at this Mac is refused, key or not.
    for host in ["evil.example", &format!("evil.example:{}", page.port), "127.0.0.1", &format!("127.0.0.1.evil.example:{}", page.port)] {
        let (status, _) = answer(ureq::post(&state).set("Host", host).set("X-Clb-Key", &page.key).send_string("{}"));
        assert_eq!(status, 403, "Host: {host}");
        assert_eq!(answer(ureq::get(&page.url("/")).set("Host", host).call()).0, 403, "Host: {host}");
    }
    // So is a request another site's page makes.
    for origin in ["http://evil.example", "null", &format!("https://127.0.0.1:{}", page.port), "http://127.0.0.1:1"] {
        let (status, _) = answer(ureq::post(&state).set("Origin", origin).set("X-Clb-Key", &page.key).send_string("{}"));
        assert_eq!(status, 403, "Origin: {origin}");
    }
    for origin in [format!("http://127.0.0.1:{}", page.port), format!("http://localhost:{}", page.port)] {
        let (status, _) = answer(ureq::post(&state).set("Origin", &origin).set("X-Clb-Key", &page.key).send_string("{}"));
        assert_eq!(status, 200, "Origin: {origin}");
    }

    // Only the calls the page needs exist, and only as POST.
    assert_eq!(answer(ureq::get(&state).set("X-Clb-Key", &page.key).call()).0, 404);
    assert_eq!(page.api("shell", json!({"cmd": "id"})).0, 404);
    assert_eq!(answer(ureq::get(&page.url("/../config.toml")).call()).0, 404);
    assert_eq!(answer(ureq::get(&page.url("/config.toml")).call()).0, 404);

    // Bad input is refused.
    assert_eq!(answer(ureq::post(&state).set("X-Clb-Key", &page.key).send_string("not json")).0, 400);
    assert_eq!(answer(ureq::post(&state).set("X-Clb-Key", &page.key).send_string("[1,2]")).0, 400);
    let huge = json!({"id": "abcd", "text": "x".repeat(300 * 1024)}).to_string();
    assert_eq!(answer(ureq::post(&page.url("/api/send")).set("X-Clb-Key", &page.key).send_string(&huge)).0, 413);
    for id in ["../../etc", "", "ABCD", "a/b", ".."] {
        for call in ["screen", "result", "send", "key", "cancel", "close", "forget"] {
            assert_eq!(page.api(call, json!({"id": id, "text": "x", "key": "enter", "bind": 0})).0, 400, "{call} {id:?}");
        }
    }
    assert_eq!(page.api("screen", json!({"id": "zzzz"})).0, 404);
}

#[test]
fn a_session_driven_from_the_page() {
    let env = Env::new();
    let page = Page::start(&env);
    let work = env.work_dir();
    std::fs::create_dir(env.work.path().join("sub-one")).unwrap();
    std::fs::create_dir(env.work.path().join("Sub-two")).unwrap();

    // Accounts come in the config's order, with their usage; nothing is running.
    let state = page.ok("state", json!({}));
    let names: Vec<&str> = state["accounts"].as_array().unwrap().iter().map(|a| a["name"].as_str().unwrap()).collect();
    assert_eq!(names, ["main", "second"]);
    assert_eq!(state["accounts"][0]["short"], "no data");
    assert!(state["sessions"].as_array().unwrap().is_empty());

    // Folder suggestions for the form.
    let dirs = page.ok("dirs", json!({"path": format!("{work}/su")}));
    let items: Vec<&str> = dirs["items"].as_array().unwrap().iter().map(|i| i.as_str().unwrap()).collect();
    assert_eq!(items.len(), 2);
    assert!(items[0].ends_with("/sub-one/") && items[1].ends_with("/Sub-two/"), "{items:?}");

    // Starting: an account and a folder are needed, and risky flags stay a terminal-only choice.
    assert_eq!(page.api("new", json!({"path": work})).0, 400);
    assert_eq!(page.api("new", json!({"account": "second"})).0, 400);
    assert_eq!(page.api("new", json!({"account": "nobody", "path": work})).0, 400);
    assert_eq!(page.api("new", json!({"account": "second", "path": "/definitely/not/here"})).0, 400);
    // Flags that can never be used with clb are refused, confirmed or not.
    for flags in ["--settings x.json", "--bg", "-p --output-format json"] {
        for risky in [false, true] {
            let (status, value) = page.api("new", json!({"account": "second", "path": work, "flags": flags, "risky": risky}));
            assert_eq!(status, 400, "{flags}: {value}");
        }
    }
    // `-p` asks for a headless session (claude -p), and the page shows it as one.
    let headless = page.ok("new", json!({"account": "second", "path": work, "flags": "-p"}))["id"].as_str().unwrap().to_string();
    page.wait_kind(&headless, "idle");
    assert_eq!(page.session(&headless)["headless"], true);
    page.ok("close", json!({"id": headless}));
    page.ok("forget", json!({"id": headless}));
    // Flags that switch the permission prompts off need a clear yes first.
    for flags in ["--dangerously-skip-permissions", "--permission-mode bypassPermissions", "--mcp-config x.json"] {
        let (status, value) = page.api("new", json!({"account": "second", "path": work, "flags": flags}));
        assert_eq!(status, 409, "{flags}: {value}");
        assert_eq!(value["risky"].as_array().unwrap().len(), 1, "{value}");
    }
    assert!(page.ok("state", json!({}))["sessions"].as_array().unwrap().is_empty(), "nothing was started by the refused requests");

    let made = page.ok("new", json!({"account": "second", "path": work, "name": "from the page", "flags": "--model fable"}));
    let id = made["id"].as_str().unwrap().to_string();
    page.wait_kind(&id, "idle");
    let started = env.started();
    assert_eq!(started["config_dir"], "/fake/.claude-account-9");
    assert!(started["args"].as_array().unwrap().contains(&json!("fable")));
    let s = page.session(&id);
    assert_eq!(s["name"], "from the page");
    assert_eq!(s["account"], "second");
    assert_eq!(s["alive"], true);
    let state = page.ok("state", json!({}));
    assert_eq!(state["accounts"][1]["sessions"], 1);
    assert_eq!(state["recent"].as_array().unwrap().len(), 1, "the folder is offered again next time");

    // A prompt, its result and the screen. Markup in the text stays text.
    let text = "hello <b>from</b> the page & سلام";
    let sent = page.ok("send", json!({"id": id, "text": text}));
    assert_eq!(sent["confirmed"], true);
    page.wait_result(&id, &format!("echo: {text}"));
    let screen = page.ok("screen", json!({"id": id}));
    assert!(screen["text"].as_str().unwrap().contains("echo: hello <b>from</b> the page"));
    assert_eq!(screen["kind"], "idle");
    assert!(contains(&env.typed(), "\u{1b}[200~hello <b>from</b>".as_bytes()));
    assert!(page.session(&id)["result"].as_str().unwrap().starts_with("echo: hello"));

    // A dialog: text is held back, and a key only counts for the screen it was pressed on.
    page.ok("send", json!({"id": id, "text": "perm"}));
    page.wait_kind(&id, "waiting");
    assert_eq!(page.session(&id)["pending"], "Bash: echo hi");
    let (status, refused) = page.api("send", json!({"id": id, "text": "too early"}));
    assert_eq!(status, 409);
    assert_eq!(refused["dialog"], true);
    std::thread::sleep(Duration::from_millis(300));
    assert!(!contains(&env.typed(), b"too early"));

    let screen = page.ok("screen", json!({"id": id}));
    assert!(screen["text"].as_str().unwrap().contains("Do you want to proceed?"));
    let bind = screen["bind"].as_u64().unwrap();
    let (status, stale) = page.api("key", json!({"id": id, "key": "1", "bind": bind - 1}));
    assert_eq!(status, 409);
    assert_eq!(stale["stale"], true);
    assert_eq!(page.api("key", json!({"id": id, "key": "1"})).0, 409, "a press that does not say which screen it is for is refused");
    for bad in ["C-c", "kill-server", "", "11"] {
        assert_eq!(page.api("key", json!({"id": id, "key": bad, "bind": bind})).0, 400, "{bad}");
    }
    page.wait_kind(&id, "waiting");
    page.ok("key", json!({"id": id, "key": "1", "bind": bind}));
    page.wait_result(&id, "permission allowed");
    page.wait_kind(&id, "idle");

    // "Send anyway" is a deliberate second step: only then is text typed while a dialog is open.
    page.ok("send", json!({"id": id, "text": "ask"}));
    page.wait_kind(&id, "waiting");
    assert_eq!(page.api("send", json!({"id": id, "text": "on purpose"})).0, 409);
    std::thread::sleep(Duration::from_millis(300));
    assert!(!contains(&env.typed(), b"on purpose"));
    page.ok("send", json!({"id": id, "text": "on purpose", "force": true}));
    let deadline = Instant::now() + Duration::from_secs(10);
    while !contains(&env.typed(), b"on purpose") {
        assert!(Instant::now() < deadline, "the forced text was not typed");
        std::thread::sleep(Duration::from_millis(100));
    }
    page.wait_kind(&id, "idle");

    // Stop a running turn.
    page.ok("send", json!({"id": id, "text": "slow"}));
    page.wait_kind(&id, "busy");
    assert_eq!(page.ok("send", json!({"id": id, "text": "later"}))["queued"], true);
    assert_eq!(page.ok("cancel", json!({"id": id}))["stopped"], true);
    page.wait_kind(&id, "idle");
    assert_eq!(page.ok("cancel", json!({"id": id}))["stopped"], false);

    // Close really ends the process; an ended session keeps its result until it is forgotten.
    let pid = env.pane_pid(&id);
    assert_eq!(page.api("forget", json!({"id": id})).0, 400, "a running session cannot be forgotten");
    let closed = page.ok("close", json!({"id": id}));
    assert_eq!(closed["gone"], true);
    assert!(!pid_alive(pid));
    assert_eq!(page.session(&id)["kind"], "ended");
    assert_eq!(page.ok("screen", json!({"id": id}))["on_screen"], false);
    assert!(page.ok("result", json!({"id": id}))["text"].as_str().unwrap().starts_with("echo: "), "the last result is kept");
    page.ok("forget", json!({"id": id}));
    assert_eq!(page.session(&id), Value::Null);

    // Every action from the page is in the session's own record, marked as coming from the page.
    // (The record went with the session when it was forgotten; a second session shows it.)
    let made = page.ok("new", json!({"account": "main", "path": work}));
    let id = made["id"].as_str().unwrap().to_string();
    page.wait_kind(&id, "idle");
    page.ok("send", json!({"id": id, "text": "note this"}));
    page.wait_result(&id, "echo: note this");
    let events = env.events(&id);
    assert!(events.iter().any(|e| e["src"] == "clb" && e["event"] == "Launched" && e["payload"]["origin"] == "gui"));
    assert!(events.iter().any(|e| e["src"] == "clb" && e["event"] == "Send" && e["payload"]["origin"] == "gui"));
}

#[test]
fn the_command_finds_starts_and_stops_the_page() {
    let env = Env::new();
    assert!(env.ok(&["gui", "--stop"]).contains("was not being served"));

    // In the background: the command returns with the link, and the page keeps answering.
    let out = env.ok(&["gui", "-d", "--no-open"]);
    let value = wait_info(&env);
    let link = format!("http://127.0.0.1:{}/#k={}", value["port"], value["key"].as_str().unwrap());
    assert!(out.contains(&link), "{out}");
    let state = format!("http://127.0.0.1:{}/api/state", value["port"]);
    assert_eq!(answer(ureq::post(&state).set("X-Clb-Key", value["key"].as_str().unwrap()).send_string("{}")).0, 200);
    // Its tmux session is not one of the Claude sessions.
    assert!(env.ok(&["ls", "--all"]).contains("no sessions"));
    assert!(env.tmux(&["list-sessions", "-F", "#{session_name}"]).contains("clb-gui"));

    // Asked again, it does not start a second one; it gives the same link.
    let again = env.ok(&["gui", "--no-open"]);
    assert!(again.contains("already being served") && again.contains(&link), "{again}");

    // Stopping it ends the server, removes its file and makes the old link useless.
    let pid = value["pid"].as_i64().unwrap() as i32;
    assert!(env.ok(&["gui", "--stop"]).contains("no longer served"));
    let deadline = Instant::now() + Duration::from_secs(10);
    while pid_alive(pid) {
        assert!(Instant::now() < deadline, "the server is still running");
        std::thread::sleep(Duration::from_millis(100));
    }
    assert!(info(&env).is_none());
    assert!(ureq::post(&state).set("X-Clb-Key", value["key"].as_str().unwrap()).send_string("{}").is_err());
    assert!(!env.tmux(&["list-sessions", "-F", "#{session_name}"]).contains("clb-gui"));

    // A new start has a new key.
    let _ = env.ok(&["gui", "-d", "--no-open"]);
    let second = wait_info(&env);
    assert_ne!(second["key"], value["key"]);
    env.ok(&["gui", "--stop"]);
}

#[test]
fn a_foreground_page_stops_cleanly_on_a_signal() {
    let env = Env::new();
    let mut page = Page::start(&env);
    let pid = page.child.id() as i32;
    unsafe_kill(pid);
    let status = page.child.wait().unwrap();
    assert!(status.success(), "{status:?}");
    assert!(info(&env).is_none(), "the file with the key is removed when the page stops");
}

fn unsafe_kill(pid: i32) {
    let status = Command::new("/bin/kill").args(["-TERM", &pid.to_string()]).status().unwrap();
    assert!(status.success());
}

#[test]
fn saved_folders_through_the_page() {
    let env = Env::new();
    let page = Page::start(&env);
    let work = env.work_dir();
    std::fs::create_dir_all(env.work.path().join("api/v2")).unwrap();
    std::fs::create_dir(env.work.path().join("web")).unwrap();
    assert!(page.ok("state", json!({}))["folders"].as_array().unwrap().is_empty());

    for (body, why) in [
        (json!({"name": "two words", "path": work}), "cannot be a folder name"),
        (json!({"name": "../x", "path": work}), "cannot be a folder name"),
        (json!({"name": "", "path": work}), "cannot be a folder name"),
        (json!({"name": "work", "path": ""}), "choose the folder"),
        (json!({"name": "work", "path": "/definitely/not/here"}), "does not exist"),
    ] {
        let (status, value) = page.api("folder-add", body.clone());
        assert_eq!(status, 400, "{body}");
        assert!(value["error"].as_str().unwrap().contains(why), "{body}: {value}");
    }
    assert!(!env.home.path().join("folders.json").exists(), "refused requests save nothing");

    let saved = page.ok("folder-add", json!({"name": "work", "path": work}));
    assert_eq!(saved["existed"], false);
    let folders = page.ok("state", json!({}))["folders"].clone();
    assert_eq!(folders.as_array().unwrap().len(), 1);
    assert_eq!(folders[0]["name"], "work");
    assert_eq!(folders[0]["exists"], true);
    // The same list the terminal shows.
    assert!(env.ok(&["folder", "ls"]).starts_with("work "));

    // Suggestions know the names.
    assert_eq!(page.ok("dirs", json!({"path": "wo"}))["items"][0], "work");
    let inside: Vec<String> =
        page.ok("dirs", json!({"path": "work"}))["items"].as_array().unwrap().iter().map(|i| i.as_str().unwrap().to_string()).collect();
    assert_eq!(inside.len(), 2);
    assert!(inside[0].ends_with("/api/") && inside[1].ends_with("/web/"), "{inside:?}");
    assert!(page.ok("dirs", json!({"path": "work/api/"}))["items"][0].as_str().unwrap().ends_with("/api/v2/"));

    // Starting by the name, and in a folder inside it.
    let id = page.ok("new", json!({"account": "main", "path": "work"}))["id"].as_str().unwrap().to_string();
    page.wait_kind(&id, "idle");
    assert_eq!(page.session(&id)["name"], "work");
    assert_eq!(env.meta(&id)["cwd"], work.as_str());
    let inner = page.ok("new", json!({"account": "main", "path": "work/api/v2"}))["id"].as_str().unwrap().to_string();
    assert_eq!(env.meta(&inner)["cwd"], format!("{work}/api/v2"));
    assert_eq!(page.session(&inner)["name"], "v2");

    // Saving the name again moves it; removing it twice fails the second time.
    assert_eq!(page.ok("folder-add", json!({"name": "work", "path": "work/web"}))["existed"], true);
    assert!(env.ok(&["folder", "ls"]).trim_end().ends_with("/web"));
    page.ok("folder-rm", json!({"name": "work"}));
    assert_eq!(page.api("folder-rm", json!({"name": "work"})).0, 400);
    assert!(page.ok("state", json!({}))["folders"].as_array().unwrap().is_empty());
    assert!(env.work.path().join("web").is_dir(), "forgetting a name never touches the folder");
}

/// Poll a request until its answer satisfies `done`.
fn until(page: &Page, name: &str, what: &str, done: impl Fn(&Value) -> bool) -> Value {
    let deadline = Instant::now() + Duration::from_secs(20);
    loop {
        let value = page.ok(name, json!({}));
        if done(&value) {
            return value;
        }
        assert!(Instant::now() < deadline, "{name} never showed {what}: {value}");
        std::thread::sleep(Duration::from_millis(120));
    }
}

#[test]
fn what_only_the_terminal_could_do_before() {
    let env = Env::new();
    std::fs::create_dir_all(env.home.path().join("usage")).unwrap();
    let mut page = Page::start(&env);
    let work = env.work_dir();
    assert_eq!(page.ok("state", json!({}))["version"], env!("CARGO_PKG_VERSION"));

    // `clb doctor`: the same checks, word for word, and who is logged in.
    let report = page.ok("doctor", json!({}));
    assert_eq!(report["problems"], 0, "{report}");
    let terminal = env.ok(&["doctor"]);
    for check in report["checks"].as_array().unwrap() {
        assert!(terminal.contains(check["text"].as_str().unwrap()), "the page shows a check the terminal does not: {check}");
    }
    assert_eq!(report["checks"].as_array().unwrap().len(), terminal.lines().filter(|l| l.starts_with("ok") || l.starts_with("note") || l.starts_with("PROBLEM")).count());
    assert_eq!(report["logins"], json!([{"name": "main", "logged_in": true}, {"name": "second", "logged_in": true}]));

    // Flags that switch the permission prompts off: only after a clear yes.
    let flags = "--dangerously-skip-permissions --model fable";
    let (status, value) = page.api("new", json!({"account": "main", "path": work, "flags": flags}));
    assert_eq!(status, 409);
    assert_eq!(value["risky"], json!(["--dangerously-skip-permissions"]));
    assert!(page.ok("state", json!({}))["sessions"].as_array().unwrap().is_empty(), "nothing starts before the yes");
    let first = page.ok("new", json!({"account": "main", "path": work, "flags": flags, "risky": true}))["id"].as_str().unwrap().to_string();
    page.wait_kind(&first, "idle");
    assert!(env.started()["args"].as_array().unwrap().contains(&json!("--dangerously-skip-permissions")));
    assert_eq!(env.meta(&first)["origin"], "gui");

    // `clb new --attach` and `clb attach`: the real screen in a Terminal window.
    let run = env.home.path().join("run");
    let made = page.ok("new", json!({"account": "second", "path": work, "attach": true}));
    assert_eq!(made["opened"], true);
    let second = made["id"].as_str().unwrap().to_string();
    let file = run.join(format!("attach-{second}.command"));
    let script = std::fs::read_to_string(&file).unwrap();
    assert!(script.starts_with("#!/bin/sh\n") && script.trim_end().ends_with(&format!("attach {second}")), "{script}");
    assert!(script.contains(&format!("CLB_HOME='{}'", env.home.path().display())), "{script}");
    assert_eq!(std::fs::metadata(&file).unwrap().permissions().mode() & 0o777, 0o700);
    page.ok("attach", json!({"id": first}));
    assert!(run.join(format!("attach-{first}.command")).exists());
    assert!(!file.exists(), "the file of the earlier opening is removed");
    assert_eq!(page.api("attach", json!({"id": "zzzz"})).0, 404);
    page.wait_kind(&second, "idle");

    // `clb screen --history`: lines from before what is on the screen now.
    page.ok("send", json!({"id": first, "text": "the-first-marker"}));
    page.wait_result(&first, "echo: the-first-marker");
    for i in 0..14 {
        page.ok("send", json!({"id": first, "text": format!("filler {i}")}));
        page.wait_result(&first, &format!("echo: filler {i}"));
    }
    let shown = page.ok("screen", json!({"id": first}));
    assert!(!shown["text"].as_str().unwrap().contains("the-first-marker"), "it has scrolled off the screen");
    assert_eq!(shown["history"], 0);
    let earlier = page.ok("screen", json!({"id": first, "history": 200}));
    assert!(earlier["text"].as_str().unwrap().contains("echo: the-first-marker"));
    assert!(earlier["text"].as_str().unwrap().contains("echo: filler 13"));
    // Asking for more than the terminal has kept gives all of it, and says how much that is.
    let all = page.ok("screen", json!({"id": first, "history": 99_999_999u64}));
    assert!(all["history_size"].as_u64().unwrap() > 0 && all["history"] == all["history_size"], "{} of {}", all["history"], all["history_size"]);
    assert!(all["text"].as_str().unwrap().contains("echo: the-first-marker"));
    assert_eq!(all["fullscreen"], false);

    // `clb key`: every key the terminal can press.
    let bind = page.ok("screen", json!({"id": second}))["bind"].clone();
    for key in ["0", "1", "2", "3", "4", "5", "6", "7", "8", "9", "up", "down", "left", "right", "tab", "stab", "space", "pgup", "pgdn", "bs", "esc", "enter"] {
        let (status, value) = page.api("key", json!({"id": second, "key": key, "bind": bind}));
        assert_eq!(status, 200, "{key}: {value}");
    }

    // `clb close --all`.
    let pids = [env.pane_pid(&first), env.pane_pid(&second)];
    let done = page.ok("close-all", json!({}));
    assert_eq!(done["closed"].as_array().unwrap().len(), 2, "{done}");
    assert!(done["still_running"].as_array().unwrap().is_empty());
    assert!(!pid_alive(pids[0]) && !pid_alive(pids[1]));
    assert_eq!(page.api("attach", json!({"id": first})).0, 400, "an ended session has no screen to open");
    assert_eq!(page.ok("close-all", json!({}))["closed"], json!([]));

    // `clb gui --stop`, from the page itself.
    page.ok("stop-page", json!({}));
    let status = page.child.wait().unwrap();
    assert!(status.success());
    assert!(info(&env).is_none());
}

#[test]
fn the_telegram_bot_is_set_up_and_run_from_the_page() {
    let tg = FakeTelegram::start();
    let env = Env::with(tg.port, 3);
    std::fs::create_dir_all(env.home.path().join("usage")).unwrap();
    // Start from nothing: no token and no paired chat.
    let config = env.home.path().join("config.toml");
    let text = std::fs::read_to_string(&config).unwrap();
    std::fs::write(&config, text.replace("TESTTOKEN-secret", "").replace("chat_id = 42", "chat_id = 0")).unwrap();
    let page = Page::start(&env);

    let t = page.ok("telegram", json!({}));
    assert_eq!((t["token_set"].clone(), t["paired"].clone(), t["running"].clone(), t["locked"].clone()), (json!(false), json!(false), json!(false), json!(false)));
    assert_eq!(t["pairing"]["step"], "idle");

    // Nothing can start without a token, and the page says why.
    let (status, value) = page.api("telegram-start", json!({}));
    assert_eq!(status, 400);
    assert!(value["error"].as_str().unwrap().contains("BotFather"), "{value}");
    page.ok("pair-start", json!({}));
    let failed = until(&page, "pair-status", "a failed pairing", |v| v["pairing"]["step"] == "failed");
    assert!(failed["pairing"]["error"].as_str().unwrap().contains("no bot token"), "{failed}");

    // The token and the proxy are checked before they are written.
    for bad in ["not a token", "123456:short", "abc:AAfake-token_for-tests-0123456789", "123:AA fake token with spaces 0123456789"] {
        assert_eq!(page.api("telegram-save", json!({"token": bad})).0, 400, "{bad}");
    }
    assert_eq!(page.api("telegram-save", json!({"proxy": "nonsense"})).0, 400);
    assert!(!std::fs::read_to_string(&config).unwrap().contains("nonsense"));

    let token = "123456789:AAfake-token_for-tests-0123456789";
    let saved = page.ok("telegram-save", json!({"token": token}));
    assert_eq!(saved["changed"], json!(["token"]));
    assert_eq!(saved["telegram"]["token_set"], true);
    assert!(std::fs::read_to_string(&config).unwrap().contains(token));
    assert_eq!(std::fs::metadata(&config).unwrap().permissions().mode() & 0o777, 0o600);
    // The token goes in and never comes back out.
    for answer in [saved, page.ok("telegram", json!({})), page.ok("state", json!({})), page.ok("doctor", json!({}))] {
        assert!(!answer.to_string().contains("AAfake"), "{answer}");
    }

    // `clb pair`: the code is shown on the page; only the chat that sends exactly it is paired.
    page.ok("pair-start", json!({}));
    let waiting = until(&page, "pair-status", "the code", |v| v["pairing"]["step"] == "waiting");
    let code = waiting["pairing"]["code"].as_str().unwrap().to_string();
    assert_eq!(code.len(), 8);
    assert_eq!(waiting["pairing"]["bot"], "clb_test_bot");
    tg.text_from(777, "private", "WRONGCODE", now(), None);
    tg.text_from(555, "group", &code, now(), None);
    std::thread::sleep(Duration::from_millis(500));
    assert_eq!(page.ok("pair-status", json!({}))["pairing"]["step"], "waiting");
    // Asking again while it waits gives the same code, not a second pairing.
    assert_eq!(page.ok("pair-start", json!({}))["pairing"]["code"], code.as_str());
    tg.text_from(4242, "private", &code, now(), None);
    let done = until(&page, "pair-status", "the pairing", |v| v["pairing"]["step"] == "done");
    assert_eq!(done["pairing"]["chat_id"], 4242);
    assert_eq!(done["telegram"]["paired"], true);
    assert_eq!(page.ok("state", json!({}))["telegram"]["chat_id"], 4242);
    assert!(std::fs::read_to_string(&config).unwrap().contains("chat_id = 4242"));

    // `clb serve -d`.
    let started = page.ok("telegram-start", json!({}));
    assert_eq!(started["started"], true);
    assert_eq!(started["telegram"]["running"], true);
    let (_, hello) = tg.wait_text(0, "is running on the Mac");
    assert_eq!(hello["chat_id"], 4242);
    assert_eq!(page.ok("telegram-start", json!({}))["started"], false, "it is not started twice");
    assert!(env.ok(&["doctor"]).contains("the bot is running in the background"));
    // Pairing reads the same bot, so it is refused while the bot runs.
    page.ok("pair-start", json!({}));
    let refused = until(&page, "pair-status", "the refusal", |v| v["pairing"]["step"] == "failed");
    assert!(refused["pairing"]["error"].as_str().unwrap().contains("stop it first"));

    // `clb lock` and `clb unlock`, from either side.
    assert_eq!(page.ok("lock", json!({}))["telegram"]["locked"], true);
    assert!(env.home.path().join("locked").exists());
    env.ok(&["unlock"]);
    assert_eq!(page.ok("telegram", json!({}))["locked"], false);
    env.ok(&["lock"]);
    assert_eq!(page.ok("unlock", json!({}))["telegram"]["locked"], false);
    assert!(!env.home.path().join("locked").exists());

    // `clb stop`.
    let stopped = page.ok("telegram-stop", json!({}));
    assert_eq!((stopped["stopped"].clone(), stopped["telegram"]["running"].clone()), (json!(true), json!(false)));
    assert_eq!(page.ok("telegram-stop", json!({}))["stopped"], false);
    assert!(env.ok(&["stop"]).contains("no bot was running"));

    // The proxy is saved the same way, and can be removed again.
    let saved = page.ok("telegram-save", json!({"proxy": "socks5://127.0.0.1:1080"}));
    assert_eq!(saved["changed"], json!(["proxy"]));
    assert_eq!(saved["telegram"]["proxy"], "socks5://127.0.0.1:1080");
    assert_eq!(page.ok("telegram-save", json!({"proxy": "socks5://127.0.0.1:1080"}))["changed"], json!([]));
    assert_eq!(page.ok("telegram-save", json!({"proxy": ""}))["telegram"]["proxy"], "");
    assert!(std::fs::read_to_string(&config).unwrap().contains(token), "saving the proxy leaves the token alone");
}

#[test]
fn accounts_logged_in_later_are_found() {
    let env = Env::new();
    // A pretend home folder with Claude account folders in it.
    let home = tempfile::tempdir().unwrap();
    for folder in [".claude", ".claude-account-7", ".claude-account-9"] {
        std::fs::create_dir(home.path().join(folder)).unwrap();
    }
    let home_dir = home.path().display().to_string();
    let page = Page::start_with(&env, &[("HOME", &home_dir)]);

    // The default account is in the config already; the two others are new.
    let found = page.ok("accounts-rescan", json!({}));
    assert_eq!(found["added"], json!(["claude7", "claude9"]));
    let names: Vec<String> = page.ok("state", json!({}))["accounts"].as_array().unwrap().iter().map(|a| a["name"].as_str().unwrap().to_string()).collect();
    assert_eq!(names, ["main", "second", "claude7", "claude9"], "new accounts go after the ones already there");
    assert_eq!(page.ok("accounts-rescan", json!({}))["added"], json!([]));
    // A session can be started under a found account at once.
    let id = page.ok("new", json!({"account": "claude7", "path": env.work_dir()}))["id"].as_str().unwrap().to_string();
    page.wait_kind(&id, "idle");
    assert_eq!(env.started()["config_dir"], format!("{home_dir}/.claude-account-7"));
    // Nothing else in the config changed.
    let text = std::fs::read_to_string(env.home.path().join("config.toml")).unwrap();
    assert!(text.contains("TESTTOKEN-secret") && text.contains("chat_id = 42") && text.contains("max_sessions = 3"));

    // The same from the terminal; an account that is not logged in is not added.
    std::fs::create_dir(home.path().join(".claude-account-11")).unwrap();
    let logged_out = env.command(&["accounts", "--rescan"]).env("HOME", &home_dir).env("FAKE_CLAUDE_LOGGED_OUT", "1").output().unwrap();
    assert!(String::from_utf8_lossy(&logged_out.stdout).contains("no new logged-in account"));
    let out = env.command(&["accounts", "--rescan"]).env("HOME", &home_dir).output().unwrap();
    let out = String::from_utf8_lossy(&out.stdout).to_string();
    assert!(out.contains("added claude11"), "{out}");
    assert_eq!(out.lines().filter(|l| l.starts_with("claude") || l.starts_with("main") || l.starts_with("second")).count(), 5, "{out}");
}

#[test]
fn names_resume_model_and_mode_through_the_page() {
    let env = Env::new();
    let page = Page::start(&env);
    let work = env.work_dir();
    let args = |env: &Env| -> Vec<String> { env.started()["args"].as_array().unwrap().iter().map(|a| a.as_str().unwrap().to_string()).collect() };
    let wait = |what: &str, done: &dyn Fn() -> bool| {
        let deadline = Instant::now() + Duration::from_secs(15);
        while !done() {
            assert!(Instant::now() < deadline, "never: {what}");
            std::thread::sleep(Duration::from_millis(120));
        }
    };

    // `clb new --continue`: the most recent conversation of the folder.
    assert_eq!(page.api("new", json!({"account": "main", "path": work, "mode": "sideways"})).0, 400);
    let id = page.ok("new", json!({"account": "main", "path": work, "mode": "continue"}))["id"].as_str().unwrap().to_string();
    page.wait_kind(&id, "idle");
    assert!(args(&env).contains(&"--continue".to_string()));

    // The name: the folder's, then Claude's own, then the user's.
    assert_eq!(page.session(&id)["named_by"], "folder");
    page.ok("send", json!({"id": id, "text": "plan the release"}));
    page.wait_result(&id, "echo: plan the release");
    wait("Claude's name", &|| page.session(&id)["name"] == "plan the release");
    assert_eq!(page.session(&id)["named_by"], "claude");
    let done = page.ok("rename", json!({"id": id, "name": "  release plan "}));
    assert_eq!((done["name"].clone(), done["told_claude"].clone()), (json!("release plan"), json!(true)));
    assert_eq!(page.session(&id)["named_by"], "you");
    assert_eq!(page.api("rename", json!({"id": id, "name": "x".repeat(61)})).0, 400);
    assert_eq!(page.api("rename", json!({"id": id, "name": "two\nlines"})).0, 400);
    // Taking the user's name away: Claude's own (which the rename also changed) is shown.
    wait("Claude to show the new name", &|| page.ok("screen", json!({"id": id}))["text"].as_str().unwrap().contains("Session renamed to: release plan"));
    page.ok("state", json!({}));
    let auto = page.ok("rename", json!({"id": id, "name": ""}));
    assert_eq!(auto["name"], "release plan");
    assert_eq!(page.session(&id)["named_by"], "claude");

    // The model and the mode, shown and changed.
    let screen = page.ok("screen", json!({"id": id}));
    assert_eq!((screen["mode"].clone(), screen["model"].clone()), (json!("auto mode"), json!("claude-opus-5-5")));
    assert_eq!(page.ok("mode", json!({"id": id}))["mode"], "manual mode");
    assert_eq!(page.ok("mode", json!({"id": id, "show": true}))["mode"], "manual mode");
    assert_eq!(page.ok("screen", json!({"id": id}))["mode"], "manual mode");
    assert_eq!(page.ok("model", json!({"id": id, "name": "sonnet"}))["list"], false);
    wait("the new model", &|| page.session(&id)["model"] == "sonnet");
    for bad in ["two words", "opus;rm -rf", "$(id)"] {
        assert_eq!(page.api("model", json!({"id": id, "name": bad})).0, 400, "{bad}");
    }
    // Without a name Claude shows its own list on the screen; it is answered with keys.
    assert_eq!(page.ok("model", json!({"id": id}))["list"], true);
    wait("Claude's list of models", &|| page.ok("screen", json!({"id": id}))["text"].as_str().unwrap().contains("Select model"));
    let bind = page.ok("screen", json!({"id": id}))["bind"].clone();
    page.ok("key", json!({"id": id, "key": "1", "bind": bind}));
    wait("the picked model", &|| page.session(&id)["model"] == "claude-opus-5-5");
    // What clb typed for its buttons (/rename, /model) is not among what ↑ goes back through.
    assert_eq!(page.ok("history", json!({"id": id}))["prompts"], json!(["plan the release"]));
    // Not while a dialog is open.
    page.ok("send", json!({"id": id, "text": "perm"}));
    page.wait_kind(&id, "waiting");
    for (call, body) in [("mode", json!({"id": id})), ("model", json!({"id": id, "name": "opus"})), ("model", json!({"id": id}))] {
        let (status, value) = page.api(call, body);
        assert_eq!((status, value["dialog"].clone()), (409, json!(true)), "{call}");
    }
    assert_eq!(page.ok("mode", json!({"id": id, "show": true}))["mode"], "manual mode", "looking is always fine");
    let bind = page.ok("screen", json!({"id": id}))["bind"].clone();
    page.ok("key", json!({"id": id, "key": "1", "bind": bind}));
    page.wait_kind(&id, "idle");

    // `clb resume`: only an ended session, and it comes back with its conversation and its name.
    assert_eq!(page.api("resume", json!({"id": id})).0, 400);
    assert_eq!(page.session(&id)["resumable"], false);
    page.ok("close", json!({"id": id}));
    assert_eq!(page.session(&id)["resumable"], true);
    let again = page.ok("resume", json!({"id": id}))["id"].as_str().unwrap().to_string();
    page.wait_kind(&again, "idle");
    assert!(args(&env).contains(&"--resume".to_string()));
    assert_eq!(page.session(&id), Value::Null, "the ended record became the resumed session");
    assert_eq!(page.session(&again)["name"], "release plan");
    page.ok("close", json!({"id": again}));

    // `clb rm --ended`: every closed session at once; a running one is not touched.
    let keep = page.ok("new", json!({"account": "main", "path": work}))["id"].as_str().unwrap().to_string();
    page.wait_kind(&keep, "idle");
    let extra = page.ok("new", json!({"account": "second", "path": work}))["id"].as_str().unwrap().to_string();
    page.wait_kind(&extra, "idle");
    page.ok("close", json!({"id": extra}));
    assert_eq!(page.ok("forget-ended", json!({}))["forgotten"], 2);
    assert_eq!((page.session(&again), page.session(&extra)), (Value::Null, Value::Null));
    assert_eq!(page.session(&keep)["kind"], "idle");
    assert_eq!(page.ok("forget-ended", json!({}))["forgotten"], 0);
    page.ok("close", json!({"id": keep}));
    page.ok("forget", json!({"id": keep}));

    // A session that was started without the permission prompts is resumed that way only after a yes.
    let risky = page.ok("new", json!({"account": "second", "path": work, "flags": "--dangerously-skip-permissions", "risky": true}))["id"].as_str().unwrap().to_string();
    page.wait_kind(&risky, "idle");
    page.ok("close", json!({"id": risky}));
    let (status, value) = page.api("resume", json!({"id": risky}));
    assert_eq!(status, 409);
    assert_eq!(value["risky"], json!(["--dangerously-skip-permissions"]));
    assert_eq!(page.session(&risky)["kind"], "ended", "nothing was started");
    let back = page.ok("resume", json!({"id": risky, "risky": true}))["id"].as_str().unwrap().to_string();
    page.wait_kind(&back, "idle");
    assert!(args(&env).contains(&"--dangerously-skip-permissions".to_string()));
}

#[test]
fn the_most_sessions_at_once_is_set_on_the_page() {
    let env = Env::new();
    let page = Page::start(&env);
    assert_eq!(page.ok("state", json!({}))["max_sessions"], 3);
    // One session runs; a limit of 1 then refuses the next, and a higher one lets it in.
    let first = page.ok("new", json!({"account": "main", "path": env.work_dir()}))["id"].as_str().unwrap().to_string();
    page.wait_kind(&first, "idle");
    assert_eq!(page.ok("max-sessions", json!({"max": 1}))["max_sessions"], 1);
    assert_eq!(page.ok("state", json!({}))["max_sessions"], 1);
    let (status, refused) = page.api("new", json!({"account": "main", "path": env.work_dir()}));
    assert_eq!(status, 400);
    assert!(refused["error"].as_str().unwrap().contains("max_sessions = 1"), "{refused}");
    page.ok("max-sessions", json!({"max": 51}));
    let second = page.ok("new", json!({"account": "main", "path": env.work_dir()}))["id"].as_str().unwrap().to_string();
    page.wait_kind(&second, "idle");
    // Only that line of the config changed; what is no number in range is refused and changes nothing.
    let text = std::fs::read_to_string(env.home.path().join("config.toml")).unwrap();
    assert!(text.contains("max_sessions = 51") && !text.contains("max_sessions = 3") && text.contains("TESTTOKEN-secret") && text.contains("chat_id = 42"), "{text}");
    for bad in [json!({"max": 0}), json!({"max": 501}), json!({"max": "many"}), json!({})] {
        assert_eq!(page.api("max-sessions", bad.clone()).0, 400, "{bad}");
    }
    assert_eq!(page.ok("state", json!({}))["max_sessions"], 51);
}

#[test]
fn choices_own_answers_and_hints_through_the_page() {
    let env = Env::new();
    std::fs::create_dir(env.work.path().join("src")).unwrap();
    std::fs::write(env.work.path().join("src/main.rs"), "fn main() {}").unwrap();
    std::fs::write(env.work.path().join("notes.md"), "notes").unwrap();
    let page = Page::start(&env);
    let id = page.ok("new", json!({"account": "main", "path": env.work_dir()}))["id"].as_str().unwrap().to_string();
    page.wait_kind(&id, "idle");
    let values = |answer: &Value| -> Vec<String> { answer["hints"].as_array().unwrap().iter().map(|h| h["value"].as_str().unwrap().to_string()).collect() };
    let labels = |screen: &Value| -> Vec<String> {
        screen["dialog"]["choices"].as_array().unwrap().iter().map(|c| format!("{}. {}", c["key"].as_str().unwrap(), c["label"].as_str().unwrap())).collect()
    };
    let screen_with = |part: &str| -> Value {
        let deadline = Instant::now() + Duration::from_secs(15);
        loop {
            let screen = page.ok("screen", json!({"id": id}));
            if screen["text"].as_str().unwrap().contains(part) {
                return screen;
            }
            assert!(Instant::now() < deadline, "the screen never showed {part:?}: {}", screen["text"]);
            std::thread::sleep(Duration::from_millis(120));
        }
    };

    // Hints: Claude's own lists, for a command and for a file.
    assert_eq!(values(&page.ok("hints", json!({"id": id, "text": "/"}))).len(), 5, "what the CLI shows first");
    assert_eq!(
        values(&page.ok("hints", json!({"id": id, "text": "/", "more": true}))),
        ["/clear", "/compact", "/mobile", "/model", "/morning", "/rename", "/usage"],
        "further down the same list"
    );
    let commands = page.ok("hints", json!({"id": id, "text": "/mo"}));
    assert_eq!(values(&commands), ["/mobile", "/model", "/morning"]);
    assert_eq!(commands["hints"][1]["kind"], "command");
    assert_eq!(commands["hints"][1]["description"], "Switch model (currently Opus 5.5)");
    let files = page.ok("hints", json!({"id": id, "text": "@"}));
    assert_eq!(values(&files), ["notes.md", "src/"]);
    assert_eq!(files["hints"][0]["kind"], "path");
    assert_eq!(values(&page.ok("hints", json!({"id": id, "text": "@src/"}))), ["src/main.rs"]);
    for bad in ["mo", "/two words", "", "hello @x"] {
        assert_eq!(page.api("hints", json!({"id": id, "text": bad})).0, 400, "{bad:?}");
    }
    // Asking left nothing in the input box.
    page.ok("send", json!({"id": id, "text": "plain"}));
    page.wait_result(&id, "echo: plain");
    assert_eq!(page.ok("screen", json!({"id": id}))["dialog"], Value::Null, "no dialog: a numbered list in an answer is not one");

    // A question: its choices in Claude's words, and a place for an own answer.
    page.ok("send", json!({"id": id, "text": "ask"}));
    page.wait_kind(&id, "waiting");
    let screen = screen_with("Type something.");
    assert_eq!(labels(&screen), ["1. Red", "2. Blue", "3. Type something.", "4. Chat about this"]);
    assert_eq!(screen["dialog"]["choices"][1]["number"], 2);
    assert_eq!(screen["dialog"]["own_answer"], true);
    assert_eq!(screen["dialog"]["choices"][0]["selected"], true);
    assert_eq!(screen["status"], "waiting: question");
    let bind = screen["bind"].as_u64().unwrap();
    // An answer is for the screen it was written on; hints are not fetched into a dialog.
    assert_eq!(page.api("answer", json!({"id": id, "text": "teal", "bind": bind - 1})).1["stale"], true);
    assert_eq!(page.api("answer", json!({"id": id, "text": "teal"})).0, 409);
    assert_eq!(page.api("hints", json!({"id": id, "text": "/mo"})).1["dialog"], true);
    assert_eq!(page.api("answer", json!({"id": id, "text": "   ", "bind": bind})).0, 400);
    page.ok("answer", json!({"id": id, "text": "teal, please <b>", "bind": bind}));
    page.wait_result(&id, "you answered: teal, please <b>");
    page.wait_kind(&id, "idle");

    // A permission prompt: choices, but no place for text.
    page.ok("send", json!({"id": id, "text": "perm"}));
    page.wait_kind(&id, "waiting");
    let screen = screen_with("Do you want to proceed?");
    assert_eq!(labels(&screen), ["1. Yes", "2. No"]);
    assert_eq!(screen["dialog"]["own_answer"], false);
    let (status, refused) = page.api("answer", json!({"id": id, "text": "do it differently", "bind": screen["bind"]}));
    assert_eq!((status, refused["dialog"].clone()), (409, json!(true)));
    std::thread::sleep(Duration::from_millis(300));
    assert!(!contains(&env.typed(), b"do it differently"));
    page.ok("key", json!({"id": id, "key": "1", "bind": screen["bind"]}));
    page.wait_kind(&id, "idle");

    // One of Claude's own lists (no hook reports it): its choices are found on the screen.
    page.ok("model", json!({"id": id}));
    let screen = screen_with("Select model");
    assert_eq!(labels(&screen), ["1. Default (recommended)", "2. Sonnet"]);
    assert_eq!(screen["dialog"]["own_answer"], false);
    page.ok("key", json!({"id": id, "key": "2", "bind": screen["bind"]}));
    let deadline = Instant::now() + Duration::from_secs(10);
    while page.session(&id)["model"] != "claude-sonnet-5-5" {
        assert!(Instant::now() < deadline, "the model was not changed");
        std::thread::sleep(Duration::from_millis(120));
    }
}

#[test]
fn a_dialog_without_numbers_through_the_page() {
    let env = Env::new();
    // The first dialog in a new folder: "No, exit" (marked) / "Yes, I trust this folder".
    let id = env.start_with(&["new", "-a", "main", "-p", &env.work_dir()], &[("FAKE_CLAUDE_TRUST", "plain")]);
    let page = Page::start(&env);
    let deadline = Instant::now() + Duration::from_secs(10);
    let screen = loop {
        let screen = page.ok("screen", json!({"id": id}));
        if screen["text"].as_str().unwrap().contains("Yes, I trust this folder") {
            break screen;
        }
        assert!(Instant::now() < deadline, "the dialog never showed: {}", screen["text"]);
        std::thread::sleep(Duration::from_millis(100));
    };
    assert_eq!(screen["kind"], "starting");
    let choices = screen["dialog"]["choices"].as_array().unwrap();
    let rows: Vec<(&str, &str, u64, bool)> =
        choices.iter().map(|c| (c["key"].as_str().unwrap(), c["label"].as_str().unwrap(), c["number"].as_u64().unwrap(), c["selected"].as_bool().unwrap())).collect();
    assert_eq!(rows, [("", "No, exit", 1, true), ("", "Yes, I trust this folder", 2, false)]);
    assert_eq!(screen["dialog"]["own_answer"], false);
    let bind = screen["bind"].as_u64().unwrap();

    // A request made for another screen, another label or a choice that is not there picks nothing.
    assert_eq!(page.api("choose", json!({"id": id, "number": 2, "label": "Yes, I trust this folder", "bind": bind + 1})).1["stale"], true);
    let (status, wrong) = page.api("choose", json!({"id": id, "number": 2, "label": "No, exit", "bind": bind}));
    assert!(status == 400 && wrong["error"].as_str().unwrap().contains("the dialog changed"), "{wrong}");
    assert_eq!(page.api("choose", json!({"id": id, "number": 7, "label": "x", "bind": bind})).0, 400);
    assert!(env.typed().is_empty(), "nothing was pressed");

    let picked = page.ok("choose", json!({"id": id, "number": 2, "label": "Yes, I trust this folder", "bind": bind}));
    assert_eq!(picked["picked"], "Yes, I trust this folder");
    page.wait_kind(&id, "idle");
    assert_eq!(env.typed(), b"\x1b[B\r");
    assert_eq!(page.ok("screen", json!({"id": id}))["dialog"], Value::Null);
}

#[test]
fn earlier_lines_send_now_and_the_suggestion_through_the_page() {
    let env = Env::new();
    let page = Page::start(&env);
    let id = page.ok("new", json!({"account": "main", "path": env.work_dir()}))["id"].as_str().unwrap().to_string();
    page.wait_kind(&id, "idle");

    // Earlier lines: how many the terminal kept, and all of them on request.
    page.ok("send", json!({"id": id, "text": "lines"}));
    page.wait_result(&id, "printed 120 lines");
    let screen = page.ok("screen", json!({"id": id}));
    let kept = screen["history_size"].as_u64().unwrap();
    assert!(kept >= 90, "{kept} lines kept");
    assert_eq!((screen["fullscreen"].clone(), screen["history"].clone(), screen["suggestion"].clone()), (json!(false), json!(0), Value::Null));
    assert!(!screen["text"].as_str().unwrap().contains("line 1\n"));
    let more = page.ok("screen", json!({"id": id, "history": 40}));
    assert!(more["text"].as_str().unwrap().contains("line 70\n") && !more["text"].as_str().unwrap().contains("line 1\n"));
    let all = page.ok("screen", json!({"id": id, "history": 20000}));
    assert!(all["text"].as_str().unwrap().contains("line 1\n") && all["history"] == json!(kept));

    // Send now: not queued behind the running step.
    page.ok("send", json!({"id": id, "text": "slow"}));
    page.wait_kind(&id, "busy");
    assert_eq!(page.ok("send", json!({"id": id, "text": "queued one"}))["queued"], true);
    let now = page.ok("send", json!({"id": id, "text": "right now", "now": true}));
    assert_eq!(now["queued"], false);
    page.wait_result(&id, "echo: right now");
    assert!(page.ok("screen", json!({"id": id}))["text"].as_str().unwrap().contains("echo: queued one"));
    // The keys alone.
    page.ok("send", json!({"id": id, "text": "slow"}));
    page.wait_kind(&id, "busy");
    page.ok("send", json!({"id": id, "text": "another"}));
    let bind = page.ok("screen", json!({"id": id}))["bind"].clone();
    page.ok("key", json!({"id": id, "key": "now", "bind": bind}));
    page.wait_result(&id, "echo: another");
    page.wait_kind(&id, "idle");

    // Claude's suggested next prompt.
    page.ok("send", json!({"id": id, "text": "suggest"}));
    page.wait_result(&id, "I made the change.");
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        let screen = page.ok("screen", json!({"id": id}));
        if screen["suggestion"] == "run the tests" {
            break;
        }
        assert!(Instant::now() < deadline, "no suggestion: {}", screen["text"]);
        std::thread::sleep(Duration::from_millis(150));
    }

    // A result with a table is handed over as Claude wrote it; the page draws it.
    page.ok("send", json!({"id": id, "text": "table"}));
    page.wait_kind(&id, "idle");
    assert!(page.ok("result", json!({"id": id}))["text"].as_str().unwrap().contains("| Apple | **Red** |"));

    // A shell that keeps running after a turn: the state says so (Claude's status line shows it).
    page.ok("send", json!({"id": id, "text": "bg"}));
    page.wait_result(&id, "started it in the background");
    page.wait_kind(&id, "shell");
    assert_eq!(page.session(&id)["status"], "waiting for shell response");
    let screen = page.ok("screen", json!({"id": id}));
    assert_eq!((screen["kind"].clone(), screen["status"].clone(), screen["dialog"].clone()), (json!("shell"), json!("waiting for shell response"), Value::Null));
}

#[test]
fn a_session_in_claudes_full_screen_mode_through_the_page() {
    let env = Env::new();
    let config = env.home.path().join("config.toml");
    let text = std::fs::read_to_string(&config).unwrap();
    std::fs::write(&config, format!("scrollback = false\n{text}")).unwrap();
    let id = env.start_with(&["new", "-a", "main", "-p", &env.work_dir()], &[("FAKE_CLAUDE_FULLSCREEN", "1")]);
    env.wait_state(&id, "idle");
    let page = Page::start(&env);
    let screen = page.ok("screen", json!({"id": id, "history": 500}));
    assert_eq!((screen["fullscreen"].clone(), screen["history_size"].clone(), screen["history"].clone()), (json!(true), json!(0), json!(0)));
    // Its own keys scroll it.
    for key in ["pgup", "pgdn", "top", "bottom"] {
        let bind = page.ok("screen", json!({"id": id}))["bind"].clone();
        page.ok("key", json!({"id": id, "key": key, "bind": bind}));
    }
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        let text = page.ok("screen", json!({"id": id}))["text"].as_str().unwrap().to_string();
        if ["[page up]", "[page down]", "[start]", "[latest]"].iter().all(|mark| text.contains(mark)) {
            break;
        }
        assert!(Instant::now() < deadline, "{text}");
        std::thread::sleep(Duration::from_millis(100));
    }
}

#[test]
fn workspaces_in_the_pages_data() {
    let env = Env::new();
    let api = env.work.path().join("api");
    std::fs::create_dir(&api).unwrap();
    let api = std::fs::canonicalize(&api).unwrap().display().to_string();
    let page = Page::start(&env);
    assert_eq!(page.ok("state", json!({}))["workspaces"], json!([]));
    // The page's own settings: the keyboard goes to the screen unless that was switched off.
    assert_eq!(page.ok("state", json!({}))["settings"]["keyboard"], true);
    assert_eq!(page.ok("settings-save", json!({"keyboard": false}))["keyboard"], false);
    assert_eq!(page.ok("state", json!({}))["settings"]["keyboard"], false);
    assert!(std::fs::read_to_string(env.home.path().join("ui.json")).unwrap().contains("\"keyboard\":false"));
    assert_eq!(page.ok("settings-save", json!({"keyboard": true}))["keyboard"], true);
    // Which folding parts of the list are open: both folded ("Closed sessions", "Not started by clb"), until opened.
    let defaults = page.ok("state", json!({}))["settings"].clone();
    assert_eq!((defaults["closed_open"].clone(), defaults["others_open"].clone()), (json!(false), json!(false)));
    let now = page.ok("settings-save", json!({"closed_open": true, "nonsense": true}));
    assert_eq!((now["closed_open"].clone(), now["keyboard"].clone(), now.get("nonsense").is_none()), (json!(true), json!(true), true));
    assert_eq!(page.ok("state", json!({}))["settings"]["closed_open"], true);
    page.ok("settings-save", json!({"closed_open": false}));
    assert_eq!(page.ok("state", json!({}))["settings"]["closed_open"], false, "folded again, and kept so");
    let first = page.ok("new", json!({"account": "main", "path": env.work_dir()}))["id"].as_str().unwrap().to_string();
    let second = page.ok("new", json!({"account": "main", "path": api}))["id"].as_str().unwrap().to_string();
    page.wait_kind(&first, "idle");
    page.wait_kind(&second, "idle");
    page.ok("folder-add", json!({"name": "shop", "path": env.work_dir()}));
    let state = page.ok("state", json!({}));
    let spaces = state["workspaces"].as_array().unwrap();
    let rows: Vec<(&str, u64, u64)> = spaces.iter().map(|w| (w["name"].as_str().unwrap(), w["open"].as_u64().unwrap(), w["closed"].as_u64().unwrap())).collect();
    assert_eq!(rows, [("api", 1, 0), ("shop", 1, 0)], "by name");
    assert_eq!(spaces[0]["dir"], json!(api));
    // Each session says which workspace it is in.
    assert_eq!(page.session(&first)["workspace"], spaces[1]["key"]);
    assert_eq!(page.session(&second)["workspace"], spaces[0]["key"]);
    assert_ne!(spaces[0]["key"], spaces[1]["key"]);
}

#[test]
fn groups_order_and_history_through_the_page() {
    let env = Env::new();
    let api = env.work.path().join("api");
    std::fs::create_dir(&api).unwrap();
    let api = std::fs::canonicalize(&api).unwrap().display().to_string();
    let page = Page::start(&env);
    let start = |path: &str| {
        let id = page.ok("new", json!({"account": "main", "path": path}))["id"].as_str().unwrap().to_string();
        page.wait_kind(&id, "idle");
        id
    };
    let (a, b, c) = (start(&env.work_dir()), start(&env.work_dir()), start(&api));
    let running = || -> Vec<String> {
        let state = page.ok("state", json!({}));
        state["sessions"].as_array().unwrap().iter().filter(|s| s["kind"] != "ended").map(|s| s["id"].as_str().unwrap().to_string()).collect()
    };
    let spaces = || -> Vec<(String, bool, u64)> {
        let state = page.ok("state", json!({}));
        state["workspaces"].as_array().unwrap().iter().map(|w| (w["name"].as_str().unwrap().to_string(), w["group"].as_bool().unwrap(), w["open"].as_u64().unwrap())).collect()
    };
    let work_name = env.work.path().canonicalize().unwrap().file_name().unwrap().to_string_lossy().to_string();

    // The order: oldest first (here all three started in the same second), until the user drags
    // them into another.
    let mut first = running();
    first.sort();
    let mut all = vec![a.clone(), b.clone(), c.clone()];
    all.sort();
    assert_eq!(first, all);
    page.ok("order-save", json!({"ids": [c, a, b]}));
    assert_eq!(running(), [c.clone(), a.clone(), b.clone()]);
    assert_eq!(page.api("order-save", json!({"ids": [a, "../x"]})).0, 400);
    assert_eq!(page.api("order-save", json!({"ids": [a, "zzzz"]})).0, 400, "not a session");
    assert_eq!(running(), [c.clone(), a.clone(), b.clone()], "nothing was changed by a refused order");

    // A group of the user's own: its sessions are in it, and not in their folders' workspaces.
    let key = page.ok("ws-group", json!({"name": " Review ", "ids": [a, c]}))["key"].as_str().unwrap().to_string();
    assert!(key.starts_with('g') && key.len() == 7, "{key}");
    assert_eq!(spaces(), [("Review".to_string(), true, 2), (work_name.clone(), false, 1)], "the api folder has no session outside the group");
    let in_group = page.session(&a);
    assert_eq!((in_group["workspace"].as_str(), in_group["folder"].as_str()), (Some(key.as_str()), Some(work_name.as_str())));
    assert_ne!(in_group["folder_key"], in_group["workspace"]);
    assert_eq!(page.session(&b)["workspace"], page.session(&b)["folder_key"]);
    assert_eq!(page.api("ws-group", json!({"name": "review", "ids": []})).0, 400, "that name is taken");
    assert_eq!(page.api("ws-group", json!({"key": "g000000", "ids": [b]})).0, 400, "no such group");
    assert_eq!(page.api("ws-group", json!({"name": "  ", "ids": [b]})).0, 400);
    assert_eq!(page.api("ws-group", json!({"name": "All", "ids": [b]})).0, 400);
    assert_eq!(page.api("ws-group", json!({"name": "other", "ids": ["../../etc"]})).0, 400);
    // An empty group is kept, and shown.
    let empty = page.ok("ws-group", json!({"name": "later", "ids": []}))["key"].as_str().unwrap().to_string();
    assert_eq!(spaces()[1], ("later".to_string(), true, 0));
    page.ok("ws-rename", json!({"key": key, "name": "Checks"}));
    assert_eq!(page.api("ws-rename", json!({"key": key, "name": "later"})).0, 400);
    assert_eq!(page.ok("ws-drop", json!({"key": empty}))["sessions"], 0);
    assert_eq!(page.api("ws-drop", json!({"key": empty})).0, 400);
    // The command line sees the same.
    let listing = env.ok(&["ws"]);
    assert!(listing.contains("Checks") && listing.contains("(your group)"), "{listing}");
    let only = env.ok(&["ls", "-w", "checks"]);
    assert!(only.contains(&a) && only.contains(&c) && !only.contains(&b), "{only}");
    env.ok(&["ws", "ungroup", &c]);
    assert_eq!(page.session(&c)["workspace"], page.session(&c)["folder_key"]);
    assert_eq!(page.ok("ws-ungroup", json!({"ids": [c]}))["taken"], 0);

    // What was sent to a session, newest first, each once: ↑ in the message box.
    assert_eq!(page.ok("history", json!({"id": a}))["prompts"], json!([]));
    for text in ["fix the tests", "now the docs", "fix the tests"] {
        page.ok("send", json!({"id": a, "text": text}));
        page.wait_result(&a, &format!("echo: {text}"));
    }
    assert_eq!(page.ok("history", json!({"id": a}))["prompts"], json!(["fix the tests", "now the docs"]));
    assert_eq!(page.api("history", json!({"id": "../x"})).0, 400);

    // Resumed, it keeps its prompts, its group and its place.
    page.ok("close", json!({"id": a}));
    page.wait_kind(&a, "ended");
    let again = page.ok("resume", json!({"id": a}))["id"].as_str().unwrap().to_string();
    page.wait_kind(&again, "idle");
    assert_eq!(page.ok("history", json!({"id": again}))["prompts"], json!(["fix the tests", "now the docs"]));
    assert_eq!(page.session(&again)["workspace"], json!(key));
    assert_eq!(running(), [c.clone(), again.clone(), b.clone()]);

    // Removing the group closes nothing: its session is back in its folder's workspace.
    let dropped = page.ok("ws-drop", json!({"key": key}));
    assert_eq!((dropped["name"].as_str(), dropped["sessions"].as_u64()), (Some("Checks"), Some(1)));
    assert_eq!(page.session(&again)["kind"], "idle");
    assert_eq!(page.session(&again)["workspace"], page.session(&again)["folder_key"]);

    // A forgotten session leaves the order.
    page.ok("close", json!({"id": b}));
    page.wait_kind(&b, "ended");
    page.ok("forget", json!({"id": b}));
    page.ok("state", json!({}));
    let layout = std::fs::read_to_string(env.home.path().join("layout.json")).unwrap();
    assert!(!layout.contains(&b) && layout.contains(&again), "{layout}");
    assert_eq!(std::fs::metadata(env.home.path().join("layout.json")).unwrap().permissions().mode() & 0o777, 0o600);
}

#[test]
fn a_session_shown_on_the_page_fills_its_screen_box() {
    let env = Env::new();
    // Given back 0.7 s after the page last looked (45 s outside the tests).
    let page = Page::start_with(&env, &[("CLB_PAGE_FIT_GRACE_MS", "700")]);
    let id = page.ok("new", json!({"account": "main", "path": env.work_dir()}))["id"].as_str().unwrap().to_string();
    page.wait_kind(&id, "idle");
    let size = || -> String {
        let panes = env.tmux(&["list-panes", "-a", "-F", "#{session_name} #{window_width}x#{window_height}"]);
        panes.lines().find(|l| l.starts_with(&format!("clb-{id} "))).unwrap_or_default().split(' ').nth(1).unwrap_or_default().to_string()
    };
    assert_eq!(size(), "80x24", "the size in the config");
    // A look without a box (the command line, the bot) changes nothing.
    assert_eq!(page.ok("screen", json!({"id": id}))["size"], json!([80, 24]));
    assert_eq!(size(), "80x24");
    // The page's box: the terminal gets its width, as a Terminal window would; its rows in steps
    // of four (33 → 36), so that a notice coming and going above the box changes nothing.
    assert_eq!(page.ok("screen", json!({"id": id, "cols": 132, "rows": 33, "viewer": "tab-a"}))["size"], json!([132, 36]));
    assert_eq!(size(), "132x36");
    assert_eq!(page.ok("screen", json!({"id": id, "cols": 132, "rows": 34, "viewer": "tab-a"}))["size"], json!([132, 36]));
    // A box lower than the config's rows: those rows stay (the box scrolls to the newest lines).
    assert_eq!(page.ok("screen", json!({"id": id, "cols": 132, "rows": 12, "viewer": "tab-a"}))["size"], json!([132, 24]));
    assert_eq!(size(), "132x24");
    // Another tab showing it in another box waits for its turn: no resizing back and forth.
    assert_eq!(page.ok("screen", json!({"id": id, "cols": 90, "rows": 20, "viewer": "tab-b"}))["size"], json!([132, 24]));
    assert_eq!(size(), "132x24");
    // Within bounds clb keeps a session usable in.
    assert_eq!(page.ok("screen", json!({"id": id, "cols": 5, "rows": 9999, "viewer": "tab-a"}))["size"], json!([40, 200]));
    assert_eq!(size(), "40x200");
    page.ok("screen", json!({"id": id, "cols": 120, "rows": 30, "viewer": "tab-a"}));
    // The page looks away: the session gets its own size back, the one the phone reads well.
    let deadline = Instant::now() + Duration::from_secs(10);
    while size() != "80x24" {
        assert!(Instant::now() < deadline, "still {}", size());
        std::thread::sleep(Duration::from_millis(100));
    }
    // And when the page stops, every size it gave is given back.
    page.ok("screen", json!({"id": id, "cols": 100, "rows": 25, "viewer": "tab-a"}));
    assert_eq!(size(), "100x28");
    page.ok("stop-page", json!({}));
    let deadline = Instant::now() + Duration::from_secs(10);
    while size() != "80x24" {
        assert!(Instant::now() < deadline, "still {} after the page stopped", size());
        std::thread::sleep(Duration::from_millis(100));
    }
}

#[test]
fn the_fable_limit_and_the_machines_in_the_pages_data() {
    let env = Env::new();
    let page = Page::start(&env);
    // No session of the account waits for a prompt: nothing can be read.
    let (status, refused) = page.api("usage-read", json!({"account": "main"}));
    assert!(status == 409 && refused["error"].as_str().unwrap().contains("no session of main is waiting"), "{refused}");
    assert_eq!(page.ok("state", json!({}))["accounts"][0]["fable"], Value::Null);
    let id = page.ok("new", json!({"account": "main", "path": env.work_dir()}))["id"].as_str().unwrap().to_string();
    page.wait_kind(&id, "idle");
    let read = page.ok("usage-read", json!({"account": "main"}));
    assert_eq!((read["id"].clone(), read["bars"].as_array().unwrap().len()), (json!(id), 3));
    let state = page.ok("state", json!({}));
    let fable = &state["accounts"][0]["fable"];
    assert_eq!((fable["pct"].clone(), fable["label"].clone()), (json!(97.0), json!("Current week (Fable)")));
    assert!(fable["resets"].as_str().unwrap().starts_with("Resets Dec 5") && fable["read_ago"].is_string());
    // Claude's words in another zone than this machine's: they are shown as they are.
    assert_eq!(fable["resets_in"], "Dec 5 1pm");
    // The 5-hour number from the screen (in UTC there: its moment is known), as nothing newer was
    // reported; the week's moment is not known, so the week stays as reported (nothing).
    let five = &state["accounts"][0]["five_hour"];
    assert_eq!((five["pct"].clone(), five["from_screen"].clone()), (json!(12.0), json!(true)), "{five}");
    assert!(five["resets_in"].as_str().map_or(false, |t| !t.is_empty() && !t.contains("pm")), "{five}");
    assert_eq!(state["accounts"][0]["seven_day"], Value::Null);
    assert_eq!(state["accounts"][1]["fable"], Value::Null, "read for one account only");
    // The session's own tags: its account and its model.
    assert_eq!((page.session(&id)["account"].clone(), page.session(&id)["model"].clone()), (json!("main"), json!("claude-opus-5-5")));

    // This Mac's own numbers (no second machine is set in tests).
    let deadline = Instant::now() + Duration::from_secs(15);
    let machines = loop {
        let machines = page.ok("state", json!({}))["hardware"].clone();
        if machines.as_array().map_or(false, |m| !m.is_empty()) {
            break machines;
        }
        assert!(Instant::now() < deadline, "no hardware numbers");
        std::thread::sleep(Duration::from_millis(200));
    };
    let mac = &machines[0];
    assert_eq!((machines.as_array().unwrap().len(), mac["name"].clone(), mac["reachable"].clone()), (1, json!("Mac"), json!(true)));
    assert!(mac["threads"].as_u64().unwrap() >= 1 && mac["ram_total_gb"].as_f64().unwrap() >= 1.0);
    assert!((0.0..=100.0).contains(&mac["cpu"].as_f64().unwrap()) && (0.0..=100.0).contains(&mac["ram"].as_f64().unwrap()));
}

#[test]
fn snippets_through_the_page() {
    let env = Env::new();
    let page = Page::start(&env);
    assert_eq!(page.ok("state", json!({}))["snippets"], json!([]));
    // Saved once, under a name. A bad one is refused.
    for (body, why) in [(json!({"name": "", "text": "x"}), "a name"), (json!({"name": "n", "text": "  "}), "no text"), (json!({"name": "x".repeat(41), "text": "x"}), "a name")] {
        let (status, refused) = page.api("snippet-save", body);
        assert!(status == 400 && refused["error"].as_str().unwrap().contains(why), "{refused}");
    }
    page.ok("snippet-save", json!({"name": "review", "text": "Review this change for bugs.\nBe brief."}));
    page.ok("snippet-save", json!({"name": "db password", "text": "s3cr3t-P@ss", "secret": true}));
    // The list has names; the text of a secret one is not in it.
    let state = page.ok("state", json!({}));
    assert_eq!(state["snippets"], json!([{"name": "review", "secret": false, "preview": "Review this change for bugs. Be brief."}, {"name": "db password", "secret": true, "preview": "••••••"}]));
    assert!(!state.to_string().contains("s3cr3t"));
    // Its text is handed over when it is asked for by name (to put it into the prompt).
    assert_eq!(page.ok("snippet-get", json!({"name": "DB Password"}))["text"], "s3cr3t-P@ss");
    assert_eq!(page.api("snippet-get", json!({"name": "nothing"})).0, 404);
    // The file is the user's alone.
    use std::os::unix::fs::PermissionsExt;
    assert_eq!(std::fs::metadata(env.home.path().join("snippets.json")).unwrap().permissions().mode() & 0o777, 0o600);
    // Saving under the same name replaces it, in its place.
    page.ok("snippet-save", json!({"name": "Review", "text": "Review it."}));
    assert_eq!(page.ok("state", json!({}))["snippets"][0], json!({"name": "Review", "secret": false, "preview": "Review it."}));

    // A prompt with the secret in it reaches Claude as written; clb's own records hold its name instead.
    let id = page.ok("new", json!({"account": "main", "path": env.work_dir()}))["id"].as_str().unwrap().to_string();
    page.wait_kind(&id, "idle");
    page.ok("send", json!({"id": id, "text": "log in with s3cr3t-P@ss please"}));
    page.wait_result(&id, "echo: log in with s3cr3t-P@ss please");
    assert!(contains(&env.typed(), b"log in with s3cr3t-P@ss please"), "typed into the session as it is");
    let events = env.events(&id);
    let sent = events.iter().find(|e| e["event"] == "Send").unwrap();
    assert_eq!(sent["payload"]["text"], "log in with ‹db password› please");
    let reported = events.iter().find(|e| e["event"] == "UserPromptSubmit").unwrap();
    assert_eq!(reported["payload"]["prompt"], "log in with ‹db password› please");
    assert_eq!(page.ok("result", json!({"id": id}))["prompt"], "log in with ‹db password› please");

    // Removed.
    assert_eq!(page.ok("snippet-rm", json!({"name": "db password"}))["removed"], true);
    assert_eq!(page.ok("snippet-rm", json!({"name": "db password"}))["removed"], false);
    assert_eq!(page.ok("state", json!({}))["snippets"].as_array().unwrap().len(), 1);
}

/// A pretend home folder: the default account, a logged-out `~/.claude-account-2` and its command.
fn pretend_home() -> tempfile::TempDir {
    let home = tempfile::tempdir().unwrap();
    std::fs::create_dir(home.path().join(".claude")).unwrap();
    std::fs::create_dir(home.path().join(".claude-account-2")).unwrap();
    std::fs::write(home.path().join(".claude-account-2/logged-out"), "").unwrap();
    std::fs::write(home.path().join(".zshrc"), "claude2() {\n  CLAUDE_CONFIG_DIR=\"$HOME/.claude-account-2\" claude \"$@\"\n}\n").unwrap();
    home
}

#[test]
fn every_account_through_the_page() {
    let env = Env::new();
    let home = pretend_home();
    let home_dir = home.path().display().to_string();
    let logins = home.path().join("logins.txt").display().to_string();
    let vars = [("HOME", home_dir.as_str()), ("SHELL", "/bin/zsh"), ("ZDOTDIR", ""), ("FAKE_CLAUDE_EMAIL", "me@example.com"), ("FAKE_CLAUDE_LOGINS", logins.as_str())];
    let page = Page::start_with(&env, &vars);
    let names = |state: &Value| -> Vec<(String, bool)> {
        state["accounts"].as_array().unwrap().iter().map(|a| (a["name"].as_str().unwrap().to_string(), a["hidden"].as_bool().unwrap())).collect()
    };

    // Every account on the Mac, with its command, folder and login, and what a new one would be.
    let all = page.ok("accounts-all", json!({}));
    let listed: Vec<&str> = all["accounts"].as_array().unwrap().iter().map(|a| a["name"].as_str().unwrap()).collect();
    assert_eq!(listed, ["main", "second", "claude2"]);
    let main = &all["accounts"][0];
    assert_eq!((main["shown"].clone(), main["command"].clone(), main["folder"].clone()), (json!(true), json!("claude"), json!("~/.claude")));
    assert_eq!((main["logged_in"].clone(), main["email"].clone(), main["plan"].clone()), (json!(true), json!("me@example.com"), json!("Max 20x")));
    assert_eq!(all["accounts"][1]["exists"], false);
    let two = &all["accounts"][2];
    assert_eq!((two["shown"].clone(), two["in_config"].clone(), two["logged_in"].clone(), two["command"].clone()), (json!(false), json!(false), json!(false), json!("claude2")));
    assert_eq!(all["next"], json!({"name": "claude3", "folder": "~/.claude-account-3"}));
    assert_eq!(all["rc"], "~/.zshrc");

    // The switch: showing claude2 adds it to clb; hiding main takes its card away and refuses new sessions.
    assert_eq!(page.ok("account-show", json!({"name": "claude2", "shown": true}))["name"], "claude2");
    page.ok("account-show", json!({"name": "main", "shown": false}));
    let state = page.ok("state", json!({}));
    assert_eq!(names(&state), [("main".to_string(), true), ("second".to_string(), false), ("claude2".to_string(), false)]);
    let (code, refused) = page.api("new", json!({"account": "main", "path": env.work_dir()}));
    assert_eq!(code, 400);
    assert!(refused["error"].as_str().unwrap().contains("hidden"), "{refused}");
    assert_eq!(page.ok("accounts-all", json!({}))["accounts"][0]["shown"], false);
    let (code, _) = page.api("account-show", json!({"name": "main"}));
    assert_eq!(code, 400, "it says which way");

    // A change made in the terminal reaches the page by itself.
    let shown = env.command(&["accounts", "show", "main"]).env("HOME", &home_dir).output().unwrap();
    assert!(shown.status.success());
    until(&page, "state", "main is shown again", |state| state["accounts"][0]["hidden"] == false);

    // A new account: its folder, its command in ~/.zshrc, its place in clb.
    let made = page.ok("account-add", json!({"name": "", "dir": "", "command": true}));
    assert_eq!(made, json!({"name": "claude3", "folder": "~/.claude-account-3", "command": "claude3", "rc": "~/.zshrc", "folder_existed": false, "note": null}), "no usage feed here: nothing to say about it");
    assert!(home.path().join(".claude-account-3").is_dir());
    assert!(std::fs::read_to_string(home.path().join(".zshrc")).unwrap().contains("claude3() { CLAUDE_CONFIG_DIR=\"$HOME/.claude-account-3\" claude \"$@\"; }"));
    assert!(names(&page.ok("state", json!({}))).contains(&("claude3".to_string(), false)));
    let (code, taken) = page.api("account-add", json!({"name": "claude3"}));
    assert_eq!(code, 400);
    assert!(taken["error"].as_str().unwrap().contains("already"), "{taken}");
    let made = page.ok("account-add", json!({"name": "solo", "dir": home.path().join("solo").display().to_string(), "command": false}));
    assert_eq!((made["command"].clone(), made["folder"].clone()), (Value::Null, json!("~/solo")));

    // Log in: Claude's own login in a Terminal window (the tests open nothing); what that window
    // runs logs in to the account's own folder.
    page.ok("account-login", json!({"name": "claude3"}));
    let script = env.home.path().join("run/login-claude3.command");
    let text = std::fs::read_to_string(&script).unwrap();
    assert!(text.contains("accounts login claude3"), "{text}");
    let ran = Command::new("/bin/sh").arg(&script).envs(vars.iter().map(|(k, v)| (k.to_string(), v.to_string()))).output().unwrap();
    assert!(String::from_utf8_lossy(&ran.stdout).contains("claude3: logged in · me@example.com"), "{}", String::from_utf8_lossy(&ran.stdout));
    assert_eq!(std::fs::read_to_string(&logins).unwrap(), format!("{}/.claude-account-3\n", home_dir));
    let (code, _) = page.api("account-login", json!({"name": "nobody"}));
    assert_eq!(code, 400);
}

#[test]
fn codex_auto_approve_through_the_page() {
    let env = Env::new();
    let home = pretend_home();
    let page = Page::start_with(&env, &[("HOME", home.path().to_str().unwrap())]);
    page.ok("account-add", json!({"provider": "codex", "name": "codex2", "command": false}));
    assert_eq!(page.api("account-auto-approve", json!({"name": "main", "on": true})).0, 400);
    assert_eq!(page.api("account-auto-approve", json!({"name": "codex2"})).0, 400);
    for on in [true, false] {
        page.ok("account-auto-approve", json!({"name": "codex2", "on": on}));
        for endpoint in ["state", "accounts-all"] {
            let result = page.ok(endpoint, json!({}));
            let account = result["accounts"].as_array().unwrap().iter().find(|a| a["name"] == "codex2").unwrap();
            assert_eq!(account["auto_approve"], on);
        }
    }
}

/// A file put into a message on the page: its bytes as the whole body, its name in the address.
fn upload(page: &Page, name: &str, bytes: &[u8]) -> (u16, Value) {
    let url = page.url(&format!("/api/upload?name={}", name.replace(' ', "%20")));
    let (status, text) = answer(ureq::post(&url).set("X-Clb-Key", &page.key).send_bytes(bytes));
    (status, serde_json::from_str(&text).unwrap_or(Value::Null))
}

#[test]
fn files_and_pictures_in_a_message_through_the_page() {
    let env = Env::new();
    let page = Page::start(&env);
    let id = page.ok("new", json!({"account": "second", "path": env.work_dir()}))["id"].as_str().unwrap().to_string();
    page.wait_kind(&id, "idle");

    // Kept on the Mac, private, under a safe name; a picture is known by its content.
    const PNG: &[u8] = b"\x89PNG\r\n\x1a\n\0\0\0\rIHDR\0\0\0\x01\0\0\0\x01";
    let (status, shot) = upload(&page, "Screen Shot 1.png", PNG);
    assert_eq!(status, 200, "{shot}");
    assert_eq!(shot["image"], true);
    let shot_token = shot["file"].as_str().unwrap().to_string();
    assert!(shot_token.ends_with("-Screen-Shot-1.png"), "{shot}");
    let files = env.home.path().join("files");
    assert_eq!(std::fs::read(files.join(&shot_token)).unwrap(), PNG);
    assert_eq!(std::fs::metadata(&files).unwrap().permissions().mode() & 0o777, 0o700);
    let (_, notes) = upload(&page, "notes.txt", b"three notes");
    assert_eq!(notes["image"], false);
    let notes_path = notes["path"].as_str().unwrap().to_string();
    assert!(notes_path.starts_with(&files.display().to_string()), "{notes}");
    // Not a picture, whatever its name says.
    assert_eq!(upload(&page, "fake.png", b"not a picture").1["image"], false);
    // Nothing, or no key: refused.
    assert_eq!(upload(&page, "empty.txt", b"").0, 400);
    let (status, _) = answer(ureq::post(&page.url("/api/upload?name=x.txt")).send_bytes(b"x"));
    assert_eq!(status, 401);

    // The message: the picture's path is pasted on its own, so Claude attaches it ([Image #N] in
    // its box); any other file is named by its path.
    let text = "look at [Image #1] and [File #2 notes.txt], then [Image #1] again";
    let marks = json!({"[Image #1]": shot_token, "[File #2 notes.txt]": notes["file"], "[Image #9]": "not-used.png"});
    page.ok("send", json!({"id": id, "text": text, "files": marks}));
    page.wait_result(&id, &format!("echo: look at [Image #1] and {notes_path}, then [Image #2] again"));

    // A mark whose file is not there, or a token that is a path, is refused and nothing is typed.
    for token in ["gone-file.png", "../config.toml", "/etc/passwd"] {
        let (status, value) = page.api("send", json!({"id": id, "text": "see [Image #1]", "files": {"[Image #1]": token}}));
        assert_eq!(status, 400, "{token}: {value}");
        assert!(value["error"].as_str().unwrap().contains("[Image #1]"), "{value}");
    }
    // Plain text is sent as before.
    page.ok("send", json!({"id": id, "text": "only [text]", "files": {}}));
    page.wait_result(&id, "echo: only [text]");
}

#[test]
fn an_api_accounts_spending_and_credit_through_the_page() {
    let env = Env::new();
    let page = Page::start(&env);
    env.ok(&["accounts", "headless", "second", "on"]);
    // No spending yet, no credit said: nothing to count down.
    let state = page.ok("state", json!({}));
    let card = state["accounts"].as_array().unwrap().iter().find(|a| a["name"] == "second").unwrap().clone();
    assert_eq!((card["api"].clone(), card["spent"]["total"].clone(), card["spent"]["left"].clone()), (json!(true), json!(0.0), Value::Null), "{card}");
    assert_eq!(state["accounts"][0]["spent"], Value::Null, "a subscription account has limits, not spending");
    // ⟳ on its card needs no session: it counts what the sessions spent.
    assert_eq!(page.ok("usage-read", json!({"account": "second"}))["spent"]["total"], 0.0);
    page.ok("account-credit", json!({"account": "second", "usd": "$1.00"}));
    // Two turns of a headless session: Claude reports $0.0125 a turn.
    let id = page.ok("new", json!({"account": "second", "path": env.work_dir()}))["id"].as_str().unwrap().to_string();
    page.wait_kind(&id, "idle");
    assert_eq!(page.session(&id)["headless"], true);
    page.ok("send", json!({"id": id, "text": "one"}));
    page.wait_result(&id, "echo: one");
    page.ok("send", json!({"id": id, "text": "two"}));
    page.wait_result(&id, "echo: two");
    let spent = page.ok("usage-read", json!({"account": "second"}))["spent"].clone();
    assert!((spent["total"].as_f64().unwrap() - 0.025).abs() < 1e-9, "{spent}");
    assert!((spent["left"].as_f64().unwrap() - 0.975).abs() < 1e-9, "{spent}");
    assert_eq!((spent["sessions"].clone(), spent["credit"].clone()), (json!(1), json!(1.0)));
    assert!(spent["line"].as_str().unwrap().contains("$0.97 of $1.00 left") || spent["line"].as_str().unwrap().contains("$0.98 of $1.00 left"), "{spent}");
    // A forgotten session still counts.
    page.ok("close", json!({"id": id}));
    page.ok("forget", json!({"id": id}));
    let spent = page.ok("usage-read", json!({"account": "second"}))["spent"].clone();
    assert!((spent["total"].as_f64().unwrap() - 0.025).abs() < 1e-9 && spent["sessions"] == 0, "{spent}");
    // The terminal says the same.
    assert!(env.ok(&["usage", "second"]).contains("spent $0.03"), "{}", env.ok(&["usage", "second"]));
    assert!(env.ok(&["accounts", "credit", "second"]).contains("of $1.00 left"));
    // A bad amount is refused; off forgets the credit.
    for bad in [json!("lots"), json!(-2), json!("-1")] {
        let (status, refused) = page.api("account-credit", json!({"account": "second", "usd": bad}));
        assert!(status == 400 && refused["error"].as_str().unwrap().contains("dollars"), "{refused}");
    }
    assert_eq!(page.api("account-credit", json!({"account": "nobody", "usd": "1"})).0, 400);
    assert_eq!(page.ok("account-credit", json!({"account": "second", "usd": "off"}))["spent"]["credit"], Value::Null);
    use std::os::unix::fs::PermissionsExt;
    assert_eq!(std::fs::metadata(env.home.path().join("credit.json")).unwrap().permissions().mode() & 0o777, 0o600);
}

/// The choices of the dialog on a session's screen, once they are these.
fn wait_choices(page: &Page, id: &str, labels: &[&str]) -> u64 {
    let deadline = Instant::now() + Duration::from_secs(15);
    loop {
        let screen = page.ok("screen", json!({"id": id}));
        let shown: Vec<String> =
            screen["dialog"]["choices"].as_array().map(|c| c.iter().map(|c| c["label"].as_str().unwrap().to_string()).collect()).unwrap_or_default();
        if shown == labels {
            return screen["bind"].as_u64().unwrap();
        }
        assert!(Instant::now() < deadline, "the choices are {shown:?}, expected {labels:?}:\n{}", screen["text"]);
        std::thread::sleep(Duration::from_millis(120));
    }
}

#[test]
fn a_session_moved_to_another_account_through_the_page() {
    let env = Env::new();
    let (one, two) = env.two_accounts();
    let work = env.work_dir();
    let id = env.start_with(&["new", "-a", "one", "-p", &work], &[]);
    env.wait_state(&id, "idle");
    env.ok(&["send", &id, "a step"]);
    env.wait_result(&id, "echo: a step");
    let headless = env.start_with(&["new", "-a", "one", "-p", &work, "--headless"], &[]);
    let page = Page::start(&env);
    assert_eq!(page.session(&id)["movable"], true);
    assert_eq!(page.session(&headless)["movable"], false, "a headless session has no screen for Claude's question");

    // The account is asked for, and one it cannot go to moves nothing.
    assert_eq!(page.api("move", json!({"id": id})).0, 400);
    let (status, same) = page.api("move", json!({"id": id, "account": "one"}));
    assert!(status == 400 && same["error"].as_str().unwrap().contains("is on one already"), "{same}");
    let (status, _) = page.api("move", json!({"id": headless, "account": "two"}));
    assert_eq!(status, 400);
    assert_eq!(page.session(&id)["kind"], "idle");

    let made = page.ok("move", json!({"id": id, "account": "two"}));
    assert_eq!(made["from"], "one");
    assert_eq!(made["account"], "two");
    assert_eq!(made["closed"], true);
    assert_eq!(made["asks"], true);
    let moved = made["id"].as_str().unwrap().to_string();
    assert_eq!(page.session(&moved)["account"], "two");

    // Claude's question is on the page with its own choices, picked like those of any dialog.
    let bind = wait_choices(&page, &moved, &["Exit Claude Code", "Change login", "Copy to you@example.com and continue"]);
    page.ok("choose", json!({"id": moved, "number": 3, "label": "Copy to you@example.com and continue", "bind": bind}));
    let bind = wait_choices(&page, &moved, &["Continue", "Go Back"]);
    page.ok("choose", json!({"id": moved, "number": 1, "label": "Continue", "bind": bind}));
    let deadline = Instant::now() + Duration::from_secs(15);
    while !env.events(&moved).iter().any(|e| e["event"] == "MoveSettled") {
        assert!(Instant::now() < deadline, "the move was never settled");
        page.ok("state", json!({}));
        std::thread::sleep(Duration::from_millis(150));
    }
    let conversation = env.events(&moved).iter().find(|e| e["event"] == "Moved").unwrap()["payload"]["conversation"].as_str().unwrap().to_string();
    assert!(!common::conversation_file(&two, &work, &conversation).exists(), "clb's copy is taken away");
    assert!(common::conversation_file(&one, &work, &conversation).exists(), "the first account keeps its own");
    page.ok("send", json!({"id": moved, "text": "next step"}));
    env.wait_result(&moved, "echo: next step");
}
