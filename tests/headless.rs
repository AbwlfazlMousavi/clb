//! Headless sessions end to end: `claude -p` in its streaming mode under clb's runner, in a tmux
//! pane like every other session. `fake-claude -p` stands in for the CLI.

mod common;

use common::{pid_alive, Env};
use serde_json::Value;
use std::time::{Duration, Instant};

fn args_of(started: &Value) -> Vec<String> {
    started["args"].as_array().unwrap().iter().map(|a| a.as_str().unwrap().to_string()).collect()
}

/// Wait until the screen of a session shows `wanted`.
fn wait_screen(env: &Env, id: &str, wanted: &str) -> String {
    let deadline = Instant::now() + Duration::from_secs(15);
    loop {
        let screen = env.ok(&["screen", id]);
        if screen.contains(wanted) {
            return screen;
        }
        assert!(Instant::now() < deadline, "the screen of {id} does not show {wanted:?}:\n{screen}");
        std::thread::sleep(Duration::from_millis(150));
    }
}

fn start_headless(env: &Env, extra: &[&str]) -> String {
    let work = env.work_dir();
    let mut args = vec!["new", "-a", "main", "-p", work.as_str(), "--headless"];
    args.extend_from_slice(extra);
    env.start_with(&args, &[])
}

#[test]
fn a_headless_session_takes_prompts_and_reports_each_turn() {
    let env = Env::new();
    let out = env.ok(&["new", "-a", "main", "-p", &env.work_dir(), "--headless", "--name", "api work", "--prompt", "hello there"]);
    assert!(out.contains("(headless)"), "{out}");
    let id = out.split_whitespace().nth(1).unwrap().to_string();
    env.wait_result(&id, "echo: hello there");
    env.wait_state(&id, "idle");

    let started = env.started();
    let args = args_of(&started);
    for flag in ["-p", "--verbose", "--replay-user-messages", "--settings", "--session-id"] {
        assert!(args.iter().any(|a| a == flag), "{flag} in {args:?}");
    }
    for (flag, value) in [("--input-format", "stream-json"), ("--output-format", "stream-json"), ("--permission-prompt-tool", "stdio"), ("--name", "api work")] {
        let at = args.iter().position(|a| a == flag).unwrap_or_else(|| panic!("{flag} in {args:?}"));
        assert_eq!(args[at + 1], value);
    }
    assert_eq!(started["clb_session"], id.as_str());
    assert_eq!(started["classic"], Value::Null, "the classic renderer is for Claude's window only");
    assert_eq!(env.meta(&id)["headless"], true);

    // More prompts: sent through the runner, answered, shown on its screen.
    assert_eq!(env.ok(&["send", &id, "and", "more"]).trim(), "sent");
    env.wait_result(&id, "echo: and more");
    let screen = wait_screen(&env, &id, "● echo: and more");
    assert!(screen.contains("❯ and more"), "{screen}");
    assert!(screen.contains("■ done"), "{screen}");
    assert!(screen.contains('$'), "what the turn cost: {screen}");
    let log = String::from_utf8_lossy(&env.typed()).to_string();
    assert!(log.contains(r#""type":"user""#) && log.contains("and more"), "{log}");

    // The name is the one given; the runner's events are in the session's file.
    assert_eq!(env.name(&id), "api work");
    let events = env.events(&id);
    assert!(events.iter().any(|e| e["src"] == "run" && e["event"] == "Ready"));
    assert!(events.iter().any(|e| e["src"] == "run" && e["event"] == "Prompt" && e["payload"]["prompt"] == "and more"));
    let listing = env.ok(&["ls"]);
    assert!(listing.contains("echo: and more"), "{listing}");

    // What only Claude's window has is refused plainly.
    let up = env.run(&["key", &id, "up"]);
    assert!(!up.status.success());
    assert!(String::from_utf8_lossy(&up.stderr).contains("headless"), "{}", String::from_utf8_lossy(&up.stderr));
    let shell = env.run(&["send", &id, "!ls"]);
    assert!(!shell.status.success());
    assert!(String::from_utf8_lossy(&shell.stderr).contains("interactive session"));
    assert!(!env.run(&["hints", &id, "/"]).status.success());
}

#[test]
fn a_print_flag_makes_a_session_headless_and_the_runners_flags_are_its_own() {
    let env = Env::new();
    let id = env.start_with(&["new", "-a", "main", "-p", &env.work_dir(), "--", "-p", "--model", "haiku"], &[]);
    env.wait_state(&id, "idle");
    assert_eq!(env.meta(&id)["headless"], true);
    let args = args_of(&env.started());
    assert_eq!(args.iter().filter(|a| *a == "-p").count(), 1, "{args:?}");
    assert_eq!(args[args.iter().position(|a| a == "--model").unwrap() + 1], "haiku");

    let work = env.work_dir();
    for refused in [
        vec!["new", "-a", "main", "-p", work.as_str(), "--", "-p", "--output-format", "json"],
        vec!["new", "-a", "main", "-p", work.as_str(), "--prompt", "hi"],
        vec!["new", "-a", "main", "-p", work.as_str(), "--headless", "--pick"],
    ] {
        let out = env.run(&refused);
        assert!(!out.status.success(), "{refused:?} was taken");
    }
}

#[test]
fn a_permission_prompt_is_answered_from_clb() {
    let env = Env::new();
    let id = start_headless(&env, &[]);
    env.wait_state(&id, "idle");

    env.ok(&["send", &id, "perm"]);
    env.wait_state(&id, "waiting: permission");
    let screen = wait_screen(&env, &id, "Do you want to proceed?");
    assert!(screen.contains("rm -rf build"), "{screen}");
    assert!(screen.contains("Yes, and don't ask again: Bash(rm -rf build)"), "{screen}");
    // Text is refused while it waits, as in Claude's window.
    let refused = env.run(&["send", &id, "oops"]);
    assert_eq!(refused.status.code(), Some(2));
    assert!(env.ok(&["choose", &id, "1"]).contains("picked: Yes"));
    env.wait_result(&id, "permission allowed");
    env.wait_state(&id, "idle");

    // The second choice keeps the rule Claude suggested.
    env.ok(&["send", &id, "perm"]);
    env.wait_state(&id, "waiting: permission");
    env.ok(&["key", &id, "2"]);
    env.wait_result(&id, "permission allowed (and kept the rule)");

    // Esc refuses, and the turn stops there.
    env.ok(&["send", &id, "perm"]);
    env.wait_state(&id, "waiting: permission");
    env.ok(&["key", &id, "esc"]);
    env.wait_state(&id, "idle");
    wait_screen(&env, &id, "■ stopped");
    assert!(env.events(&id).iter().any(|e| e["src"] == "run" && e["event"] == "Result" && e["payload"]["interrupted"] == true));

    // A question has no dialog here: Claude is told to decide itself.
    env.ok(&["send", &id, "ask"]);
    env.wait_result(&id, "decided myself");
}

#[test]
fn cancel_stops_a_running_turn_and_a_waiting_prompt_follows() {
    let env = Env::new();
    let id = start_headless(&env, &[]);
    env.wait_state(&id, "idle");
    env.ok(&["send", &id, "slow"]);
    env.wait_state(&id, "busy");
    assert!(env.ok(&["send", &id, "next thing"]).contains("queued"));
    assert!(env.ok(&["cancel", &id]).contains("stopped the running turn"));
    wait_screen(&env, &id, "■ stopped");
    // The stopped turn is not an error, and the prompt that waited runs next.
    env.wait_result(&id, "echo: next thing");
    env.wait_state(&id, "idle");
    assert!(env.ok(&["cancel", &id]).contains("nothing is running"));

    // A failed turn is an error with Claude's reason.
    env.ok(&["send", &id, "fail"]);
    env.wait_state(&id, "error");
    assert!(env.ok(&["ls"]).contains("Credit balance is too low"));
    env.ok(&["send", &id, "after"]);
    env.wait_result(&id, "echo: after");
}

#[test]
fn mode_and_model_are_changed_by_claude_itself() {
    let env = Env::new();
    let id = start_headless(&env, &[]);
    env.wait_state(&id, "idle");
    env.ok(&["send", &id, "hi"]);
    env.wait_result(&id, "echo: hi");
    assert_eq!(env.ok(&["mode", &id, "--show"]).trim(), "manual mode");
    assert!(env.ok(&["mode", &id]).contains("accept edits"));
    assert!(env.ok(&["mode", &id]).contains("plan mode"));
    assert_eq!(env.ok(&["mode", &id, "--show"]).trim(), "plan mode");
    let log = String::from_utf8_lossy(&env.typed()).to_string();
    assert!(log.contains(r#""subtype":"set_permission_mode""#), "{log}");

    assert!(env.ok(&["model", &id, "sonnet"]).contains("claude-sonnet-fake"));
    assert_eq!(env.ok(&["model", &id]).trim(), "claude-sonnet-fake");
    let bad = env.run(&["model", &id, "bad"]);
    assert!(!bad.status.success());
    assert!(String::from_utf8_lossy(&bad.stderr).contains("unknown model"), "{}", String::from_utf8_lossy(&bad.stderr));
}

#[test]
fn close_and_resume_keep_a_session_headless() {
    let env = Env::new();
    let id = start_headless(&env, &["--prompt", "remember 42"]);
    env.wait_result(&id, "echo: remember 42");
    let pid = env.pane_pid(&id);
    assert_eq!(env.ok(&["close", &id]).trim(), format!("{id}: closed"));
    assert!(!pid_alive(pid));
    assert_eq!(env.state(&id), "ended");
    let events = env.events(&id);
    assert!(events.iter().any(|e| e["src"] == "run" && e["event"] == "Exit"), "the runner saw Claude leave");
    assert!(events.iter().any(|e| e["event"] == "SessionEnd"), "Claude left by itself, its input closed");
    let conversation = args_of(&env.started());
    let conversation = conversation[conversation.iter().position(|a| a == "--session-id").unwrap() + 1].clone();

    let _ = std::fs::remove_file(env.work.path().join(".fake-claude.start"));
    let out = env.ok(&["resume", &id]);
    let new_id = out.split_whitespace().nth(2).unwrap().to_string();
    env.wait_state(&new_id, "idle");
    assert_eq!(env.meta(&new_id)["headless"], true);
    let args = args_of(&env.started());
    assert_eq!(args[args.iter().position(|a| a == "--resume").unwrap() + 1], conversation);
    assert_eq!(args.iter().filter(|a| *a == "-p").count(), 1, "{args:?}");
    env.ok(&["send", &new_id, "again"]);
    env.wait_result(&new_id, "echo: again");
}

#[test]
fn an_account_can_start_all_its_sessions_headless() {
    let env = Env::new();
    assert!(env.ok(&["accounts", "headless", "second"]).contains("interactive"));
    assert!(env.ok(&["accounts", "headless", "second", "on"]).contains("headless"));
    let config = std::fs::read_to_string(env.home.path().join("config.toml")).unwrap();
    assert!(config.contains("headless = true"), "{config}");
    assert!(env.ok(&["accounts", "headless", "second"]).contains("headless (claude -p)"));
    let id = env.start_with(&["new", "-a", "second", "-p", &env.work_dir()], &[]);
    env.wait_state(&id, "idle");
    assert_eq!(env.meta(&id)["headless"], true);
    assert!(args_of(&env.started()).iter().any(|a| a == "-p"));
    env.ok(&["close", &id]);

    env.ok(&["accounts", "headless", "second", "off"]);
    let config = std::fs::read_to_string(env.home.path().join("config.toml")).unwrap();
    assert!(!config.contains("headless = true"), "{config}");
    let _ = std::fs::remove_file(env.work.path().join(".fake-claude.start"));
    let id = env.start_with(&["new", "-a", "second", "-p", &env.work_dir()], &[]);
    env.wait_state(&id, "idle");
    assert_eq!(env.meta(&id)["headless"], false);
    assert!(!args_of(&env.started()).iter().any(|a| a == "-p"));
}

#[test]
fn a_line_typed_into_the_pane_is_a_prompt() {
    let env = Env::new();
    let id = start_headless(&env, &[]);
    env.wait_state(&id, "idle");
    let pane = format!("=clb-{id}:");
    env.tmux(&["send-keys", "-t", &pane, "-l", "typed by hand"]);
    env.tmux(&["send-keys", "-t", &pane, "Enter"]);
    env.wait_result(&id, "echo: typed by hand");

    // While a question is open, a typed number answers it.
    env.ok(&["send", &id, "perm"]);
    env.wait_state(&id, "waiting: permission");
    env.tmux(&["send-keys", "-t", &pane, "-l", "1"]);
    env.tmux(&["send-keys", "-t", &pane, "Enter"]);
    env.wait_result(&id, "permission allowed");
}
