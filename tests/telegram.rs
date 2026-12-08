//! The Telegram bot end to end: the real `clb serve`, a fake Telegram server on localhost, and
//! `fake-claude` sessions in a private tmux server. Nothing here talks to Telegram or to Claude.

mod common;

use common::{contains, now, Env, FakeTelegram, CLB, ME};
use serde_json::{json, Value};
use std::io::Read;
use std::process::{Child, Command, Stdio};
use std::time::Duration;

struct Service(Child);

impl Drop for Service {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn serve(env: &Env) -> Service {
    serve_with(env, &[])
}

fn serve_with(env: &Env, vars: &[(&str, &str)]) -> Service {
    let log = std::fs::File::create(env.home.path().join("serve.log")).unwrap();
    let child = Command::new(CLB)
        .arg("serve")
        .env("CLB_HOME", env.home.path())
        .envs(vars.iter().map(|(k, v)| (k.to_string(), v.to_string())))
        .stdin(Stdio::null())
        .stdout(log.try_clone().unwrap())
        .stderr(log)
        .spawn()
        .unwrap();
    Service(child)
}

/// The data of the button with this label under a message.
fn button(message: &Value, label: &str) -> String {
    for row in message["reply_markup"]["inline_keyboard"].as_array().expect("a keyboard") {
        for b in row.as_array().unwrap() {
            if b["text"].as_str().map_or(false, |t| t.starts_with(label)) {
                return b["callback_data"].as_str().unwrap().to_string();
            }
        }
    }
    panic!("no button {label:?} in {}", message["reply_markup"]);
}

#[test]
fn the_whole_bot_flow() {
    let tg = FakeTelegram::start();
    let env = Env::with(tg.port, 3);
    // Something that queued up while the service was down must never be acted on.
    tg.text("/menu");
    let _service = serve(&env);
    let (_, hello) = tg.wait_text(0, "is running on the Mac");
    assert_eq!(hello["chat_id"], ME);
    // The bot shows its overview once when it starts; the old /menu does not add a second one.
    tg.wait_text(0, "Working in:");
    std::thread::sleep(Duration::from_millis(600));
    assert_eq!(tg.calls().iter().filter(|(_, b)| b["text"].as_str().unwrap_or("").contains("Working in:")).count(), 1, "the old /menu was dropped");
    let after_start = tg.calls().len();

    // --- only the paired chat is heard ---
    tg.text_from(999, "private", "/menu", now(), None);
    tg.text_from(ME, "group", "/menu", now(), None);
    tg.press_from(999, "ls||0|", 5);
    tg.text_from(ME, "private", "/menu", now() - 1000, None);
    std::thread::sleep(Duration::from_millis(900));
    let calls = tg.calls();
    assert_eq!(calls.len(), after_start, "strangers, groups and old messages get no answer at all: {calls:?}");

    // --- the menu ---
    let mark = tg.mark();
    tg.text("/menu");
    let (_, menu) = tg.wait_text(mark, "Working in:");
    assert_eq!(menu["parse_mode"], "HTML");
    assert_eq!(button(&menu, "New session"), "n||0|");

    // --- text with no session selected goes nowhere ---
    let mark = tg.mark();
    tg.text("hello nobody");
    tg.wait_text(mark, "Which session?");

    // --- new session: account, folder, start ---
    let mark = tg.mark();
    tg.press("n||0|");
    let (_, accounts) = tg.wait_text(mark, "Which account?");
    let rows = accounts["reply_markup"]["inline_keyboard"].as_array().unwrap();
    assert!(rows[0][0]["text"].as_str().unwrap().starts_with("main — "), "accounts are listed in the config's order");
    assert!(rows[1][0]["text"].as_str().unwrap().starts_with("second — "));
    tg.press(&button(&accounts, "second"));
    let (_, folder) = tg.wait_text(mark, "Which folder?");
    tg.press(&button(&folder, "Type a path"));
    tg.wait_text(mark, "Send the folder");
    let mark = tg.mark();
    tg.text("/definitely/not/a/folder");
    tg.wait_text(mark, "does not exist");
    tg.text(&env.work_dir());
    let (_, confirm) = tg.wait_text(mark, "Start a session under <b>second</b>");

    // Flags that switch the permission prompts off are refused from Telegram.
    tg.press(&button(&confirm, "Add flags"));
    tg.wait_text(mark, "Send the flags");
    let mark = tg.mark();
    tg.text("--dangerously-skip-permissions");
    tg.wait_text(mark, "can only be used from the Mac itself");
    tg.text("--model fable");
    let (_, confirm) = tg.wait_text(mark, "Flags: <code>--model fable</code>");

    let mark = tg.mark();
    tg.press(&button(&confirm, "Start"));
    let (_, started) = tg.wait_text(mark, "Started <b>");
    let sid = button(&started, "Screen").split('|').nth(1).unwrap().to_string();
    assert_eq!(env.started()["config_dir"], "/fake/.claude-account-9");
    assert!(env.started()["args"].as_array().unwrap().contains(&json!("fable")));
    // Its first screen arrives by itself, with the keypad.
    let (_, first) = tg.wait_text(mark, "Its first screen:");
    assert!(first["text"].as_str().unwrap().contains("<pre>"));
    assert!(button(&first, "Enter").starts_with(&format!("k|{sid}|")));
    env.wait_state(&sid, "idle");

    // --- a prompt goes to the focused session, and the result comes back ---
    let mark = tg.mark();
    tg.text("hello from <telegram> & co");
    tg.wait_text(mark, "· sent");
    let (_, done) = tg.wait_text(mark, "· done");
    assert!(done["text"].as_str().unwrap().contains("echo: hello from &lt;telegram&gt; &amp; co"), "{}", done["text"]);

    // --- a slash command is typed as it is, and the screen is shown after it ---
    let mark = tg.mark();
    tg.text("/clear");
    let (_, after) = tg.wait_text(mark, "(cleared)");
    assert!(after["text"].as_str().unwrap().contains("<pre>"));
    assert!(contains(&env.typed(), b"/\x1b[200~clear\x1b[201~\r"));

    // --- a permission prompt arrives with buttons; text is held back while it is open ---
    let mark = tg.mark();
    tg.text("perm");
    let (_, prompt) = tg.wait_text(mark, "Claude asks for permission");
    assert!(prompt["text"].as_str().unwrap().contains("Do you want to proceed?"));
    assert!(prompt["text"].as_str().unwrap().contains("Bash: echo hi"));
    let one = button(&prompt, "1");

    let mark = tg.mark();
    tg.text("typed too early");
    let (_, held) = tg.wait_text(mark, "Not sent:");
    assert!(!contains(&env.typed(), b"typed too early"), "nothing was typed into the dialog");
    assert_eq!(held["reply_markup"]["inline_keyboard"][0][0]["text"], "Send my text anyway");

    // A button from an earlier screen presses nothing.
    let mark = tg.mark();
    let stale = format!("k|{sid}|0|1");
    assert_ne!(stale, one);
    tg.press(&stale);
    let (_, answer) = tg.wait(mark, "out of date", |m, b| m == "answerCallbackQuery" && b["text"].as_str().map_or(false, |t| t.contains("out of date")));
    assert_eq!(answer["callback_query_id"], format!("q{stale}"));
    env.wait_state(&sid, "waiting: permission");

    // A made-up key is not pressed either.
    let mark = tg.mark();
    let bind = one.split('|').nth(2).unwrap();
    tg.press(&format!("k|{sid}|{bind}|C-c"));
    tg.wait(mark, "unknown key", |m, b| m == "answerCallbackQuery" && b["text"] == "unknown key");

    // The real button answers the dialog.
    let mark = tg.mark();
    tg.press(&one);
    tg.wait(mark, "pressed 1", |m, b| m == "answerCallbackQuery" && b["text"] == "pressed 1");
    let (_, allowed) = tg.wait_text(mark, "· done");
    assert!(allowed["text"].as_str().unwrap().contains("permission allowed"));

    // --- a reply to a session's message goes to that session, even without focus ---
    let second = env.start_with(&["new", "-a", "main", "-p", &env.work_dir(), "--name", "other"], &[]);
    env.wait_state(&second, "idle");
    let mark = tg.mark();
    tg.press(&format!("s|{second}|0|"));
    let (i, card) = tg.wait_text(mark, "</b> · idle");
    assert!(card["text"].as_str().unwrap().contains("other"));
    // The card was shown by editing message 1 (the one the button was on); reply to it.
    assert_eq!(tg.calls()[i].0, "editMessageText");
    let mark = tg.mark();
    tg.text_from(ME, "private", "to the other one", now(), Some(1));
    tg.wait_text(mark, "· sent");
    env.wait_result(&second, "echo: to the other one");

    // --- stop a running turn ---
    // Opening a session's card is choosing to work in it: the next message goes there.
    let mark = tg.mark();
    tg.press(&format!("s|{sid}|0|"));
    tg.wait_text(mark, "Messages go here");
    let mark = tg.mark();
    tg.text("slow");
    env.wait_state(&sid, "busy");
    tg.press(&format!("cx|{sid}|0|"));
    tg.wait(mark, "stopped", |m, b| m == "answerCallbackQuery" && b["text"] == "stopped the running turn");
    env.wait_state(&sid, "idle");

    // --- lock: nothing works until `clb unlock` on the Mac ---
    let mark = tg.mark();
    tg.press("lky||0|");
    tg.wait_text(mark, "Locked.");
    assert!(env.home.path().join("locked").exists());
    let mark = tg.mark();
    tg.text("while locked");
    tg.wait_text(mark, "The bot is locked");
    tg.press(&format!("cy|{sid}|0|"));
    tg.wait(mark, "locked answer", |m, b| m == "answerCallbackQuery" && b["text"].as_str().map_or(false, |t| t.contains("Locked")));
    std::thread::sleep(Duration::from_millis(500));
    assert!(!contains(&env.typed(), b"while locked"));
    assert_eq!(env.state(&sid), "idle", "the close button did nothing while locked");
    env.ok(&["unlock"]);

    // --- close from Telegram really ends the process ---
    let pid = env.pane_pid(&sid);
    let mark = tg.mark();
    tg.press(&format!("cl|{sid}|0|"));
    tg.wait_text(mark, "The Claude process on the Mac ends");
    tg.press(&format!("cy|{sid}|0|"));
    tg.wait_text(mark, "is closed");
    assert!(!common::pid_alive(pid));
    assert_eq!(env.state(&sid), "ended");

    // --- a session that ends by itself is reported ---
    let mark = tg.mark();
    env.ok(&["send", &second, "/exit"]);
    tg.wait_text(mark, "has ended");

    // --- the token never reaches the log ---
    let log = std::fs::read_to_string(env.home.path().join("serve.log")).unwrap();
    assert!(!log.contains("TESTTOKEN"), "{log}");
    assert!(log.contains("dropped an update: not the paired chat"), "{log}");
    assert!(log.contains("dropped an update: too old"), "{log}");
}

#[test]
fn serve_refuses_to_start_when_it_is_not_safe() {
    // No chat paired.
    let tg = FakeTelegram::start();
    let env = Env::with(tg.port, 3);
    let config = env.home.path().join("config.toml");
    let text = std::fs::read_to_string(&config).unwrap();
    std::fs::write(&config, text.replace("chat_id = 42", "chat_id = 0")).unwrap();
    let out = env.run(&["serve"]);
    assert!(!out.status.success());
    assert!(String::from_utf8_lossy(&out.stderr).contains("clb pair"));

    // A config other users can read.
    std::fs::write(&config, &text).unwrap();
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(&config, std::fs::Permissions::from_mode(0o644)).unwrap();
    let out = env.run(&["serve"]);
    assert!(!out.status.success());
    assert!(String::from_utf8_lossy(&out.stderr).contains("chmod 600"));

    // No token.
    std::fs::set_permissions(&config, std::fs::Permissions::from_mode(0o600)).unwrap();
    std::fs::write(&config, text.replace("TESTTOKEN-secret", "")).unwrap();
    let out = env.run(&["serve"]);
    assert!(!out.status.success());
    assert!(String::from_utf8_lossy(&out.stderr).contains("BotFather"));
    assert!(tg.calls().is_empty(), "nothing was sent to Telegram");
}

#[test]
fn pairing_takes_only_the_exact_code() {
    let tg = FakeTelegram::start();
    let env = Env::with(tg.port, 3);
    let config = env.home.path().join("config.toml");
    let text = std::fs::read_to_string(&config).unwrap();
    std::fs::write(&config, text.replace("chat_id = 42", "chat_id = 0")).unwrap();

    let mut child = env.command(&["pair"]).stdout(Stdio::piped()).stderr(Stdio::piped()).spawn().unwrap();
    // Read the code clb prints.
    let mut stdout = child.stdout.take().unwrap();
    let mut seen = String::new();
    let mut buf = [0u8; 256];
    let code = loop {
        let n = stdout.read(&mut buf).unwrap();
        assert!(n > 0, "pair ended early: {seen}");
        seen.push_str(&String::from_utf8_lossy(&buf[..n]));
        if let Some(line) = seen.lines().find(|l| l.starts_with("    ") && l.trim().len() == 8) {
            break line.trim().to_string();
        }
    };

    tg.text_from(777, "private", "WRONGCODE", now(), None);
    tg.text_from(555, "group", &code, now(), None);
    std::thread::sleep(Duration::from_millis(400));
    assert!(std::fs::read_to_string(&config).unwrap().contains("chat_id = 0"), "a wrong code or a group pairs nothing");

    tg.text_from(4242, "private", &code, now(), None);
    let status = child.wait().unwrap();
    assert!(status.success());
    assert!(std::fs::read_to_string(&config).unwrap().contains("chat_id = 4242"));
    let (_, paired) = tg.wait_text(0, "Paired.");
    assert_eq!(paired["chat_id"], 4242);
    use std::os::unix::fs::PermissionsExt;
    assert_eq!(std::fs::metadata(&config).unwrap().permissions().mode() & 0o777, 0o600);
}

#[test]
fn saved_folders_and_the_folders_inside_them_in_the_bot() {
    let tg = FakeTelegram::start();
    let env = Env::with(tg.port, 4);
    let work = env.work_dir();
    std::fs::create_dir_all(env.work.path().join("api/v2")).unwrap();
    std::fs::create_dir(env.work.path().join("web")).unwrap();
    std::fs::create_dir(env.work.path().join(".git")).unwrap();
    env.ok(&["folder", "add", "proj", &work]);
    let _service = serve(&env);
    tg.wait_text(0, "is running on the Mac");

    // The saved folder is offered by name, before anything else.
    let mark = tg.mark();
    tg.press("n||0|");
    let (_, accounts) = tg.wait_text(mark, "Which account?");
    tg.press(&button(&accounts, "main"));
    let (_, folder) = tg.wait_text(mark, "Which folder?");
    assert!(folder["text"].as_str().unwrap().contains("Which folder?"));
    let rows = folder["reply_markup"]["inline_keyboard"].as_array().unwrap();
    assert!(rows[0][0]["text"].as_str().unwrap().starts_with("★ proj — "), "{rows:?}");
    assert_eq!(rows[0][0]["callback_data"], "nv||0|0", "the button carries a position, never a path");

    tg.press("nv||0|0");
    let (_, confirm) = tg.wait_text(mark, "Start a session under <b>main</b>");
    assert!(confirm["text"].as_str().unwrap().contains("★ <b>proj</b>"));

    // Go into a folder inside it, back up, and in again.
    let mark = tg.mark();
    tg.press(&button(&confirm, "Folders inside"));
    let (_, inside) = tg.wait_text(mark, "2 folders are inside it.");
    let names: Vec<&str> = inside["reply_markup"]["inline_keyboard"][0].as_array().unwrap().iter().map(|b| b["text"].as_str().unwrap()).collect();
    assert_eq!(names, ["api", "web"], "hidden folders are not listed");
    let mark = tg.mark();
    tg.press(&button(&inside, "api"));
    let (_, api) = tg.wait_text(mark, "1 folder is inside it.");
    assert!(api["text"].as_str().unwrap().contains("/api</code>"));
    let mark = tg.mark();
    tg.press(&button(&api, "Up"));
    let (_, up) = tg.wait_text(mark, "2 folders are inside it.");
    let mark = tg.mark();
    tg.press(&button(&up, "api"));
    let (_, api) = tg.wait_text(mark, "1 folder is inside it.");
    let mark = tg.mark();
    tg.press(&button(&api, "Use this folder"));
    let (_, confirm) = tg.wait_text(mark, "Start a session under <b>main</b>");
    assert!(confirm["text"].as_str().unwrap().contains("/api</code>") && !confirm["text"].as_str().unwrap().contains("★"));
    let mark = tg.mark();
    tg.press(&button(&confirm, "Start"));
    let (_, started) = tg.wait_text(mark, "Started <b>");
    let inner = button(&started, "Screen").split('|').nth(1).unwrap().to_string();
    assert_eq!(env.meta(&inner)["cwd"], format!("{work}/api"));
    assert_eq!(env.meta(&inner)["name"], "api");

    // Started in the saved folder itself, the session carries the saved name.
    let mark = tg.mark();
    tg.press("n||0|");
    let (_, accounts) = tg.wait_text(mark, "Which account?");
    tg.press(&button(&accounts, "second"));
    tg.wait_text(mark, "Which folder?");
    tg.press("nv||0|0");
    let (_, confirm) = tg.wait_text(mark, "Start a session under <b>second</b>");
    let mark = tg.mark();
    tg.press(&button(&confirm, "Start"));
    let (_, started) = tg.wait_text(mark, "Started <b>");
    assert!(started["text"].as_str().unwrap().contains("· proj · second"), "{}", started["text"]);
    let named = button(&started, "Screen").split('|').nth(1).unwrap().to_string();
    assert_eq!(env.meta(&named)["cwd"], work.as_str());

    // A typed name with a folder inside it works as well, and a wrong one is refused.
    let mark = tg.mark();
    tg.press("n||0|");
    let (_, accounts) = tg.wait_text(mark, "Which account?");
    tg.press(&button(&accounts, "main"));
    let (_, folder) = tg.wait_text(mark, "Which folder?");
    tg.press(&button(&folder, "Type a path or a name"));
    tg.wait_text(mark, "a saved name");
    let mark = tg.mark();
    tg.text("proj/nothing-here");
    tg.wait_text(mark, "does not exist");
    tg.text("proj/web");
    let (_, confirm) = tg.wait_text(mark, "Start a session under <b>main</b>");
    assert!(confirm["text"].as_str().unwrap().contains("/web</code>"));

    // A button whose position no longer exists changes nothing: the folder stays the chosen one …
    let mark = tg.mark();
    tg.press("nd||0|99");
    let (_, same) = tg.wait_text(mark, "There are no folders inside it.");
    assert!(same["text"].as_str().unwrap().contains("/web</code>"));
    // … and for a saved folder that is gone, the steps start again instead of guessing.
    let mark = tg.mark();
    tg.press("nv||0|99");
    tg.wait_text(mark, "Which account?");
}

#[test]
fn the_overview_names_resume_model_and_mode_in_the_bot() {
    let tg = FakeTelegram::start();
    let env = Env::with(tg.port, 4);
    let first = env.start();
    let _service = serve(&env);
    tg.wait_text(0, "is running on the Mac");
    let edit = |mark: usize, part: String| tg.wait(mark, &part.clone(), move |m, b| m == "editMessageText" && b["text"].as_str().map_or(false, |t| t.contains(&part))).1;

    // /menu: one narrow row per open session, and a button with each session's id.
    let mark = tg.mark();
    tg.text("/menu");
    let (_, menu) = tg.wait_text(mark, "1 open session");
    let text = menu["text"].as_str().unwrap();
    assert!(text.contains("<pre>") && text.contains(&format!("idle     {first} main")), "{text}");
    assert!(!text.contains("Not updating"), "the overview is live: {text}");
    assert_eq!(menu["reply_markup"]["inline_keyboard"][0][0]["text"], first.as_str());
    assert_eq!(menu["reply_markup"]["inline_keyboard"][0][0]["callback_data"], format!("s|{first}|0|"));
    assert_eq!(button(&menu, "Closed sessions"), "le||0|", "the closed sessions are one tap from the menu");

    // The overview follows what happens, in the same message, without being asked.
    let mark = tg.mark();
    env.ok(&["send", &first, "slow"]);
    let busy = edit(mark, format!("busy     {first} main"));
    let board = busy["message_id"].clone();
    let mark = tg.mark();
    env.ok(&["cancel", &first]);
    assert_eq!(edit(mark, format!("idle     {first} main"))["message_id"], board);
    // A second session appears as a second row, a session waiting for an answer is counted.
    let mark = tg.mark();
    let second = env.start_with(&["new", "-a", "second", "-p", &env.work_dir(), "--name", "other work"], &[]);
    let two = edit(mark, "2 open sessions".to_string());
    assert!(two["text"].as_str().unwrap().contains(&format!("{second} second  other work")), "{}", two["text"]);
    assert_eq!(two["reply_markup"]["inline_keyboard"][0].as_array().unwrap().len(), 2);
    env.wait_state(&second, "idle");
    let mark = tg.mark();
    env.ok(&["send", &second, "perm"]);
    let waiting = edit(mark, "1 waiting for you".to_string());
    assert!(waiting["text"].as_str().unwrap().contains(&format!("waiting  {second} second")));
    env.ok(&["key", &second, "1"]);
    env.wait_state(&second, "idle");

    // Claude names the conversation after a prompt; the overview shows the name.
    let mark = tg.mark();
    env.ok(&["send", &first, "plan the release"]);
    env.wait_name(&first, "plan the release");
    edit(mark, format!("{first} main    plan the release"));

    // The card: name, model and mode; and the ways to change them.
    let mark = tg.mark();
    tg.press(&format!("s|{first}|0|"));
    let (_, card) = tg.wait_text(mark, "Model: claude-opus-5-5 · Mode: auto mode");
    assert!(card["text"].as_str().unwrap().contains("plan the release"), "{}", card["text"]);
    assert_eq!(button(&card, "Rename"), format!("rn|{first}|0|"));
    assert_eq!(button(&card, "Next mode"), format!("md|{first}|0|"));

    // Next mode is Shift+Tab; the card shows the new mode.
    let mark = tg.mark();
    tg.press(&format!("md|{first}|0|"));
    tg.wait(mark, "the mode", |m, b| m == "answerCallbackQuery" && b["text"] == "mode: manual mode");
    tg.wait_text(mark, "Mode: manual mode");

    // Model: Claude's own list arrives as a screen, with a note about what Claude saves.
    let mark = tg.mark();
    tg.press(&format!("ml|{first}|0|"));
    tg.wait_text(mark, "as this account's default");
    let (_, list) = tg.wait_text(mark, "Select model");
    let two_key = button(&list, "2");
    tg.press(&two_key);
    let deadline = std::time::Instant::now() + Duration::from_secs(10);
    while env.ok(&["model", &first]).trim() != "claude-sonnet-5-5" {
        assert!(std::time::Instant::now() < deadline, "the model was not changed");
        std::thread::sleep(Duration::from_millis(150));
    }

    // Rename: the next message is the name, not a prompt.
    let mark = tg.mark();
    tg.press(&format!("rn|{first}|0|"));
    tg.wait_text(mark, "Send the new name");
    let typed_before = env.typed().len();
    tg.text("release plan");
    tg.wait_text(mark, "is now named <b>release plan</b>");
    env.wait_name(&first, "release plan");
    let typed = String::from_utf8_lossy(&env.typed()[typed_before..]).to_string();
    assert!(typed.contains("rename release plan") && !typed.contains("[200~release plan"), "it went to Claude as a rename, not as a prompt: {typed:?}");
    edit(mark, format!("{first} main    release plan"));
    // Cancelling the rename step: the next message is a normal one again.
    let mark = tg.mark();
    tg.press(&format!("rn|{first}|0|"));
    tg.wait_text(mark, "Send the new name");
    tg.press(&format!("s|{first}|0|"));
    tg.wait_text(mark, "release plan");
    tg.press(&format!("f|{first}|0|"));
    tg.wait_text(mark, "Working in <b>");
    let mark = tg.mark();
    tg.text("not a name");
    tg.wait_text(mark, "· sent");
    env.wait_result(&first, "echo: not a name");
    assert_eq!(env.name(&first), "release plan");
    // "-" goes back to the automatic name.
    let mark = tg.mark();
    tg.press(&format!("rn|{first}|0|"));
    tg.wait_text(mark, "Send the new name");
    tg.text("-");
    tg.wait_text(mark, "Back to the automatic name");

    // Closed sessions: one list, with Resume and Forget on each one.
    env.ok(&["close", &first]);
    let mark = tg.mark();
    tg.press("le||0|");
    let (_, closed) = tg.wait_text(mark, "Closed sessions");
    assert!(closed["text"].as_str().unwrap().contains(&format!("<b>{first} · ")) && closed["text"].as_str().unwrap().contains("closed "), "{}", closed["text"]);
    assert_eq!(button(&closed, &format!("Resume {first}")), format!("rs|{first}|0|"));
    assert_eq!(button(&closed, &format!("Result {first}")), format!("s|{first}|0|"));
    assert_eq!(button(&closed, &format!("Forget {first}")), format!("fg|{first}|0|"));
    assert_eq!(button(&closed, "Forget all"), "fa||0|");
    // Its card (the last result) offers the same two.
    tg.press(&format!("s|{first}|0|"));
    let (_, card) = tg.wait_text(mark, "</b> · ended");
    assert_eq!(button(&card, "Resume"), format!("rs|{first}|0|"));
    assert_eq!(button(&card, "Forget"), format!("fg|{first}|0|"));
    let mark = tg.mark();
    tg.press(&format!("rs|{first}|0|"));
    let (_, resumed) = tg.wait_text(mark, "Resumed as <b>");
    let again = button(&resumed, "Screen").split('|').nth(1).unwrap().to_string();
    assert_ne!(again, first);
    env.wait_state(&again, "idle");
    assert!(env.events(&again).iter().any(|e| e["event"] == "SessionStart" && e["payload"]["source"] == "resume"));
    assert_eq!(env.state(&first), "missing");
    assert_eq!(env.name(&again), "release plan");

    // New session with the most recent conversation of the folder instead of a new one.
    let mark = tg.mark();
    tg.press("n||0|");
    let (_, accounts) = tg.wait_text(mark, "Which account?");
    tg.press(&button(&accounts, "main"));
    let (_, folder) = tg.wait_text(mark, "Which folder?");
    tg.press(&button(&folder, "Type a path or a name"));
    tg.wait_text(mark, "a saved name");
    tg.text(&env.work_dir());
    let (_, confirm) = tg.wait_text(mark, "Start a session under <b>main</b>");
    assert_eq!(button(&confirm, "Pick an earlier one"), "nk||0|");
    let mark = tg.mark();
    tg.press(&button(&confirm, "Continue the last one"));
    tg.wait_text(mark, "Started <b>");
    tg.wait_text(mark, "The last conversation, continued.");
    assert!(env.started()["args"].as_array().unwrap().contains(&json!("--continue")));

    // Forgetting one closed session, and then all of them (after a yes).
    env.ok(&["close", &second]);
    env.ok(&["close", &again]);
    let mark = tg.mark();
    tg.press(&format!("fg|{second}|0|"));
    tg.wait(mark, "forgotten", |m, b| m == "answerCallbackQuery" && b["text"] == "forgotten");
    assert_eq!(env.state(&second), "missing");
    assert_eq!(env.state(&again), "ended");
    let mark = tg.mark();
    tg.press("fa||0|");
    let (_, ask) = tg.wait_text(mark, "Forget every closed session?");
    tg.press(&button(&ask, "No"));
    tg.wait_text(mark, "Closed sessions");
    assert_eq!(env.state(&again), "ended", "\"No\" forgets nothing");
    let mark = tg.mark();
    tg.press("fa||0|");
    let (_, ask) = tg.wait_text(mark, "Forget every closed session?");
    tg.press(&button(&ask, "Yes, forget all"));
    tg.wait_text(mark, "There are none.");
    assert_eq!(env.state(&again), "missing");
    // The session that is still running was not touched.
    assert!(env.ok(&["ls"]).contains("idle"));
}

#[test]
fn the_bot_works_with_buttons_alone() {
    let tg = FakeTelegram::start();
    let env = Env::with(tg.port, 4);
    std::fs::create_dir(env.work.path().join("src")).unwrap();
    std::fs::write(env.work.path().join("src/main.rs"), "fn main() {}").unwrap();
    std::fs::write(env.work.path().join("notes.md"), "notes").unwrap();
    let id = env.start();
    let _service = serve(&env);
    let texts = |message: &Value| -> Vec<String> {
        message["reply_markup"]["inline_keyboard"].as_array().unwrap().iter().flat_map(|row| row.as_array().unwrap().iter().map(|b| b["text"].as_str().unwrap().to_string())).collect()
    };

    // When it starts: the command menu (for this chat only), the always-there buttons, the overview.
    let (_, menu) = tg.wait(0, "the command menu", |m, _| m == "setMyCommands");
    assert_eq!(menu["scope"], json!({"type": "chat", "chat_id": ME}));
    let commands: Vec<&str> = menu["commands"].as_array().unwrap().iter().map(|c| c["command"].as_str().unwrap()).collect();
    assert_eq!(commands, ["menu", "sessions", "newsession", "closed", "screen", "stop", "accounts", "guide"]);
    let (_, greeting) = tg.wait_text(0, "is running on the Mac");
    assert_eq!((greeting["reply_markup"]["is_persistent"].clone(), greeting["reply_markup"]["resize_keyboard"].clone()), (json!(true), json!(true)));
    let always: Vec<&str> = greeting["reply_markup"]["keyboard"].as_array().unwrap().iter().flat_map(|row| row.as_array().unwrap().iter().map(|b| b["text"].as_str().unwrap())).collect();
    assert_eq!(always, ["📋 Sessions", "➕ New session", "🖥 Screen", "⏹ Stop", "🗂 Closed", "☰ Menu"]);
    tg.wait_text(0, "1 open session");

    // The buttons at the bottom and the menu's commands open the same views, and are never typed into Claude.
    for (sent, shown) in [
        ("📋 Sessions", "<b>Sessions</b>"),
        ("/sessions", "<b>Sessions</b>"),
        ("🗂 Closed", "<b>Closed sessions</b>"),
        ("/closed", "<b>Closed sessions</b>"),
        ("➕ New session", "Which account?"),
        ("/newsession", "Which account?"),
        ("☰ Menu", "Working in:"),
        ("/accounts", "<b>Accounts</b>"),
        ("/guide", "How to use this bot"),
    ] {
        let mark = tg.mark();
        tg.text(sent);
        tg.wait_text(mark, shown);
    }
    assert!(env.typed().is_empty(), "none of that reached the session: {:?}", String::from_utf8_lossy(&env.typed()));

    // With one session open, a message goes to it without choosing it first; Screen and Stop too.
    let mark = tg.mark();
    tg.text("hello there");
    tg.wait_text(mark, "· sent");
    tg.wait_text(mark, "· done");
    let mark = tg.mark();
    tg.text("🖥 Screen");
    let (_, screen) = tg.wait(mark, "the screen", |m, b| m == "sendMessage" && b["text"].as_str().map_or(false, |t| t.contains("<pre>") && t.contains("echo: hello there")));
    assert_eq!(texts(&screen), ["↑", "↓", "Enter", "Esc", "More keys", "Refresh", "Session"], "few keys when no dialog is open");
    tg.press(&button(&screen, "More keys"));
    let (_, more) = tg.wait(mark, "every key", |m, b| m == "editMessageText" && b["reply_markup"].to_string().contains("PgDn"));
    assert!(texts(&more).contains(&"Fewer keys".to_string()) && texts(&more).contains(&"⇧Tab".to_string()) && texts(&more).contains(&"9".to_string()));
    env.ok(&["send", &id, "slow"]);
    env.wait_state(&id, "busy");
    let mark = tg.mark();
    tg.text("⏹ Stop");
    tg.wait_text(mark, "stopped the running turn");
    env.wait_state(&id, "idle");

    // A question: one button per choice, in Claude's words. It is announced once.
    let mark = tg.mark();
    tg.text("ask");
    let (_, question) = tg.wait_text(mark, "Claude asks a question");
    assert_eq!(&texts(&question)[..4], ["1. Red", "2. Blue", "3. Type something.", "4. Chat about this"]);
    assert!(question["text"].as_str().unwrap().contains("or send your own answer"));
    std::thread::sleep(Duration::from_millis(1500));
    assert!(!tg.calls()[mark..].iter().any(|(_, b)| b["text"].as_str().unwrap_or("").contains("Claude asks for permission")), "a question is not also announced as a permission prompt");
    // A plain message is the user's own answer: it goes into "Type something.".
    let mark = tg.mark();
    tg.text("make it purple, بنفش");
    tg.wait_text(mark, "sent as your own answer");
    env.wait_result(&id, "you answered: make it purple, بنفش");
    // Or a choice, by its button.
    let mark = tg.mark();
    tg.text("ask");
    let (_, question) = tg.wait_text(mark, "Claude asks a question");
    tg.press(&button(&question, "2. Blue"));
    env.wait_result(&id, "you picked Blue");

    // A permission prompt has its choices as buttons too, but no place for text.
    let mark = tg.mark();
    tg.text("perm");
    let (_, prompt) = tg.wait_text(mark, "Claude asks for permission");
    assert_eq!(&texts(&prompt)[..2], ["1. Yes", "2. No"]);
    assert!(prompt["text"].as_str().unwrap().contains("Tap a choice."));
    let mark = tg.mark();
    tg.text("too early");
    tg.wait_text(mark, "Not sent:");
    assert!(!contains(&env.typed(), b"too early"));
    tg.press(&button(&prompt, "1. Yes"));
    env.wait_result(&id, "permission allowed");
    env.wait_state(&id, "idle");

    // / Commands: Claude's own suggestions; a few letters search; a tap runs one.
    let mark = tg.mark();
    tg.press(&format!("hc|{id}|0|"));
    let (_, list) = tg.wait_text(mark, "what Claude suggests for <code>/</code>");
    let shown = texts(&list);
    assert!(shown[0].starts_with("/clear — Clear conversation history"), "{shown:?}");
    assert_eq!(shown.len(), 7, "the five the CLI shows first, More…, and the way back: {shown:?}");
    assert!(shown[2].starts_with("/mobile — Show QR code to download the Claude mobile app"), "a description on two rows is put together: {shown:?}");
    // More…: further down Claude's list, which it scrolls with ↓.
    let mark = tg.mark();
    tg.press(&button(&list, "More…"));
    let (_, longer) = tg.wait(mark, "the longer list", |m, b| m == "editMessageText" && b["reply_markup"].to_string().contains("/usage"));
    let shown = texts(&longer);
    let names: Vec<&str> = shown.iter().filter_map(|t| t.split(" — ").next()).filter(|t| t.starts_with('/')).collect();
    assert_eq!(names, ["/clear", "/compact", "/mobile", "/model", "/morning", "/rename", "/usage"]);
    assert!(!shown.contains(&"More…".to_string()), "the whole list is shown now");
    let mark = tg.mark();
    tg.text("mo");
    let (_, list) = tg.wait_text(mark, "what Claude suggests for <code>/mo</code>");
    let shown = texts(&list);
    assert!(shown[0].starts_with("/mobile — ") && shown[1].starts_with("/model — ") && shown[2].starts_with("/morning — "), "{shown:?}");
    // Asking for hints leaves nothing behind in the session's input box.
    let mark = tg.mark();
    tg.press(&button(&list, "/model"));
    let (_, picker) = tg.wait_text(mark, "Select model");
    assert_eq!(&texts(&picker)[..2], ["1. Default (recommended)", "2. Sonnet"], "Claude's own list of models has its choices as buttons too");
    tg.press(&button(&picker, "2. Sonnet"));
    let deadline = std::time::Instant::now() + Duration::from_secs(10);
    while env.ok(&["model", &id]).trim() != "claude-sonnet-5-5" {
        assert!(std::time::Instant::now() < deadline, "the model was not changed");
        std::thread::sleep(Duration::from_millis(150));
    }

    // @ Files: a folder is looked into, a file goes in front of the next message (once).
    let mark = tg.mark();
    tg.press(&format!("hf|{id}|0|"));
    let (_, files) = tg.wait_text(mark, "what Claude suggests for <code>@</code>");
    assert_eq!(&texts(&files)[..2], ["@notes.md", "@src/"]);
    let mark = tg.mark();
    tg.press(&button(&files, "@src/"));
    let (_, inside) = tg.wait_text(mark, "what Claude suggests for <code>@src/</code>");
    assert_eq!(texts(&inside)[0], "@src/main.rs");
    let mark = tg.mark();
    tg.press(&button(&inside, "@src/main.rs"));
    tg.wait_text(mark, "<code>@src/main.rs</code> goes in front of your next message");
    let mark = tg.mark();
    tg.text("explain this file");
    tg.wait_text(mark, "· sent");
    env.wait_result(&id, "echo: @src/main.rs explain this file");
    tg.text("and again");
    env.wait_result(&id, "echo: and again");
    // Searching files by letters, and leaving the list without choosing.
    let mark = tg.mark();
    tg.press(&format!("hf|{id}|0|"));
    tg.wait_text(mark, "what Claude suggests for <code>@</code>");
    tg.text("no");
    let (_, found) = tg.wait_text(mark, "what Claude suggests for <code>@no</code>");
    assert_eq!(texts(&found)[0], "@notes.md");
    // A whole sentence is not a search: it is typed into Claude, and the search step is over.
    let mark = tg.mark();
    tg.text("this is a sentence, not a search");
    tg.wait_text(mark, "· sent");
    env.wait_result(&id, "echo: this is a sentence, not a search");
    tg.text("no");
    env.wait_result(&id, "echo: no");
    let mark = tg.mark();
    tg.press(&format!("hf|{id}|0|"));
    let (_, found) = tg.wait_text(mark, "what Claude suggests for <code>@</code>");
    tg.press(&button(&found, "Back to the session"));
    tg.wait_text(mark, "Messages go here");
    let mark = tg.mark();
    tg.press("gd||0|");
    tg.wait_text(mark, "How to use this bot");
    let mark = tg.mark();
    tg.text("a normal message again");
    tg.wait_text(mark, "· sent");
    env.wait_result(&id, "echo: a normal message again");

    // No hints while a dialog is open: asking would type into the dialog.
    env.ok(&["send", &id, "perm"]);
    env.wait_state(&id, "waiting: permission");
    let typed = env.typed().len();
    let mark = tg.mark();
    tg.press(&format!("hc|{id}|0|"));
    tg.wait_text(mark, "no hints: a dialog is open");
    assert_eq!(env.typed().len(), typed);
}

#[test]
fn a_dialog_without_numbers_in_the_bot() {
    let tg = FakeTelegram::start();
    let env = Env::with(tg.port, 3);
    // A new folder: the CLI asks whether it is trusted. Its choices have no numbers, and the
    // cursor starts on "No, exit".
    let trust = env.start_with(&["new", "-a", "main", "-p", &env.work_dir(), "-n", "newfolder"], &[("FAKE_CLAUDE_TRUST", "plain")]);
    let _service = serve(&env);
    tg.wait_text(0, "is running on the Mac");
    let texts = |message: &Value| -> Vec<String> {
        message["reply_markup"]["inline_keyboard"].as_array().unwrap().iter().flat_map(|row| row.as_array().unwrap().iter().map(|b| b["text"].as_str().unwrap().to_string())).collect()
    };
    let mark = tg.mark();
    tg.press(&format!("sc|{trust}|0|"));
    let (_, asked) = tg.wait_text(mark, "Quick safety check");
    assert_eq!(&texts(&asked)[..2], ["No, exit", "Yes, I trust this folder"]);
    assert!(asked["text"].as_str().unwrap().contains("Tap a choice."));
    // A message is not typed into it, and no hints are asked for.
    let mark = tg.mark();
    tg.text("hello");
    tg.wait_text(mark, "Not sent:");
    // A button made for another choice picks nothing.
    let yes = button(&asked, "Yes, I trust this folder");
    let mark = tg.mark();
    tg.press(&format!("{}.0000", yes.rsplit_once('.').unwrap().0));
    tg.wait_text(mark, "the dialog changed since that button was shown");
    assert!(env.typed().is_empty(), "nothing was pressed: {:?}", String::from_utf8_lossy(&env.typed()));
    assert_eq!(env.state(&trust), "starting");
    // The real button: the cursor is moved to the choice, then Enter.
    tg.press(&yes);
    env.wait_state(&trust, "idle");
    assert_eq!(env.typed(), b"\x1b[B\r");
    assert!(env.events(&trust).iter().any(|e| e["event"] == "Choose" && e["payload"]["label"] == "Yes, I trust this folder" && e["payload"]["origin"] == "telegram"));
}

#[test]
fn a_command_or_a_file_is_completed_inside_the_message() {
    let tg = FakeTelegram::start();
    let env = Env::with(tg.port, 3);
    std::fs::create_dir(env.work.path().join("src")).unwrap();
    std::fs::write(env.work.path().join("src/main.rs"), "fn main() {}").unwrap();
    std::fs::create_dir(env.work.path().join("docs")).unwrap();
    std::fs::write(env.work.path().join("docs/guide.md"), "guide").unwrap();
    std::fs::write(env.work.path().join("notes.md"), "notes").unwrap();
    let id = env.start();
    let _service = serve(&env);
    tg.wait_text(0, "is running on the Mac");
    let texts = |message: &Value| -> Vec<String> {
        message["reply_markup"]["inline_keyboard"].as_array().unwrap().iter().flat_map(|row| row.as_array().unwrap().iter().map(|b| b["text"].as_str().unwrap().to_string())).collect()
    };
    let held_back = |from: usize| tg.calls()[from..].iter().any(|(_, b)| b["text"].as_str().unwrap_or("").contains("not sent yet"));

    // A file that exists goes straight through, wherever it is in the text.
    let mark = tg.mark();
    tg.text("explain @src/main.rs to me");
    env.wait_result(&id, "echo: explain @src/main.rs to me");
    assert!(!held_back(mark));

    // Not complete: the message waits, and Claude's own suggestions for that word are buttons.
    let mark = tg.mark();
    tg.text("look at @no and fix it");
    let (_, held) = tg.wait_text(mark, "not sent yet");
    assert_eq!(texts(&held), ["@notes.md", "Send as written", "Do not send"]);
    let said = held["text"].as_str().unwrap();
    assert!(said.contains("for <code>@no</code>") && said.contains("<code>look at @no and fix it</code>"), "{said}");
    assert_eq!(env.last_result(&id), "echo: explain @src/main.rs to me", "nothing was sent to Claude yet");
    // Tapping one puts it into the text, in place of the word, and the text is sent.
    tg.press(&button(&held, "@notes.md"));
    env.wait_result(&id, "echo: look at @notes.md and fix it");
    tg.wait(mark, "the message shows the text that was sent", |m, b| m == "editMessageText" && b["text"].as_str().unwrap_or("").contains("<code>look at @notes.md and fix it</code>"));

    // A folder shows what is inside it next.
    let mark = tg.mark();
    tg.text("what is in @s");
    let (_, held) = tg.wait_text(mark, "not sent yet");
    assert_eq!(texts(&held)[0], "@src/");
    tg.press(&button(&held, "@src/"));
    let (_, inside) = tg.wait(mark, "what is inside the folder", |m, b| m == "editMessageText" && b["text"].as_str().unwrap_or("").contains("for <code>@src/</code>"));
    assert_eq!(texts(&inside), ["@src/main.rs", "Send as written", "Do not send"]);
    assert!(inside["text"].as_str().unwrap().contains("<code>what is in @src/</code>"));
    tg.press(&button(&inside, "@src/main.rs"));
    env.wait_result(&id, "echo: what is in @src/main.rs");
    // … and "Send as written" there takes the folder itself.
    let mark = tg.mark();
    tg.text("list @s");
    let (_, held) = tg.wait_text(mark, "not sent yet");
    tg.press(&button(&held, "@src/"));
    let (_, inside) = tg.wait(mark, "what is inside the folder", |m, b| m == "editMessageText" && b["text"].as_str().unwrap_or("").contains("for <code>@src/</code>"));
    tg.press(&button(&inside, "Send as written"));
    env.wait_result(&id, "echo: list @src/");

    // Two open words are completed one after the other.
    let mark = tg.mark();
    tg.text("compare @no with @do");
    let (_, first) = tg.wait_text(mark, "for <code>@no</code>");
    tg.press(&button(&first, "@notes.md"));
    let (_, second) = tg.wait(mark, "the second word", |m, b| m == "editMessageText" && b["text"].as_str().unwrap_or("").contains("for <code>@do</code>"));
    assert!(second["text"].as_str().unwrap().contains("<code>compare @notes.md with @do</code>"));
    tg.press(&button(&second, "@docs/"));
    let (_, inside) = tg.wait(mark, "inside docs", |m, b| m == "editMessageText" && b["text"].as_str().unwrap_or("").contains("for <code>@docs/</code>"));
    tg.press(&button(&inside, "@docs/guide.md"));
    env.wait_result(&id, "echo: compare @notes.md with @docs/guide.md");

    // A command that is not complete, as the first word of a message.
    let mark = tg.mark();
    tg.text("/comp");
    let (_, held) = tg.wait_text(mark, "Commands for <code>/comp</code>");
    assert!(texts(&held)[0].starts_with("/compact — Clear conversation history"), "{:?}", texts(&held));
    tg.press(&button(&held, "/compact"));
    env.wait_result(&id, "echo: /compact");
    // A command Claude knows goes straight through, with what follows it.
    let mark = tg.mark();
    tg.text("/compact now");
    env.wait_result(&id, "echo: /compact now");
    assert!(!held_back(mark));
    // "Do not send", and "Send as written".
    let mark = tg.mark();
    tg.text("/mo");
    let (_, held) = tg.wait_text(mark, "not sent yet");
    assert_eq!(texts(&held).iter().filter(|t| t.starts_with('/')).count(), 3);
    tg.press(&button(&held, "Do not send"));
    tg.wait(mark, "not sent", |m, b| m == "editMessageText" && b["text"].as_str().unwrap_or("").contains("· not sent."));
    assert_eq!(env.last_result(&id), "echo: /compact now");
    // Its buttons are over now.
    let mark = tg.mark();
    tg.press(&button(&held, "Send as written"));
    tg.wait(mark, "an old button", |m, b| m == "editMessageText" && b["text"].as_str().unwrap_or("").contains("no longer waiting"));
    assert_eq!(env.last_result(&id), "echo: /compact now");
    let mark = tg.mark();
    tg.text("/mo");
    let (_, held) = tg.wait_text(mark, "not sent yet");
    tg.press(&button(&held, "Send as written"));
    env.wait_result(&id, "echo: /mo");

    // A word Claude suggests nothing for is just text; a slash further on in a text is not a command;
    // and `//x` is typed as it is.
    let mark = tg.mark();
    tg.text("mail it to @zzz please");
    env.wait_result(&id, "echo: mail it to @zzz please");
    tg.text("the file is in /mo or /us");
    env.wait_result(&id, "echo: the file is in /mo or /us");
    tg.text("//mo");
    env.wait_result(&id, "echo: /mo");
    assert!(!held_back(mark));

    // While a dialog is open nothing can be asked: the message is held back where every message is.
    env.ok(&["send", &id, "perm"]);
    env.wait_state(&id, "waiting: permission");
    let mark = tg.mark();
    tg.text("look at @no");
    tg.wait_text(mark, "Not sent:");
    assert!(!held_back(mark));
}

#[test]
fn live_state_send_now_tables_earlier_lines_and_the_suggestion_in_the_bot() {
    let tg = FakeTelegram::start();
    let env = Env::with(tg.port, 3);
    let id = env.start();
    let _service = serve(&env);
    tg.wait_text(0, "is running on the Mac");
    let texts = |message: &Value| -> Vec<String> {
        message["reply_markup"]["inline_keyboard"].as_array().unwrap().iter().flat_map(|row| row.as_array().unwrap().iter().map(|b| b["text"].as_str().unwrap().to_string())).collect()
    };

    // After a prompt: one message that shows what the session is doing, kept up to date.
    let mark = tg.mark();
    tg.text("slow");
    let (_, sent) = tg.wait_text(mark, "· sent");
    assert_eq!(texts(&sent), ["Stop turn", "Screen"]);
    let (_, live) = tg.wait(mark, "the live state", |m, b| m == "editMessageText" && b["text"].as_str().map_or(false, |t| t.contains("· sent · working 0:") && t.contains("<pre>")));
    let shown = live["text"].as_str().unwrap();
    assert!(shown.contains("⏺ Bash(sleep 600)") && shown.contains("working… (esc to interrupt)"), "what Claude is doing: {shown}");
    assert!(shown.contains("  ⎿  Running…"), "{shown}");
    assert!(texts(&live).contains(&"Stop turn".to_string()));

    // A message sent meanwhile is queued; "Send it now" makes Claude take it right away.
    let mark = tg.mark();
    tg.text("do this instead");
    let (_, queued) = tg.wait_text(mark, "queued: Claude is busy");
    assert_eq!(texts(&queued), ["Send it now", "Stop turn", "Screen"]);
    let before = env.typed().len();
    tg.press(&button(&queued, "Send it now"));
    env.wait_result(&id, "echo: do this instead");
    assert!(contains(&env.typed()[before..], b"\x18\x13"), "Ctrl+X Ctrl+S");
    // When the work is over the live message says so, once.
    let (_, over) = tg.wait(mark, "the end of the live state", |m, b| m == "editMessageText" && b["text"].as_str().map_or(false, |t| t.contains("finished after 0:")));
    assert_eq!(texts(&over), ["Screen", "Session"]);

    // A result with a table: a rich message, in which Telegram draws the table.
    let mark = tg.mark();
    tg.text("table");
    let (_, rich) = tg.wait(mark, "a rich message", |m, _| m == "sendRichMessage");
    let markdown = rich["rich_message"]["markdown"].as_str().unwrap();
    assert!(markdown.contains("· done\n\nTwo fruits:\n\n| Fruit | Colour |\n|-------|:------:|\n| Apple | **Red** |"), "{markdown}");
    assert_eq!(rich["chat_id"], ME);
    assert_eq!(texts(&rich), ["Screen", "Session"]);
    assert!(!tg.calls()[mark..].iter().any(|(m, b)| m == "sendMessage" && b["text"].as_str().unwrap_or("").contains("· done")), "not sent a second time as text");
    // "Full result" too.
    let mark = tg.mark();
    tg.press(&format!("fr|{id}|0|"));
    let (_, full) = tg.wait(mark, "the full result as a rich message", |m, _| m == "sendRichMessage");
    assert!(full["rich_message"]["markdown"].as_str().unwrap().contains("| Plum | `Purple` |"));
    // An API server that does not know rich messages: the table is drawn with fixed-width text.
    tg.refuse_rich(true);
    let mark = tg.mark();
    tg.text("table");
    let (_, plain) = tg.wait_text(mark, "· done");
    assert!(plain["text"].as_str().unwrap().contains("<pre>Fruit │ Colour\n──────┼───────\nApple │ Red\nPlum  │ Purple</pre>"), "{}", plain["text"]);
    assert_eq!(plain["parse_mode"], "HTML");
    // … and it is not asked again.
    let mark = tg.mark();
    tg.text("table");
    tg.wait_text(mark, "· done");
    assert!(!tg.calls()[mark..].iter().any(|(m, _)| m.starts_with("sendRichMessage")));
    tg.refuse_rich(false);

    // Earlier lines: the screen message pages through what the terminal kept, and is never cut.
    tg.text("lines");
    env.wait_result(&id, "printed 120 lines");
    let mark = tg.mark();
    tg.press(&format!("sc|{id}|0|"));
    let (_, screen) = tg.wait(mark, "the screen", |m, b| m == "sendMessage" && b["text"].as_str().map_or(false, |t| t.contains("<pre>") && t.contains("line 120")));
    assert!(texts(&screen).contains(&"↑ Earlier".to_string()) && !texts(&screen).contains(&"↓ Later".to_string()));
    tg.press(&button(&screen, "↑ Earlier"));
    let (_, earlier) = tg.wait(mark, "a page of earlier lines", |m, b| m == "editMessageText" && b["text"].as_str().map_or(false, |t| t.contains("earlier lines up")));
    let page = earlier["text"].as_str().unwrap();
    assert!(page.contains("· 30 of ") && !page.contains("line 120"), "{page}");
    assert!(texts(&earlier).contains(&"↓ Later".to_string()) && texts(&earlier).contains(&"Latest".to_string()));
    tg.press(&button(&earlier, "Latest"));
    tg.wait(mark, "back at the latest", |m, b| m == "editMessageText" && b["text"].as_str().map_or(false, |t| t.contains("line 120") && !t.contains("earlier lines up")));

    // Claude's suggested next prompt, some seconds after a turn: one button sends it, one copies it.
    let mark = tg.mark();
    tg.text("suggest");
    env.wait_result(&id, "I made the change.");
    let (_, offer) = tg.wait(mark, "the suggestion", |m, b| m == "sendMessage" && b["text"].as_str().map_or(false, |t| t.contains("Claude suggests:")));
    assert!(offer["text"].as_str().unwrap().contains("<code>run the tests</code>"));
    let buttons = offer["reply_markup"]["inline_keyboard"][0].as_array().unwrap();
    assert_eq!(buttons[0]["text"], "▶ Send it");
    assert_eq!(buttons[1]["copy_text"], json!({"text": "run the tests"}));
    tg.press(&button(&offer, "▶ Send it"));
    env.wait_result(&id, "echo: run the tests");
    // It is offered once.
    std::thread::sleep(Duration::from_millis(1500));
    assert_eq!(tg.calls()[mark..].iter().filter(|(_, b)| b["text"].as_str().unwrap_or("").contains("Claude suggests:")).count(), 1);
}

#[test]
fn a_shell_that_keeps_running_in_the_bot() {
    let tg = FakeTelegram::start();
    let env = Env::with(tg.port, 3);
    let id = env.start();
    let _service = serve(&env);
    tg.wait_text(0, "is running on the Mac");
    // The turn ends (its result arrives), but the shell it started keeps running.
    let mark = tg.mark();
    tg.text("bg");
    tg.wait_text(mark, "· sent");
    tg.wait_text(mark, "started it in the background");
    // The live message does not say "finished": it says what the session waits for.
    let (_, live) = tg.wait(mark, "the live state", |m, b| m == "editMessageText" && b["text"].as_str().map_or(false, |t| t.contains("· sent · waiting for shell response 0:")));
    assert!(!live["text"].as_str().unwrap().contains("finished after"));
    env.wait_state(&id, "waiting for shell response");
    // The overview's row and the session's card say so too.
    let mark = tg.mark();
    tg.text("/menu");
    let (_, menu) = tg.wait_text(mark, "Working in:");
    assert!(menu["text"].as_str().unwrap().contains(&format!("shell    {id}")), "{}", menu["text"]);
    let mark = tg.mark();
    tg.press(&format!("s|{id}|0|"));
    tg.wait_text(mark, "waiting for shell response");
}

#[test]
fn workspaces_in_the_bot() {
    let tg = FakeTelegram::start();
    let env = Env::with(tg.port, 4);
    let api = env.work.path().join("api");
    std::fs::create_dir(&api).unwrap();
    let api = std::fs::canonicalize(&api).unwrap().display().to_string();
    let first = env.start();
    let second = env.start();
    let third = env.start_with(&["new", "-a", "main", "-p", &api], &[]);
    env.wait_state(&third, "idle");
    env.ok(&["folder", "add", "shop", &env.work_dir()]);
    let _service = serve(&env);
    tg.wait_text(0, "is running on the Mac");
    let texts = |message: &Value| -> Vec<String> {
        message["reply_markup"]["inline_keyboard"].as_array().unwrap().iter().flat_map(|row| row.as_array().unwrap().iter().map(|b| b["text"].as_str().unwrap().to_string())).collect()
    };

    // Sessions in two folders: the menu can shift between the workspaces.
    let mark = tg.mark();
    tg.text("/menu");
    let (_, menu) = tg.wait_text(mark, "3 open sessions");
    let shown = texts(&menu);
    assert!(shown.contains(&"◀".to_string()) && shown.contains(&"All workspaces".to_string()) && shown.contains(&"▶".to_string()), "{shown:?}");
    // With three sessions open, a message has no place to go.
    let mark = tg.mark();
    tg.text("hello nobody");
    tg.wait_text(mark, "Which session?");

    // ▶: the first workspace (by name). It has one session, so a message goes there without choosing it.
    let mark = tg.mark();
    tg.press(&button(&menu, "▶"));
    let (_, other) = tg.wait(mark, "the first workspace", |m, b| m == "editMessageText" && b["text"].as_str().map_or(false, |t| t.contains("<b>api</b> · 1 open session")));
    assert!(other["text"].as_str().unwrap().contains(&third) && !other["text"].as_str().unwrap().contains(&first));
    assert!(texts(&other).contains(&"▣ api".to_string()));
    tg.text("hello api");
    env.wait_result(&third, "echo: hello api");
    // The session list is this workspace's too.
    let mark = tg.mark();
    tg.text("/sessions");
    let (_, list) = tg.wait_text(mark, "<b>Sessions</b> · api");
    assert_eq!(texts(&list).iter().filter(|t| t.contains(" · ")).count(), 1, "{:?}", texts(&list));
    // A new session starts in this workspace's folder with one tap.
    let mark = tg.mark();
    tg.text("/newsession");
    let (_, accounts) = tg.wait_text(mark, "Which account?");
    tg.press(&button(&accounts, "main"));
    let (_, folders) = tg.wait_text(mark, "Which folder?");
    assert_eq!(texts(&folders)[0], "▣ api · this workspace");
    tg.press(&button(&folders, "▣ api"));
    let (_, confirm) = tg.wait_text(mark, "Start a session under");
    assert!(confirm["text"].as_str().unwrap().contains("api</code>"), "{}", confirm["text"]);
    tg.press(&button(&confirm, "Cancel"));

    // ▶ again: the second one. Its sessions only.
    let mark = tg.mark();
    tg.text("/menu");
    let (_, menu) = tg.wait_text(mark, "<b>api</b> · 1 open session");
    tg.press(&button(&menu, "▶"));
    let (_, shop) = tg.wait(mark, "the second workspace", |m, b| m == "editMessageText" && b["text"].as_str().map_or(false, |t| t.contains("<b>shop</b> · 2 open sessions")));
    let text = shop["text"].as_str().unwrap();
    assert!(text.contains(&first) && text.contains(&second) && !text.contains(&third), "{text}");
    // The list of workspaces, and back to all sessions.
    tg.press(&button(&shop, "▣ shop"));
    let (_, spaces) = tg.wait_text(mark, "<b>Workspaces</b>");
    assert_eq!(&texts(&spaces)[..3], ["api · 1 open", "✓ shop · 2 open", "All sessions"]);
    tg.press(&button(&spaces, "All sessions"));
    tg.wait(mark, "all sessions again", |m, b| m == "editMessageText" && b["text"].as_str().map_or(false, |t| t.contains("<b>clb</b> · 3 open sessions")));
    // ◀ from "all" goes to the last workspace.
    let mark = tg.mark();
    tg.text("/menu");
    let (_, menu) = tg.wait_text(mark, "3 open sessions");
    tg.press(&button(&menu, "◀"));
    tg.wait(mark, "the last workspace", |m, b| m == "editMessageText" && b["text"].as_str().map_or(false, |t| t.contains("<b>shop</b> · 2 open sessions")));
}

#[test]
fn every_account_in_the_bot() {
    let tg = FakeTelegram::start();
    let env = Env::with(tg.port, 4);
    // A pretend home folder: the default account, and a logged-out ~/.claude-account-2 with its command.
    let home = tempfile::tempdir().unwrap();
    std::fs::create_dir(home.path().join(".claude")).unwrap();
    std::fs::create_dir(home.path().join(".claude-account-2")).unwrap();
    std::fs::write(home.path().join(".claude-account-2/logged-out"), "").unwrap();
    std::fs::write(home.path().join(".zshrc"), "claude2() {\n  CLAUDE_CONFIG_DIR=\"$HOME/.claude-account-2\" claude \"$@\"\n}\n").unwrap();
    let home_dir = home.path().display().to_string();
    // Nothing is really opened by the tests: no Terminal window.
    let _service = serve_with(&env, &[("HOME", &home_dir), ("SHELL", "/bin/zsh"), ("ZDOTDIR", ""), ("FAKE_CLAUDE_EMAIL", "me@example.com"), ("CLB_OPEN", "/usr/bin/true")]);
    tg.wait_text(0, "is running on the Mac");
    let config = || std::fs::read_to_string(env.home.path().join("config.toml")).unwrap();
    let labels = |message: &Value| -> Vec<String> {
        message["reply_markup"]["inline_keyboard"].as_array().unwrap().iter().flat_map(|row| row.as_array().unwrap().iter().map(|b| b["text"].as_str().unwrap().to_string())).collect()
    };

    // Accounts, then every account on the Mac: shown or hidden, its command, folder and login.
    let mark = tg.mark();
    tg.text("/accounts");
    let (_, accounts) = tg.wait_text(mark, "<b>Accounts</b>");
    tg.press(&button(&accounts, "All accounts"));
    let (_, all) = tg.wait_text(mark, "Claude accounts on the Mac");
    let text = all["text"].as_str().unwrap();
    assert!(text.contains("✅ <b>main</b> · <code>claude</code> · <code>~/.claude</code>") && text.contains("logged in · me@example.com · Max 20x"), "{text}");
    assert!(text.contains("⬜ <b>claude2</b> · <code>claude2</code> · <code>~/.claude-account-2</code>") && text.contains("not logged in"), "{text}");
    assert!(labels(&all).iter().any(|l| l == "🔑 Log in claude2 on the Mac"), "{:?}", labels(&all));

    // A tap shows claude2 in clb (it is added to the config) and hides `second`.
    let mark = tg.mark();
    tg.press(&button(&all, "⬜ claude2"));
    let (_, all) = tg.wait_text(mark, "<b>claude2</b> is shown in clb.");
    assert!(all["text"].as_str().unwrap().contains("✅ <b>claude2</b>"));
    assert!(config().contains("name = \"claude2\""));
    let mark = tg.mark();
    tg.press(&button(&all, "✅ second"));
    tg.wait_text(mark, "<b>second</b> is hidden in clb.");
    assert!(config().contains("hidden = true"));
    // A new session is not offered under a hidden account.
    let mark = tg.mark();
    tg.text("/newsession");
    let (_, pick) = tg.wait_text(mark, "Which account?");
    let offered: Vec<String> = labels(&pick).into_iter().filter(|l| l.contains(" — ")).map(|l| l.split(" — ").next().unwrap().to_string()).collect();
    assert_eq!(offered, ["main", "claude2"]);
    // A change made on the Mac reaches the bot by itself.
    assert!(env.command(&["accounts", "show", "second"]).env("HOME", &home_dir).output().unwrap().status.success());
    let mark = tg.mark();
    tg.text("/newsession");
    let (_, pick) = tg.wait_text(mark, "Which account?");
    assert!(labels(&pick).iter().any(|l| l.starts_with("second — ")), "{:?}", labels(&pick));

    // A new account under the next free name.
    let mark = tg.mark();
    tg.text("/accounts");
    let (_, accounts) = tg.wait_text(mark, "<b>Accounts</b>");
    tg.press(&button(&accounts, "New account"));
    let (_, ask) = tg.wait_text(mark, "<b>New account</b> · <b>claude3</b>");
    assert!(ask["text"].as_str().unwrap().contains("<code>~/.claude-account-3</code>, the command <code>claude3</code> in <code>~/.zshrc</code>"));
    tg.press(&button(&ask, "Create claude3"));
    let (_, made) = tg.wait_text(mark, "<b>claude3</b> is added");
    assert!(home.path().join(".claude-account-3").is_dir());
    assert!(std::fs::read_to_string(home.path().join(".zshrc")).unwrap().contains("claude3() {"));
    assert!(config().contains("name = \"claude3\""));
    // Its login opens in a Terminal window on the Mac.
    let mark = tg.mark();
    tg.press(&button(&made, "🔑 Log in claude3"));
    tg.wait_text(mark, "Claude's login for <b>claude3</b> is open in a Terminal window on the Mac");
    assert!(std::fs::read_to_string(env.home.path().join("run/login-claude3.command")).unwrap().contains("accounts login claude3"));

    // A name of one's own; one that cannot be a name is asked for again.
    let mark = tg.mark();
    tg.text("/accounts");
    let (_, accounts) = tg.wait_text(mark, "<b>Accounts</b>");
    tg.press(&button(&accounts, "New account"));
    let (_, ask) = tg.wait_text(mark, "<b>New account</b>");
    tg.press(&button(&ask, "Another name"));
    tg.wait_text(mark, "Send the new account's name");
    tg.text("not a name");
    tg.wait_text(mark, "cannot be a name");
    tg.text("work");
    let (_, ask) = tg.wait_text(mark, "<b>New account</b> · <b>work</b>");
    tg.press(&button(&ask, "Create work"));
    tg.wait_text(mark, "<b>work</b> is added");
    assert!(home.path().join(".claude-account-work").is_dir());
    // And one that is taken is refused, with nothing changed.
    let mark = tg.mark();
    tg.text("/accounts");
    let (_, accounts) = tg.wait_text(mark, "<b>Accounts</b>");
    tg.press(&button(&accounts, "New account"));
    let (_, ask) = tg.wait_text(mark, "<b>New account</b>");
    tg.press(&button(&ask, "Another name"));
    tg.wait_text(mark, "Send the new account's name");
    tg.text("work");
    let (_, ask) = tg.wait_text(mark, "<b>New account</b> · <b>work</b>");
    tg.press(&button(&ask, "Create work"));
    tg.wait_text(mark, "Not added: there is already an account named work");
}

#[test]
fn a_session_moved_to_another_account_in_the_bot() {
    let tg = FakeTelegram::start();
    let env = Env::with(tg.port, 3);
    env.two_accounts();
    let id = env.start_with(&["new", "-a", "one", "-p", &env.work_dir()], &[]);
    env.wait_state(&id, "idle");
    env.ok(&["send", &id, "a step"]);
    env.wait_result(&id, "echo: a step");
    let _service = serve(&env);
    tg.wait_text(0, "is running on the Mac");

    // The card has Move; it asks which account, offering the others only.
    let mark = tg.mark();
    tg.press(&format!("s|{id}|0|"));
    let (_, card) = tg.wait_text(mark, "Messages go here.");
    assert_eq!(button(&card, "Move"), format!("mv|{id}|0|"));
    let mark = tg.mark();
    tg.press(&format!("mv|{id}|0|"));
    let (_, menu) = tg.wait_text(mark, "to which account?");
    assert!(menu["text"].as_str().unwrap().contains("It is closed first"), "{}", menu["text"]);
    let labels: Vec<String> =
        menu["reply_markup"]["inline_keyboard"].as_array().unwrap().iter().flat_map(|row| row.as_array().unwrap().iter().map(|b| b["text"].as_str().unwrap().to_string())).collect();
    assert!(labels.iter().any(|l| l.starts_with("two ·")) && labels.iter().any(|l| l.starts_with("main ·")), "{labels:?}");
    assert!(!labels.iter().any(|l| l.starts_with("one ·")), "not its own account: {labels:?}");
    assert_eq!(button(&menu, "two ·"), format!("mvt|{id}|0|two"));

    // Moved: the screen with Claude's question follows, with its choices as buttons.
    let mark = tg.mark();
    tg.press(&format!("mvt|{id}|0|two"));
    let (_, done) = tg.wait_text(mark, "Moved from one to <b>");
    let moved = button(&done, "Screen").split('|').nth(1).unwrap().to_string();
    assert_eq!(env.meta(&moved)["account"], "two");
    let (_, asked) = tg.wait_text(mark, "This session belongs to another account");
    tg.press(&button(&asked, "Copy to you@example.com and continue"));
    let deadline = std::time::Instant::now() + Duration::from_secs(15);
    let sure = loop {
        let mark = tg.mark();
        tg.press(&format!("sc|{moved}|0|"));
        let (_, screen) = tg.wait_text(mark, "</b>");
        if screen["text"].as_str().unwrap_or("").contains("Copy this session to") {
            break screen;
        }
        assert!(std::time::Instant::now() < deadline, "the second question never showed: {}", screen["text"]);
        std::thread::sleep(Duration::from_millis(300));
    };
    tg.press(&button(&sure, "Continue"));
    let deadline = std::time::Instant::now() + Duration::from_secs(15);
    while !env.events(&moved).iter().any(|e| e["event"] == "SessionStart" && e["payload"]["source"] == "fork") {
        assert!(std::time::Instant::now() < deadline, "Claude never went on in its own copy");
        std::thread::sleep(Duration::from_millis(150));
    }
    env.ok(&["send", &moved, "next step"]);
    env.wait_result(&moved, "echo: next step");
}

