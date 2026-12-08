//! Sessions end to end: the real `clb` binary, a real tmux server on a private socket, and
//! `fake-claude` in place of the CLI (so no real session is started and no plan usage is spent).

mod common;

use common::{contains, pid_alive, Env};
use std::io::Write;
use std::process::Stdio;

#[test]
fn a_turn_from_start_to_result() {
    let env = Env::new();
    // Variables of a running Claude session must not leak into the new one.
    let id = env.start_with(
        &["new", "-a", "main", "-p", &env.work_dir(), "--name", "demo"],
        &[("CLAUDECODE", "1"), ("CLAUDE_CONFIG_DIR", "/some/other/account"), ("CLAUDE_CODE_SESSION_ID", "abc")],
    );
    env.wait_state(&id, "idle");

    let started = env.started();
    assert_eq!(started["claudecode"], serde_json::Value::Null);
    assert_eq!(started["config_dir"], serde_json::Value::Null, "the default account runs with CLAUDE_CONFIG_DIR unset");
    assert_eq!(started["clb_session"], id.as_str());
    let args: Vec<&str> = started["args"].as_array().unwrap().iter().map(|a| a.as_str().unwrap()).collect();
    assert!(args.contains(&"--session-id") && args.contains(&"--settings"));
    assert_eq!(args[args.iter().position(|a| *a == "--name").unwrap() + 1], "demo");

    assert_eq!(env.ok(&["send", &id, "hello", "world"]).trim(), "sent");
    env.wait_result(&id, "echo: hello world");

    // The text arrived as one paste, and Enter was pressed separately after it.
    let typed = env.typed();
    assert!(contains(&typed, b"\x1b[200~hello world\x1b[201~\r"), "{:?}", String::from_utf8_lossy(&typed));

    let listing = env.ok(&["ls"]);
    assert!(listing.contains("demo") || listing.contains(&id));
    assert!(listing.contains("echo: hello world"));
    assert!(env.ok(&["screen", &id]).contains("echo: hello world"));
}

#[test]
fn another_account_gets_its_own_config_folder() {
    let env = Env::new();
    let id = env.start_with(&["new", "-a", "second", "-p", &env.work_dir()], &[]);
    env.wait_state(&id, "idle");
    assert_eq!(env.started()["config_dir"], "/fake/.claude-account-9");
    assert!(env.ok(&["ls"]).contains("second"));
}

#[test]
fn multi_line_persian_and_tricky_text_arrives_whole() {
    let env = Env::new();
    let id = env.start();
    // A trailing `;` is a command separator for tmux when passed as an argument; it must be plain text here.
    let text = "line one\nخط دوم 🙂 می\u{200c}خواهم\n$(touch /tmp/never) `x` ; kill-server;";
    let mut child = env.command(&["send", &id]).stdin(Stdio::piped()).stdout(Stdio::piped()).spawn().unwrap();
    child.stdin.take().unwrap().write_all(text.as_bytes()).unwrap();
    assert!(child.wait_with_output().unwrap().status.success());
    env.wait_result(&id, &format!("echo: {text}"));
    assert_eq!(env.state(&id), "idle", "the session and the tmux server are still there");
}

#[test]
fn a_slash_command_is_typed_like_at_the_keyboard() {
    let env = Env::new();
    let id = env.start();
    env.ok(&["send", &id, "/clear"]);
    // `/` as a key first, then the rest as a paste, then Enter.
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    while !contains(&env.typed(), b"/\x1b[200~clear\x1b[201~\r") {
        assert!(std::time::Instant::now() < deadline, "{:?}", String::from_utf8_lossy(&env.typed()));
        std::thread::sleep(std::time::Duration::from_millis(100));
    }
    // /clear gives the session a new Claude session id; clb keeps tracking it.
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    loop {
        let starts = env.events(&id).iter().filter(|e| e["event"] == "SessionStart").count();
        if starts == 2 {
            break;
        }
        assert!(std::time::Instant::now() < deadline, "{starts} SessionStart events");
        std::thread::sleep(std::time::Duration::from_millis(100));
    }
    env.ok(&["send", &id, "after clear"]);
    env.wait_result(&id, "echo: after clear");
}

#[test]
fn an_open_dialog_refuses_text_and_is_answered_with_keys() {
    let env = Env::new();
    let id = env.start();
    env.ok(&["send", &id, "perm"]);
    env.wait_state(&id, "waiting: permission");

    // Text is refused: Enter after it could pick an answer in the dialog.
    let refused = env.run(&["send", &id, "oops"]);
    assert_eq!(refused.status.code(), Some(2));
    assert!(String::from_utf8_lossy(&refused.stderr).contains("dialog is open"));
    std::thread::sleep(std::time::Duration::from_millis(400));
    assert!(!contains(&env.typed(), b"oops"), "nothing reached the session");
    assert!(env.ok(&["screen", &id]).contains("Do you want to proceed?"));

    env.ok(&["key", &id, "1"]);
    env.wait_result(&id, "permission allowed");
    env.wait_state(&id, "idle");

    // A question dialog works the same way.
    env.ok(&["send", &id, "ask"]);
    env.wait_state(&id, "waiting: question");
    env.ok(&["key", &id, "2"]);
    env.wait_result(&id, "you picked Blue");
}

#[test]
fn escape_declines_a_dialog() {
    let env = Env::new();
    let id = env.start();
    env.ok(&["send", &id, "perm"]);
    env.wait_state(&id, "waiting: permission");
    env.ok(&["key", &id, "esc"]);
    env.wait_state(&id, "idle");
    // (The CLI takes a moment to tell a lone Esc from the start of a key's code.)
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    while !env.ok(&["screen", &id]).contains("Interrupted") {
        assert!(std::time::Instant::now() < deadline, "the turn was not interrupted");
        std::thread::sleep(std::time::Duration::from_millis(100));
    }
}

#[test]
fn cancel_stops_a_running_turn() {
    let env = Env::new();
    let id = env.start();
    env.ok(&["send", &id, "slow"]);
    env.wait_state(&id, "busy");
    assert!(env.ok(&["cancel", &id]).contains("stopped the running turn"));
    env.wait_state(&id, "idle");
    // (The CLI takes a moment to tell a lone Esc from the start of a key's code.)
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    while !env.ok(&["screen", &id]).contains("Interrupted") {
        assert!(std::time::Instant::now() < deadline, "the turn was not interrupted");
        std::thread::sleep(std::time::Duration::from_millis(100));
    }
    assert!(env.ok(&["cancel", &id]).contains("nothing is running"));
    // The session still works afterwards.
    env.ok(&["send", &id, "still here"]);
    env.wait_result(&id, "echo: still here");
}

#[test]
fn a_message_sent_while_busy_is_reported_as_queued() {
    let env = Env::new();
    let id = env.start();
    env.ok(&["send", &id, "slow"]);
    env.wait_state(&id, "busy");
    assert!(env.ok(&["send", &id, "next thing"]).contains("queued"));
}

#[test]
fn close_ends_the_process_and_leaves_nothing() {
    let env = Env::new();
    let id = env.start();
    let pid = env.pane_pid(&id);
    assert!(pid_alive(pid));

    assert_eq!(env.ok(&["close", &id]).trim(), format!("{id}: closed"));
    assert!(!pid_alive(pid), "the CLI process is gone");
    assert!(env.ok(&["ls"]).contains("no sessions"));
    assert_eq!(env.state(&id), "ended");
    assert!(env.events(&id).iter().any(|e| e["event"] == "SessionEnd"), "the CLI left by itself and ran its end step");

    // The last result of an ended session can still be read, until it is forgotten.
    assert!(env.ok(&["close", &id]).contains("was not running"));
    env.ok(&["rm", &id]);
    assert_eq!(env.state(&id), "missing");
}

#[test]
fn close_all_and_a_busy_session() {
    let env = Env::new();
    let first = env.start();
    env.ok(&["send", &first, "slow"]);
    env.wait_state(&first, "busy");
    let pid = env.pane_pid(&first);
    let out = env.ok(&["close", "--all"]);
    assert!(out.contains(&format!("{first}: closed")), "{out}");
    assert!(!pid_alive(pid));
    assert!(env.tmux(&["list-sessions"]).trim().is_empty(), "no tmux session is left");
}

#[test]
fn the_trust_question_is_never_answered_by_clb() {
    let env = Env::new();
    let id = env.start_with(&["new", "-a", "main", "-p", &env.work_dir()], &[("FAKE_CLAUDE_TRUST", "1")]);
    assert_eq!(env.state(&id), "starting");
    // Text is refused while the session has not started: it may be asking a question.
    assert_eq!(env.run(&["send", &id, "hello"]).status.code(), Some(2));
    assert!(env.ok(&["screen", &id]).contains("Do you trust the files in this folder?"));
    // After a few seconds it is flagged, and still nothing has been pressed.
    env.wait_state(&id, "needs attention");
    assert!(env.typed().is_empty(), "clb pressed nothing by itself");
    env.ok(&["key", &id, "1"]);
    env.wait_state(&id, "idle");
}

#[test]
fn a_session_that_fails_to_start_stays_visible() {
    let env = Env::new();
    let id = env.start_with(&["new", "-a", "main", "-p", &env.work_dir(), "--", "--model", "broken"], &[]);
    env.wait_state(&id, "error: claude exited");
    assert!(env.ok(&["screen", &id]).contains("cannot start"));
    assert!(env.run(&["send", &id, "x"]).status.code() != Some(0));
    env.ok(&["close", &id]);
    assert_eq!(env.state(&id), "ended");
}

#[test]
fn bad_requests_are_refused_before_anything_starts() {
    let env = Env::new();
    let dir = env.work_dir();
    for (args, why) in [
        (vec!["new", "-a", "nobody", "-p", dir.as_str()], "no account named"),
        (vec!["new", "-a", "main", "-p", "/definitely/not/here"], "does not exist"),
        (vec!["new", "-a", "main", "-p", dir.as_str(), "--", "--settings", "x.json"], "cannot be used with clb"),
        (vec!["new", "-a", "main", "-p", dir.as_str(), "--", "--bg"], "cannot be used with clb"),
        (vec!["new", "-a", "main", "-p", dir.as_str(), "--", "-p", "--output-format", "json"], "sets that itself"),
        (vec!["send", "zzzz", "hi"], "no session matches"),
        (vec!["key", "zzzz", "enter"], "no session matches"),
    ] {
        let out = env.run(&args);
        assert!(!out.status.success(), "{args:?}");
        assert!(String::from_utf8_lossy(&out.stderr).contains(why), "{args:?}: {}", String::from_utf8_lossy(&out.stderr));
    }
    assert!(env.ok(&["ls", "--all"]).contains("no sessions"));
    assert!(env.tmux(&["list-sessions"]).trim().is_empty());
}

#[test]
fn only_known_keys_can_be_pressed() {
    let env = Env::new();
    let id = env.start();
    let out = env.run(&["key", &id, "C-c"]);
    assert!(!out.status.success());
    let out = env.run(&["key", &id, "kill-server"]);
    assert!(!out.status.success());
    assert_eq!(env.state(&id), "idle");
}

#[test]
fn the_session_limit_holds() {
    let env = Env::with(0, 2);
    let dir = env.work_dir();
    env.start_with(&["new", "-a", "main", "-p", &dir], &[]);
    env.start_with(&["new", "-a", "second", "-p", &dir], &[]);
    let third = env.run(&["new", "-a", "main", "-p", &dir]);
    assert!(!third.status.success());
    assert!(String::from_utf8_lossy(&third.stderr).contains("max_sessions"));
}

#[test]
fn the_hook_only_records_and_never_fails() {
    let env = Env::new();
    let dir = env.home.path().join("sessions/abcd");
    std::fs::create_dir_all(&dir).unwrap();
    let run = |stdin: &str, dir: &std::path::Path| {
        let mut child = env.command(&["hook", "Stop", "--dir", dir.to_str().unwrap()]).stdin(Stdio::piped()).stdout(Stdio::piped()).spawn().unwrap();
        child.stdin.take().unwrap().write_all(stdin.as_bytes()).unwrap();
        child.wait_with_output().unwrap()
    };
    let out = run(r#"{"session_id":"s","last_assistant_message":"done"}"#, &dir);
    assert!(out.status.success() && out.stdout.is_empty(), "a hook that prints could change what Claude does");
    let out = run("this is not json", &dir);
    assert!(out.status.success() && out.stdout.is_empty());
    let events = env.events("abcd");
    assert_eq!(events.len(), 2);
    assert_eq!(events[0]["payload"]["last_assistant_message"], "done");
    assert_eq!(events[1]["payload"]["raw"], "this is not json");

    // A session folder that was removed is not brought back by a late hook.
    let gone = env.home.path().join("sessions/gone");
    assert!(run("{}", &gone).status.success());
    assert!(!gone.exists());
}

#[test]
fn accounts_show_usage_from_the_feed_files() {
    let env = Env::new();
    let folder = env.home.path().join("usage/claude-account-9");
    std::fs::create_dir_all(&folder).unwrap();
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_secs();
    std::fs::write(
        folder.join("s1.json"),
        format!(r#"{{"account":"claude-account-9","session":"s1","seen":{},"five_hour":{{"pct":32.4,"resets_at":{},"changed":{}}}}}"#, now - 5, now + 1800, now - 5),
    )
    .unwrap();
    let out = env.ok(&["accounts"]);
    let lines: Vec<&str> = out.lines().collect();
    assert!(lines[0].starts_with("main") && lines[0].contains("no usage data yet"), "config order is kept: {out}");
    assert!(lines[1].starts_with("second") && lines[1].contains("5h 32% (resets in"), "{out}");
}

#[test]
fn folders_saved_under_a_name() {
    let env = Env::new();
    let work = env.work_dir();
    std::fs::create_dir_all(env.work.path().join("api/v2")).unwrap();

    assert!(env.ok(&["folder", "ls"]).contains("no folder is saved yet"));
    assert!(env.ok(&["folder", "add", "work", &work]).contains("saved work"));
    // With no path, the folder you are in is saved.
    let here = env.command(&["folder", "add", "here"]).current_dir(env.work.path().join("api")).output().unwrap();
    assert!(here.status.success(), "{}", String::from_utf8_lossy(&here.stderr));
    // A saved name can be used to save a folder inside it. `folders` is the same command.
    env.ok(&["folders", "add", "v2", "work/api/v2"]);
    let listing = env.ok(&["folder"]);
    let lines: Vec<&str> = listing.lines().collect();
    assert_eq!(lines.len(), 3, "{listing}");
    assert!(lines[0].starts_with("work ") && lines[1].starts_with("here ") && lines[1].ends_with("/api") && lines[2].ends_with("/api/v2"), "{listing}");

    for (args, why) in [
        (vec!["folder", "add", "two words", work.as_str()], "cannot be a folder name"),
        (vec!["folder", "add", "../up", work.as_str()], "cannot be a folder name"),
        (vec!["folder", "add", "gone", "/definitely/not/here"], "does not exist"),
        (vec!["folder", "rm", "nothing"], "no saved folder is named"),
    ] {
        let out = env.run(&args);
        assert!(!out.status.success(), "{args:?}");
        assert!(String::from_utf8_lossy(&out.stderr).contains(why), "{args:?}: {}", String::from_utf8_lossy(&out.stderr));
    }

    // A session started by the name runs in that folder and is listed under the name.
    let id = env.start_with(&["new", "-a", "main", "-p", "work"], &[]);
    env.wait_state(&id, "idle");
    let meta = env.meta(&id);
    assert_eq!(meta["cwd"], work.as_str());
    assert_eq!(meta["name"], "work");
    assert!(env.ok(&["ls"]).lines().any(|l| l.starts_with(&id) && l.contains(" work ")), "{}", env.ok(&["ls"]));
    // By the name too (`clb send work …`).
    env.ok(&["send", "work", "hello"]);
    env.wait_result(&id, "echo: hello");

    // A folder inside a saved one: the session takes that folder's own name.
    let inner = env.start_with(&["new", "-a", "main", "-p", "work/api/v2"], &[]);
    let meta = env.meta(&inner);
    assert_eq!(meta["cwd"], format!("{work}/api/v2"));
    assert_eq!(meta["name"], "v2");
    // A name given by hand wins over the saved one.
    let named = env.start_with(&["new", "-a", "main", "-p", "here", "--name", "mine"], &[]);
    assert_eq!(env.meta(&named)["name"], "mine");
    assert_eq!(env.meta(&named)["cwd"], format!("{work}/api"));
    env.ok(&["close", "--all"]);

    // Something that starts with ./ is always a path, even when a folder is saved under that word.
    let elsewhere = tempfile::tempdir().unwrap();
    std::fs::create_dir(elsewhere.path().join("work")).unwrap();
    let out = env.command(&["new", "-a", "main", "-p", "./work"]).current_dir(elsewhere.path()).output().unwrap();
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    let id = String::from_utf8_lossy(&out.stdout).split_whitespace().nth(1).unwrap().to_string();
    assert_eq!(env.meta(&id)["cwd"], elsewhere.path().canonicalize().unwrap().join("work").display().to_string());
    env.ok(&["close", "--all"]);

    // Saving a name again points it at the new folder; removing it leaves the folder alone.
    assert!(env.ok(&["folder", "add", "work", &format!("{work}/api")]).contains("updated work"));
    assert!(env.ok(&["folder", "rm", "work"]).contains("is not touched"));
    assert!(env.work.path().join("api").is_dir());
    let gone = env.run(&["new", "-a", "main", "-p", "work"]);
    assert!(!gone.status.success(), "the name no longer means anything");
    // A saved folder that was deleted on disk is marked in the list and cannot be started in.
    std::fs::remove_dir_all(env.work.path().join("api/v2")).unwrap();
    assert!(env.ok(&["folder", "ls"]).lines().any(|l| l.starts_with("v2") && l.contains("no longer exists")));
    assert!(!env.run(&["new", "-a", "main", "-p", "v2"]).status.success());
}

#[test]
fn a_session_takes_claudes_name_until_the_user_gives_one() {
    let env = Env::new();
    let id = env.start();
    let folder = env.work.path().file_name().unwrap().to_string_lossy().to_string();
    assert_eq!(env.name(&id), common_name(&folder), "before Claude names it: the folder's name");

    // Claude names the conversation after its first prompt (it shows in the terminal title).
    env.ok(&["send", &id, "fix the login test"]);
    env.wait_result(&id, "echo: fix the login test");
    env.wait_name(&id, "fix the login test");
    // The session can now be named that way in every command; the folder's name still works too.
    assert!(env.ok(&["result", "fix the login test"]).contains("echo: fix the login test"));
    assert!(env.ok(&["result", &folder]).contains("echo: fix the login test"));

    // A name of the user's own. Claude is told with its own /rename, typed like at the keyboard.
    assert!(env.ok(&["rename", &id, "login", "work"]).contains("is now named: login work"));
    env.wait_name(&id, "login work");
    assert!(contains(&env.typed(), b"/\x1b[200~rename login work\x1b[201~\r"), "{:?}", String::from_utf8_lossy(&env.typed()));
    let named = env.events(&id).into_iter().rfind(|e| e["event"] == "Name").unwrap();
    assert_eq!(named["payload"]["synced"], true);
    assert!(env.ok(&["screen", &id]).contains("Session renamed to: login work"));

    // Renamed again inside Claude itself: the newer name is the one shown.
    env.ok(&["send", &id, "/rename payments"]);
    env.wait_name(&id, "payments");

    // The user's name for a session with an open dialog: clb shows it, Claude is not disturbed.
    env.ok(&["send", &id, "perm"]);
    env.wait_state(&id, "waiting: permission");
    let out = env.ok(&["rename", &id, "while", "asking"]);
    assert!(out.contains("is now named: while asking") && out.contains("note:"), "{out}");
    assert!(!contains(&env.typed(), b"rename while asking"), "nothing was typed into the dialog");
    env.ok(&["key", &id, "1"]);
    env.wait_state(&id, "idle");
    // Taking the user's name away shows Claude's own again.
    assert!(env.ok(&["rename", &id]).contains("automatic name again: payments"));
    assert_eq!(env.name(&id), "payments");

    // Names are one line and not too long.
    assert!(!env.run(&["rename", &id, &"x".repeat(61)]).status.success());
    assert!(!env.run(&["rename", "zzzz", "name"]).status.success());

    // A name given at the start is the user's from the first moment, and Claude gets it too.
    let other = env.start_with(&["new", "-a", "second", "-p", &env.work_dir(), "--name", "given at start"], &[]);
    env.wait_state(&other, "idle");
    assert_eq!(env.name(&other), "given at start");
    let args: Vec<String> = env.started()["args"].as_array().unwrap().iter().map(|a| a.as_str().unwrap().to_string()).collect();
    assert_eq!(args[args.iter().position(|a| a == "--name").unwrap() + 1], "given at start");
}

fn common_name(folder: &str) -> String {
    // `clb ls` shows at most 26 characters of a name.
    if folder.chars().count() <= 26 { folder.to_string() } else { format!("{}…", folder.chars().take(25).collect::<String>()) }
}

#[test]
fn an_ended_session_is_resumed_by_its_name() {
    let env = Env::new();
    let work = env.work_dir();
    let id = env.start_with(&["new", "-a", "second", "-p", &work, "--", "--model", "fable"], &[]);
    env.wait_state(&id, "idle");
    let conversation = {
        let args: Vec<String> = env.started()["args"].as_array().unwrap().iter().map(|a| a.as_str().unwrap().to_string()).collect();
        args[args.iter().position(|a| a == "--session-id").unwrap() + 1].clone()
    };
    env.ok(&["send", &id, "remember the number 42"]);
    env.wait_result(&id, "echo: remember the number 42");
    env.wait_name(&id, "remember the number 42");

    // A running session is opened, not resumed.
    let running = env.run(&["resume", &id]);
    assert!(!running.status.success());
    assert!(String::from_utf8_lossy(&running.stderr).contains("still running"));

    env.ok(&["close", &id]);
    assert_eq!(env.state(&id), "ended");
    assert_eq!(env.name(&id), "remember the number 42", "the name is kept after the session has ended");

    // By its name (several words), back with the same conversation, folder, account and flags.
    let out = env.ok(&["resume", "remember", "the", "number", "42"]);
    assert!(out.starts_with("resumed as "), "{out}");
    let new_id = out.split_whitespace().nth(2).unwrap().to_string();
    assert_ne!(new_id, id);
    env.wait_state(&new_id, "idle");
    let started = env.started();
    let args: Vec<String> = started["args"].as_array().unwrap().iter().map(|a| a.as_str().unwrap().to_string()).collect();
    assert_eq!(args[args.iter().position(|a| a == "--resume").unwrap() + 1], conversation);
    assert!(!args.contains(&"--session-id".to_string()), "a resumed session keeps its own conversation id");
    assert_eq!(args[args.iter().position(|a| a == "--model").unwrap() + 1], "fable", "the flags it was started with are kept");
    assert_eq!(started["config_dir"], "/fake/.claude-account-9", "the same account");
    assert_eq!(env.meta(&new_id)["cwd"], work.as_str());
    assert!(env.events(&new_id).iter().any(|e| e["event"] == "SessionStart" && e["payload"]["source"] == "resume"));
    assert_eq!(env.name(&new_id), "remember the number 42", "the name comes back with it");
    assert_eq!(env.state(&id), "missing", "the ended record is replaced by the resumed session");
    assert!(env.ok(&["screen", &new_id]).contains("(resumed)"));

    // A name the user gave comes back too, and Claude is given it again.
    env.ok(&["rename", &new_id, "the", "answer"]);
    env.wait_name(&new_id, "the answer");
    env.ok(&["close", &new_id]);
    let out = env.ok(&["resume", "the answer"]);
    let third = out.split_whitespace().nth(2).unwrap().to_string();
    env.wait_state(&third, "idle");
    assert_eq!(env.name(&third), "the answer");
    let args: Vec<String> = env.started()["args"].as_array().unwrap().iter().map(|a| a.as_str().unwrap().to_string()).collect();
    assert_eq!(args[args.iter().position(|a| a == "--name").unwrap() + 1], "the answer");
    env.ok(&["close", &third]);

    // A session that never got as far as a conversation has nothing to resume.
    let broken = env.start_with(&["new", "-a", "main", "-p", &work, "--", "--model", "broken"], &[]);
    env.wait_state(&broken, "error: claude exited");
    let nothing = env.run(&["resume", &broken]);
    assert!(!nothing.status.success());
    assert!(String::from_utf8_lossy(&nothing.stderr).contains("nothing to resume"));
    assert!(!env.run(&["resume"]).status.success());
    assert!(!env.run(&["resume", "no such session"]).status.success());
}

#[test]
fn an_earlier_conversation_that_clb_did_not_start() {
    let env = Env::new();
    let work = env.work_dir();
    // The most recent one of that folder.
    let id = env.start_with(&["new", "-a", "main", "-p", &work, "--continue"], &[]);
    env.wait_state(&id, "idle");
    let args: Vec<String> = env.started()["args"].as_array().unwrap().iter().map(|a| a.as_str().unwrap().to_string()).collect();
    assert!(args.contains(&"--continue".to_string()) && !args.contains(&"--session-id".to_string()));
    env.ok(&["close", &id]);

    // One picked from Claude's own list: the list is on the screen and is answered with keys.
    let id = env.start_with(&["new", "-a", "main", "-p", &work, "--pick"], &[]);
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    while !env.ok(&["screen", &id]).contains("Resume a conversation") {
        assert!(std::time::Instant::now() < deadline, "{}", env.ok(&["screen", &id]));
        std::thread::sleep(std::time::Duration::from_millis(150));
    }
    assert_eq!(env.run(&["send", &id, "hello"]).status.code(), Some(2), "no text is typed into the list");
    env.ok(&["key", &id, "enter"]);
    env.wait_state(&id, "idle");
    let args: Vec<String> = env.started()["args"].as_array().unwrap().iter().map(|a| a.as_str().unwrap().to_string()).collect();
    assert_eq!(args.last().map(String::as_str), Some("--resume"), "{args:?}");

    let both = env.run(&["new", "-a", "main", "-p", &work, "--continue", "--pick"]);
    assert!(!both.status.success(), "only one of the two");
}

#[test]
fn the_mode_and_the_model_of_a_running_session() {
    let env = Env::new();
    let id = env.start();
    assert_eq!(env.ok(&["mode", &id, "--show"]).trim(), "auto mode");
    assert_eq!(env.ok(&["model", &id]).trim(), "claude-opus-5-5");

    // Shift+Tab, as at the keyboard: Claude goes round its modes.
    for expected in ["manual mode", "accept edits", "plan mode", "auto mode"] {
        assert_eq!(env.ok(&["mode", &id]).trim(), format!("{id} is now in: {expected}"));
        assert_eq!(env.ok(&["mode", &id, "--show"]).trim(), expected);
    }
    assert!(contains(&env.typed(), b"\x1b[Z"), "the key that was pressed is Shift+Tab");
    env.ok(&["mode", &id]);
    // The mode a turn ran in is known from then on, also when the screen has moved on.
    env.ok(&["send", &id, "hello"]);
    env.wait_result(&id, "echo: hello");
    assert_eq!(env.ok(&["mode", &id, "--show"]).trim(), "manual mode");

    // The model, with Claude's own /model.
    let out = env.ok(&["model", &id, "sonnet"]);
    assert!(out.contains("asked Claude to change the model") && out.contains("default model for new sessions"), "{out}");
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    while env.ok(&["model", &id]).trim() != "sonnet" {
        assert!(std::time::Instant::now() < deadline, "{}", env.ok(&["model", &id]));
        std::thread::sleep(std::time::Duration::from_millis(150));
    }
    assert!(contains(&env.typed(), b"/\x1b[200~model sonnet\x1b[201~\r"));
    for bad in ["two words", "opus;rm", "$(id)"] {
        assert!(!env.run(&["model", &id, bad]).status.success(), "{bad}");
    }

    // Neither is changed while a dialog is open: there Shift+Tab would answer the dialog.
    env.ok(&["send", &id, "perm"]);
    env.wait_state(&id, "waiting: permission");
    let typed_before = env.typed().len();
    assert_eq!(env.run(&["mode", &id]).status.code(), Some(2));
    assert_eq!(env.run(&["model", &id, "opus"]).status.code(), Some(2));
    std::thread::sleep(std::time::Duration::from_millis(300));
    assert_eq!(env.typed().len(), typed_before, "nothing was pressed or typed");
    assert_eq!(env.ok(&["mode", &id, "--show"]).trim(), "manual mode", "showing it is always fine");
}

#[test]
fn closed_sessions_are_resumed_or_forgotten() {
    let env = Env::new();
    let work = env.work_dir();
    let a = env.start();
    let b = env.start_with(&["new", "-a", "second", "-p", &work], &[]);
    let c = env.start_with(&["new", "-a", "main", "-p", &work], &[]);
    env.wait_state(&b, "idle");
    env.wait_state(&c, "idle");
    env.ok(&["close", &a]);
    env.ok(&["close", &b]);

    // The closed ones are in `clb ls --all`, not in `clb ls`.
    let running = env.ok(&["ls"]);
    assert!(!running.contains(&a) && !running.contains(&b) && running.contains(&c));
    assert_eq!((env.state(&a), env.state(&b)), ("ended".to_string(), "ended".to_string()));

    // One is resumed, one is forgotten.
    let resumed = env.ok(&["resume", &a]).split_whitespace().nth(2).unwrap().to_string();
    env.wait_state(&resumed, "idle");
    env.ok(&["rm", &b]);
    assert_eq!(env.state(&b), "missing");

    // `clb rm` needs to be told what to forget, and never forgets a running session.
    assert!(!env.run(&["rm"]).status.success());
    assert!(!env.run(&["rm", &c]).status.success());
    assert!(!env.run(&["rm", &c, "--ended"]).status.success());
    assert!(env.ok(&["rm", "--ended"]).contains("there is no closed session to forget"));

    // All closed ones at once; the running one stays.
    env.ok(&["close", &resumed]);
    env.ok(&["close", &c]);
    let d = env.start();
    assert!(env.ok(&["rm", "--ended"]).contains("forgot 2 closed sessions"));
    assert_eq!((env.state(&resumed), env.state(&c)), ("missing".to_string(), "missing".to_string()));
    assert_eq!(env.state(&d), "idle");
}

#[test]
fn an_answer_in_ones_own_words_and_claudes_own_hints() {
    let env = Env::new();
    std::fs::create_dir(env.work.path().join("docs")).unwrap();
    std::fs::write(env.work.path().join("docs/guide.md"), "x").unwrap();
    std::fs::write(env.work.path().join("readme.md"), "x").unwrap();
    let id = env.start();

    // Hints: what the CLI itself lists above its input box, and nothing is left in the box.
    let commands = env.ok(&["hints", &id, "/mo"]);
    let names: Vec<&str> = commands.lines().map(|l| l.split_whitespace().next().unwrap()).collect();
    assert_eq!(names, ["/mobile", "/model", "/morning"]);
    assert!(commands.lines().nth(1).unwrap().contains("Switch model (currently Opus 5.5)"));
    assert!(commands.lines().nth(2).unwrap().contains("styled HTML artifact, or set it up as a routine"), "a description on two rows is put together: {commands}");
    assert_eq!(env.ok(&["hints", &id, "/"]).lines().count(), 5, "what the CLI shows first: five rows");
    // --more reads further down the same list, which the CLI scrolls with ↓, to its end.
    let all = env.ok(&["hints", &id, "/", "--more"]);
    let names: Vec<&str> = all.lines().map(|l| l.split_whitespace().next().unwrap()).collect();
    assert_eq!(names, ["/clear", "/compact", "/mobile", "/model", "/morning", "/rename", "/usage"]);
    assert_eq!(env.ok(&["hints", &id, "/mo", "--more"]).lines().count(), 3, "a short list stays what it is");
    assert!(env.ok(&["hints", &id, "/zzz", "--more"]).contains("suggests nothing"), "↓ is never pressed without a list");
    assert!(env.ok(&["hints", &id, "/zzz"]).contains("suggests nothing"));
    let files = env.ok(&["hints", &id, "@"]);
    assert_eq!(files.lines().map(str::trim).collect::<Vec<_>>(), ["docs/", "readme.md"]);
    assert_eq!(env.ok(&["hints", &id, "@", "--more"]).lines().map(str::trim).collect::<Vec<_>>(), ["docs/", "readme.md"]);
    assert_eq!(env.ok(&["hints", &id, "@docs/"]).trim(), "docs/guide.md");
    // What was typed to ask was taken out again: a prompt sent now is exactly the prompt.
    env.ok(&["send", &id, "after the hints"]);
    env.wait_result(&id, "echo: after the hints");
    for bad in ["mo", "/two words", ""] {
        assert!(!env.run(&["hints", &id, bad]).status.success(), "{bad:?}");
    }

    // A question: the choice "Type something." takes an answer in one's own words.
    env.ok(&["send", &id, "ask"]);
    env.wait_state(&id, "waiting: question");
    let screen = env.ok(&["screen", &id]);
    assert!(screen.contains("3. Type something.") && screen.contains("4. Chat about this"));
    assert_eq!(env.run(&["hints", &id, "/mo"]).status.code(), Some(2), "no hints while a dialog is open");
    assert_eq!(env.ok(&["answer", &id, "make", "it", "purple;"]).trim(), "answered");
    env.wait_result(&id, "you answered: make it purple;");
    env.wait_state(&id, "idle");
    let typed = env.typed();
    assert!(contains(&typed, b"3\x1b[200~make it purple;\x1b[201~\r"), "the choice's number, the text as a paste, then Enter: {:?}", String::from_utf8_lossy(&typed));
    assert!(env.events(&id).iter().any(|e| e["event"] == "Answer" && e["payload"]["origin"] == "local"));

    // Several lines and Persian arrive whole.
    env.ok(&["send", &id, "ask"]);
    env.wait_state(&id, "waiting: question");
    let mut child = env.command(&["answer", &id]).stdin(Stdio::piped()).stdout(Stdio::piped()).spawn().unwrap();
    child.stdin.take().unwrap().write_all("خط اول\nline two".as_bytes()).unwrap();
    assert!(child.wait_with_output().unwrap().status.success());
    env.wait_result(&id, "you answered: خط اول\nline two");

    // A permission prompt has no such choice: nothing is typed into it.
    env.ok(&["send", &id, "perm"]);
    env.wait_state(&id, "waiting: permission");
    let before = env.typed().len();
    let refused = env.run(&["answer", &id, "do it differently"]);
    assert_eq!(refused.status.code(), Some(2));
    assert!(String::from_utf8_lossy(&refused.stderr).contains("no place for an answer of your own"));
    assert_eq!(env.typed().len(), before);
    env.ok(&["key", &id, "1"]);
    env.wait_state(&id, "idle");
    // And with no question open there is nothing to answer.
    assert!(!env.run(&["answer", &id, "hello"]).status.success());
}

#[test]
fn a_choice_is_picked_by_its_place_in_the_list() {
    let env = Env::new();
    // A new folder: the CLI asks whether it is trusted, with choices that have no numbers and
    // the cursor on "No, exit".
    let id = env.start_with(&["new", "-a", "main", "-p", &env.work_dir()], &[("FAKE_CLAUDE_TRUST", "plain")]);
    assert_eq!(env.state(&id), "starting");
    let shown = |id: &str| {
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        loop {
            let screen = env.ok(&["screen", id]);
            if screen.contains("Yes, I trust this folder") {
                return screen;
            }
            assert!(std::time::Instant::now() < deadline, "the dialog never showed: {screen}");
            std::thread::sleep(std::time::Duration::from_millis(100));
        }
    };
    let screen = shown(&id);
    assert!(screen.contains("❯ No, exit") && screen.contains("  Yes, I trust this folder"), "{screen}");
    assert!(env.typed().is_empty(), "clb pressed nothing by itself");
    // There is no third choice, and nothing is pressed for it.
    let refused = env.run(&["choose", &id, "3"]);
    assert!(!refused.status.success());
    assert!(String::from_utf8_lossy(&refused.stderr).contains("has no choice 3 (it has 2)"));
    assert!(!env.run(&["choose", &id, "0"]).status.success());
    assert!(env.typed().is_empty());
    // The second one: the cursor is moved there, and Enter is pressed once the screen shows it.
    assert_eq!(env.ok(&["choose", &id, "2"]).trim(), "picked: Yes, I trust this folder");
    env.wait_state(&id, "idle");
    assert_eq!(env.typed(), b"\x1b[B\r", "one ↓ and Enter");
    assert!(env.events(&id).iter().any(|e| e["event"] == "Choose" && e["payload"]["number"] == 2 && e["payload"]["origin"] == "local"));

    // A numbered choice is picked with its digit.
    env.ok(&["send", &id, "perm"]);
    env.wait_state(&id, "waiting: permission");
    assert_eq!(env.ok(&["choose", &id, "2"]).trim(), "picked: No");
    env.wait_result(&id, "permission refused");
    env.wait_state(&id, "idle");
    // With no dialog open there is nothing to pick.
    let none = env.run(&["choose", &id, "1"]);
    assert!(!none.status.success());
    assert!(String::from_utf8_lossy(&none.stderr).contains("no dialog is open"));

    // One of Claude's own lists (no hook reports it): the screen shows that a dialog is open, so
    // text and hint requests are held back, and its choices can be picked.
    let on_screen = |part: &str| {
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        while !env.ok(&["screen", &id]).contains(part) {
            assert!(std::time::Instant::now() < deadline, "the screen never showed {part:?}");
            std::thread::sleep(std::time::Duration::from_millis(100));
        }
    };
    env.ok(&["send", &id, "/model"]);
    on_screen("Select model");
    assert_eq!(env.state(&id), "idle", "no hook says so");
    let held = env.run(&["send", &id, "typed into a list"]);
    assert_eq!(held.status.code(), Some(2));
    assert!(String::from_utf8_lossy(&held.stderr).contains("a dialog is open on the screen"));
    assert_eq!(env.run(&["hints", &id, "/mo"]).status.code(), Some(2));
    assert!(!contains(&env.typed(), b"typed into a list"));
    assert_eq!(env.ok(&["choose", &id, "1"]).trim(), "picked: Default (recommended)");
    // Afterwards text goes through again.
    env.ok(&["send", &id, "after the list"]);
    env.wait_result(&id, "echo: after the list");
    // A list without numbers in the middle of a session.
    env.ok(&["send", &id, "pick"]);
    on_screen("Change it");
    assert_eq!(env.ok(&["choose", &id, "2"]).trim(), "picked: Change it");
    on_screen("you chose: Change it");

    // The first choice, where the cursor already is: only Enter. ("No, exit" ends the session.)
    let other = env.start_with(&["new", "-a", "main", "-p", &env.work_dir()], &[("FAKE_CLAUDE_TRUST", "plain")]);
    shown(&other);
    let before = env.typed().len();
    assert_eq!(env.ok(&["choose", &other, "1"]).trim(), "picked: No, exit");
    assert_eq!(&env.typed()[before..], b"\r");
}

#[test]
fn earlier_lines_send_now_and_the_suggested_prompt() {
    let env = Env::new();
    let id = env.start();
    // Sessions start in Claude's classic screen mode, so that what it printed stays in the terminal.
    assert_eq!(env.started()["classic"], "1");

    // More than a screen of output: the top has scrolled away, and the earlier lines bring it back.
    env.ok(&["send", &id, "lines"]);
    env.wait_result(&id, "printed 120 lines");
    let screen = env.ok(&["screen", &id]);
    assert!(screen.contains("line 120") && !screen.contains("line 1\n"), "only the end is on the screen");
    let all = env.ok(&["screen", &id, "--history", "20000"]);
    assert!(all.contains("line 1\n") && all.contains("line 60\n") && all.contains("line 120"), "the whole of it is in the earlier lines");

    // While Claude works a message is queued; --now sends it, and what was queued, right away.
    env.ok(&["send", &id, "slow"]);
    env.wait_state(&id, "busy");
    assert!(env.ok(&["send", &id, "first thing"]).contains("queued"));
    let before = env.typed().len();
    assert_eq!(env.ok(&["send", &id, "--now", "second thing"]).trim(), "sent");
    env.wait_result(&id, "echo: second thing");
    let typed = env.typed()[before..].to_vec();
    assert!(contains(&typed, b"second thing\x1b[201~\x18\x13"), "the text, then Ctrl+X Ctrl+S instead of Enter: {:?}", String::from_utf8_lossy(&typed));
    assert!(env.ok(&["screen", &id]).contains("echo: first thing"), "the queued message was taken too");
    assert!(env.events(&id).iter().any(|e| e["event"] == "Send" && e["payload"]["now"] == true));
    // The keys alone, for what is queued already.
    env.ok(&["send", &id, "slow"]);
    env.wait_state(&id, "busy");
    assert!(env.ok(&["send", &id, "third thing"]).contains("queued"));
    env.ok(&["key", &id, "now"]);
    env.wait_result(&id, "echo: third thing");
    env.wait_state(&id, "idle");

    // Claude's suggested next prompt: read off its input box, where it is shown dimmed.
    let none = env.run(&["suggest", &id]);
    assert_eq!(none.status.code(), Some(1));
    assert!(String::from_utf8_lossy(&none.stderr).contains("no suggestion"));
    env.ok(&["send", &id, "suggest"]);
    env.wait_result(&id, "I made the change.");
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    while env.run(&["suggest", &id]).status.code() != Some(0) {
        assert!(std::time::Instant::now() < deadline, "no suggestion was read: {}", env.ok(&["screen", &id]));
        std::thread::sleep(std::time::Duration::from_millis(150));
    }
    assert_eq!(env.ok(&["suggest", &id]).trim(), "run the tests");
    // What is typed is not a suggestion.
    env.ok(&["send", &id, "something else"]);
    env.wait_result(&id, "echo: something else");
    assert_eq!(env.run(&["suggest", &id]).status.code(), Some(1));
}

#[test]
fn the_classic_screen_mode_can_be_left_to_claude() {
    let env = Env::new();
    // `scrollback = false` in the config: Claude chooses its screen mode itself.
    let config = env.home.path().join("config.toml");
    let text = std::fs::read_to_string(&config).unwrap();
    std::fs::write(&config, format!("scrollback = false\n{text}")).unwrap();
    // Its full-screen mode: the terminal keeps no earlier lines, and Claude's own keys scroll.
    let id = env.start_with(&["new", "-a", "main", "-p", &env.work_dir()], &[("FAKE_CLAUDE_FULLSCREEN", "1")]);
    env.wait_state(&id, "idle");
    assert_eq!(env.started()["classic"], serde_json::Value::Null);
    env.ok(&["send", &id, "lines"]);
    env.wait_result(&id, "printed 120 lines");
    assert!(!env.ok(&["screen", &id, "--history", "20000"]).contains("line 1\n"), "nothing was kept");
    env.ok(&["key", &id, "pgup", "top", "bottom"]);
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    loop {
        let screen = env.ok(&["screen", &id]);
        if screen.contains("[page up]") && screen.contains("[start]") && screen.contains("[latest]") {
            break;
        }
        assert!(std::time::Instant::now() < deadline, "Claude's scroll keys did not arrive: {screen}");
        std::thread::sleep(std::time::Duration::from_millis(100));
    }
}

#[test]
fn the_state_follows_claudes_own_status_line() {
    let env = Env::new();
    let id = env.start();
    let key = |name: &str| {
        // A key pressed at the keyboard, not through clb: clb is told nothing.
        let socket = env.home.path().join("run/tmux.sock");
        assert!(std::process::Command::new("tmux").args(["-S", socket.to_str().unwrap(), "send-keys", "-t", &format!("=clb-{id}:"), name]).status().unwrap().success());
    };

    // A shell that keeps running after the turn: no hook says so, Claude's status line does.
    env.ok(&["send", &id, "bg"]);
    env.wait_result(&id, "started it in the background");
    env.wait_state(&id, "waiting for shell response");
    assert!(env.ok(&["ls"]).contains("waiting for shell response"));
    assert!(env.events(&id).iter().any(|e| e["event"] == "Seen" && e["payload"]["background"] == "shell response" && e["payload"]["working"] == false));
    // It is not a dialog and not a running turn: a prompt goes straight in, and nothing is there to stop.
    assert_eq!(env.ok(&["send", &id, "hello meanwhile"]).trim(), "sent");
    env.wait_result(&id, "echo: hello meanwhile");
    env.wait_state(&id, "waiting for shell response");
    env.ok(&["send", &id, "bg"]);
    env.wait_state(&id, "waiting for 2 shell responses");

    // Claude goes on by itself when the shell comes back. No hook reports that turn; the status
    // line says "esc to interrupt".
    env.ok(&["send", &id, "wake"]);
    env.wait_state(&id, "busy");
    assert!(env.ok(&["send", &id, "typed while it works"]).contains("queued"), "so a message is queued, as for any running turn");
    // It is interrupted at the keyboard: again no hook, and the status line no longer says it works.
    key("Escape");
    env.wait_state(&id, "idle");
    assert!(env.events(&id).iter().any(|e| e["event"] == "Seen" && e["payload"]["working"] == true));

    // A turn the hooks did report, ended at the keyboard: after a few seconds the status line is believed.
    env.ok(&["send", &id, "boxed"]);
    env.ok(&["send", &id, "slow"]);
    env.wait_state(&id, "busy");
    key("Escape");
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(15);
    while env.state(&id) != "idle" {
        assert!(std::time::Instant::now() < deadline, "still {:?}: {}", env.state(&id), env.ok(&["screen", &id]));
        std::thread::sleep(std::time::Duration::from_millis(300));
    }
}

#[test]
fn the_sessions_of_one_folder_are_one_workspace() {
    let env = Env::new();
    let api = env.work.path().join("api");
    std::fs::create_dir(&api).unwrap();
    let api = std::fs::canonicalize(&api).unwrap().display().to_string();
    assert!(env.ok(&["ws"]).contains("no workspaces yet"));
    let first = env.start();
    let second = env.start();
    let third = env.start_with(&["new", "-a", "main", "-p", &api], &[]);
    env.wait_state(&third, "idle");
    // Named after the folder, or after the name the folder was saved under.
    env.ok(&["folder", "add", "shop", &env.work_dir()]);
    let listing = env.ok(&["ws"]);
    let row = |name: &str| listing.lines().find(|l| l.starts_with(name)).unwrap_or_else(|| panic!("no row {name}: {listing}")).split_whitespace().map(str::to_string).collect::<Vec<_>>();
    assert_eq!(&row("shop")[..5], ["shop", "2", "0", "0", "0"], "two running sessions in the saved folder");
    assert_eq!(&row("api")[..5], ["api", "1", "0", "0", "0"]);
    // `clb ls -w`: one workspace's sessions.
    let shop = env.ok(&["ls", "-w", "shop"]);
    assert!(shop.contains(&first) && shop.contains(&second) && !shop.contains(&third), "{shop}");
    let only = env.ok(&["ls", "-w", "API"]);
    assert!(only.contains(&third) && !only.contains(&first), "{only}");
    assert!(env.ok(&["ls", "-w", &api]).contains(&third), "by its folder too");
    let none = env.run(&["ls", "-w", "nothing"]);
    assert!(!none.status.success() && String::from_utf8_lossy(&none.stderr).contains("no workspace matches"));
    // A closed session still belongs to its folder.
    env.ok(&["close", &third]);
    assert_eq!(&row_of(&env.ok(&["ws"]), "api")[..5], ["api", "0", "0", "0", "1"]);
}

fn row_of(listing: &str, name: &str) -> Vec<String> {
    listing.lines().find(|l| l.starts_with(name)).unwrap_or_else(|| panic!("no row {name}: {listing}")).split_whitespace().map(str::to_string).collect()
}

#[test]
fn the_fable_limit_is_read_from_claudes_own_usage_screen() {
    let env = Env::new();
    let id = env.start();
    // `clb usage`: /usage is opened, its bars are read, and it is closed again with Esc.
    let read = env.ok(&["usage", &id]);
    let rows: Vec<Vec<&str>> = read.lines().map(|l| l.split("  ").map(str::trim).filter(|p| !p.is_empty()).collect()).collect();
    assert_eq!(rows[0][..2], ["Current session", "12%"]);
    assert_eq!(rows[1][..2], ["Current week (all models)", "77%"]);
    assert_eq!(rows[2], ["Current week (Fable)", "97%", "Resets Dec 5 at 1pm (Europe/London)"]);
    let typed = env.typed();
    assert!(contains(&typed, b"usage") && typed.ends_with(b"\x1b"), "the command, and Esc to close the screen: {:?}", String::from_utf8_lossy(&typed));
    assert!(env.events(&id).iter().any(|e| e["event"] == "Usage" && e["payload"]["bars"] == 3));
    // The session is as it was: a prompt goes in.
    env.ok(&["send", &id, "after usage"]);
    env.wait_result(&id, "echo: after usage");
    // What was read is kept for the account.
    let kept: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(env.home.path().join("limits.json")).unwrap()).unwrap();
    assert_eq!(kept["main"]["bars"][2]["label"], "Current week (Fable)");
    // With the moment the 5-hour limit starts afresh (3pm UTC, within a day), worked out when it was read.
    let at = kept["main"]["bars"][0]["resets_at"].as_u64().expect("the moment of the 5-hour reset");
    let read_at = kept["main"]["read_at"].as_u64().unwrap();
    assert!(at + 60 >= read_at && at <= read_at + 86_400 && at % 3600 == 15 * 3600 % 3600 && (at % 86_400) / 3600 == 15, "{at} {read_at}");
    // `clb accounts` now shows the screen's 5-hour number: nothing newer was reported.
    assert!(row_of(&env.ok(&["accounts"]), "main").join(" ").contains("5h 12%"), "{}", env.ok(&["accounts"]));
    // A session that is working is not disturbed.
    env.ok(&["send", &id, "slow"]);
    env.wait_state(&id, "busy");
    let before = env.typed().len();
    let refused = env.run(&["usage", &id]);
    assert!(!refused.status.success() && String::from_utf8_lossy(&refused.stderr).contains("not waiting for a prompt"));
    assert_eq!(env.typed().len(), before);
}

fn wait_screen(env: &Env, id: &str, part: &str) -> String {
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(15);
    loop {
        let screen = env.ok(&["screen", id]);
        if screen.contains(part) {
            return screen;
        }
        assert!(std::time::Instant::now() < deadline, "{part:?} never showed:\n{screen}");
        std::thread::sleep(std::time::Duration::from_millis(120));
    }
}

/// Wait until clb has settled the move (it does whenever it reads the session).
fn wait_until(env: &Env, what: &str, done: impl Fn() -> bool) {
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(15);
    loop {
        env.ok(&["ls", "--all"]);
        if done() {
            return;
        }
        assert!(std::time::Instant::now() < deadline, "{what}");
        std::thread::sleep(std::time::Duration::from_millis(150));
    }
}

#[test]
fn a_session_goes_on_under_another_account() {
    let env = Env::new();
    let (one, two) = env.two_accounts();
    let work = env.work_dir();
    let id = env.start_with(&["new", "-a", "one", "-p", &work, "--name", "the task"], &[]);
    env.wait_state(&id, "idle");
    env.ok(&["send", &id, "first step"]);
    env.wait_result(&id, "echo: first step");
    let conversation = env.events(&id).iter().find(|e| e["event"] == "SessionStart").unwrap()["payload"]["session_id"].as_str().unwrap().to_string();
    let original = common::conversation_file(&one, &work, &conversation);
    let kept = std::fs::read_to_string(&original).unwrap();
    assert!(kept.contains("first step"), "{kept}");

    // What cannot be done changes nothing.
    let same = env.run(&["move", &id, "one"]);
    assert!(String::from_utf8_lossy(&same.stderr).contains("is on one already"));
    assert!(!env.run(&["move", &id, "nobody"]).status.success());
    assert!(!env.run(&["move", &id]).status.success(), "the account is needed");
    assert_eq!(env.state(&id), "idle");

    // Moved while running, by its name: closed, copied, and opened under `two` with the same
    // conversation, folder and name.
    let out = env.ok(&["move", "the", "task", "two"]);
    assert!(out.starts_with("moved as "), "{out}");
    assert!(out.contains("from one; it was closed first") && out.contains("Copy to … and continue"), "{out}");
    let moved = out.split_whitespace().nth(2).unwrap().to_string();
    assert_eq!(env.state(&id), "missing", "the record is replaced, as by a resume");
    let started = env.started();
    assert_eq!(started["config_dir"], two.display().to_string().as_str());
    let args: Vec<String> = started["args"].as_array().unwrap().iter().map(|a| a.as_str().unwrap().to_string()).collect();
    assert_eq!(args[args.iter().position(|a| a == "--resume").unwrap() + 1], conversation);
    assert_eq!(env.meta(&moved)["account"], "two");
    assert_eq!(env.meta(&moved)["cwd"], work.as_str());
    let copy = common::conversation_file(&two, &work, &conversation);
    assert_eq!(std::fs::read_to_string(&copy).unwrap(), kept, "the whole conversation was copied");

    // Claude asks; clb answers nothing by itself.
    let typed_before = env.typed().len();
    let screen = wait_screen(&env, &moved, "This session belongs to another account");
    assert!(screen.contains("❯ Exit Claude Code"), "{screen}");
    std::thread::sleep(std::time::Duration::from_millis(500));
    assert_eq!(env.typed().len(), typed_before, "nothing was pressed");
    assert_eq!(env.run(&["send", &moved, "hello"]).status.code(), Some(2), "no text goes into the question");
    assert_eq!(env.ok(&["choose", &moved, "3"]).trim(), "picked: Copy to you@example.com and continue");
    wait_screen(&env, &moved, "Copy this session to");
    assert_eq!(env.ok(&["choose", &moved, "1"]).trim(), "picked: Continue");

    // Claude goes on in a copy of its own, under a new id; clb follows it and takes its copy away.
    wait_until(&env, "Claude's own copy was never reported", || env.events(&moved).iter().any(|e| e["event"] == "SessionStart" && e["payload"]["source"] == "fork"));
    let fork = env.events(&moved).iter().find(|e| e["payload"]["source"] == "fork").unwrap()["payload"]["session_id"].as_str().unwrap().to_string();
    wait_until(&env, "clb's copy is still there", || !copy.exists());
    assert!(common::conversation_file(&two, &work, &fork).exists());
    assert_eq!(std::fs::read_to_string(&original).unwrap(), kept, "the first account keeps its own, unchanged");
    assert!(env.events(&moved).iter().any(|e| e["event"] == "MoveSettled" && e["payload"]["outcome"] == "copied"));
    env.ok(&["send", &moved, "second step"]);
    env.wait_result(&moved, "echo: second step");
    assert_eq!(env.name(&moved), "the task");

    // Ended, and moved back: Claude asks again under `one`. Exit Claude Code: it is not moved, and
    // the session belongs to `two` again, where it resumes with no question.
    env.ok(&["close", &moved]);
    let out = env.ok(&["move", &moved, "one"]);
    assert!(!out.contains("closed first"), "{out}");
    let back = out.split_whitespace().nth(2).unwrap().to_string();
    let copied_back = common::conversation_file(&one, &work, &fork);
    assert!(copied_back.exists());
    wait_screen(&env, &back, "This session belongs to another account");
    assert_eq!(env.ok(&["choose", &back, "1"]).trim(), "picked: Exit Claude Code");
    wait_until(&env, "the move that did not happen was never undone", || env.meta(&back)["account"] == "two");
    assert_eq!(env.state(&back), "ended");
    assert!(!copied_back.exists(), "clb's copy is taken away");
    assert!(common::conversation_file(&two, &work, &fork).exists());
    let out = env.ok(&["resume", &back]);
    let again = out.split_whitespace().nth(2).unwrap().to_string();
    env.wait_state(&again, "idle");
    assert_eq!(env.started()["config_dir"], two.display().to_string().as_str());
    assert!(!env.ok(&["screen", &again]).contains("belongs to another account"));
    assert_eq!(env.name(&again), "the task");

    // Moved while Claude still asks, then moved on before it was answered: the first move is
    // undone on the way, so nothing of it is left behind.
    let out = env.ok(&["move", &again, "one"]);
    let asking = out.split_whitespace().nth(2).unwrap().to_string();
    wait_screen(&env, &asking, "This session belongs to another account");
    let out = env.ok(&["move", &asking, "two"]);
    let home_again = out.split_whitespace().nth(2).unwrap().to_string();
    assert!(!out.contains("Copy to"), "back where the conversation is: no copy and no question\n{out}");
    env.wait_state(&home_again, "idle");
    assert!(!common::conversation_file(&one, &work, &fork).exists());
    assert_eq!(env.meta(&home_again)["account"], "two");
}

#[test]
fn a_session_that_cannot_be_moved() {
    let env = Env::new();
    env.two_accounts();
    let work = env.work_dir();
    // A headless session has no screen for Claude's question.
    let headless = env.start_with(&["new", "-a", "one", "-p", &work, "--headless"], &[]);
    let refused = env.run(&["move", &headless, "two"]);
    assert!(String::from_utf8_lossy(&refused.stderr).contains("headless session"), "{}", String::from_utf8_lossy(&refused.stderr));
    // A session that never got as far as a conversation has nothing to move.
    let broken = env.start_with(&["new", "-a", "one", "-p", &work, "--", "--model", "broken"], &[]);
    env.wait_state(&broken, "error: claude exited");
    let nothing = env.run(&["move", &broken, "two"]);
    assert!(String::from_utf8_lossy(&nothing.stderr).contains("nothing to move"), "{}", String::from_utf8_lossy(&nothing.stderr));
}
