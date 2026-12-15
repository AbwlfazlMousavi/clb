//! Every Claude account on the Mac from the terminal: listing them, adding one with its own folder
//! and shell command, logging in, and showing or hiding one in clb. A pretend home folder stands in
//! for the real one, and `fake-claude` for the CLI, so no real account or startup file is touched.

mod common;

use common::Env;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::Output;

pub const ZSHRC: &str = "export PATH=\"$HOME/.local/bin:$PATH\"\n\nclaude2() {\n  CLAUDE_CONFIG_DIR=\"$HOME/.claude-account-2\" claude \"$@\"\n}\nalias work='CLAUDE_CONFIG_DIR=~/elsewhere/work-claude claude'\n";

struct Mac {
    env: Env,
    home: tempfile::TempDir,
}

impl Mac {
    fn new() -> Mac {
        let env = Env::new();
        let home = tempfile::tempdir().unwrap();
        std::fs::create_dir(home.path().join(".claude")).unwrap();
        std::fs::create_dir(home.path().join(".claude-account-2")).unwrap();
        std::fs::write(home.path().join(".claude-account-2/logged-out"), "").unwrap();
        std::fs::write(home.path().join(".zshrc"), ZSHRC).unwrap();
        Mac { env, home }
    }

    fn path(&self, rest: &str) -> PathBuf {
        self.home.path().join(rest)
    }

    fn run(&self, args: &[&str]) -> Output {
        self.env
            .command(args)
            .env("HOME", self.home.path())
            .env("SHELL", "/bin/zsh")
            .env_remove("ZDOTDIR")
            .env("FAKE_CLAUDE_EMAIL", "me@example.com")
            .env("FAKE_CLAUDE_LOGINS", self.path("logins.txt"))
            .output()
            .unwrap()
    }

    fn ok(&self, args: &[&str]) -> String {
        let out = self.run(args);
        let text = String::from_utf8_lossy(&out.stdout).to_string();
        assert!(out.status.success(), "clb {args:?} failed:\n{text}\n{}", String::from_utf8_lossy(&out.stderr));
        text
    }

    fn fails(&self, args: &[&str]) -> String {
        let out = self.run(args);
        assert!(!out.status.success(), "clb {args:?} should have failed:\n{}", String::from_utf8_lossy(&out.stdout));
        String::from_utf8_lossy(&out.stderr).to_string()
    }

    fn config(&self) -> String {
        std::fs::read_to_string(self.env.home.path().join("config.toml")).unwrap()
    }
}

/// The row of `clb accounts --all` for one account.
fn row(listing: &str, name: &str) -> String {
    listing.lines().find(|l| l.split_whitespace().nth(1) == Some(name)).unwrap_or_else(|| panic!("no row {name} in:\n{listing}")).to_string()
}

fn mode(path: &Path) -> u32 {
    std::fs::metadata(path).unwrap().permissions().mode() & 0o777
}

#[test]
fn every_account_on_the_mac_is_listed_added_shown_and_hidden() {
    let mac = Mac::new();

    // Every account: the config's (shown), a folder and a shell command clb does not have (hidden).
    let all = mac.ok(&["accounts", "--all"]);
    assert!(all.starts_with("IN CLB  NAME"), "{all}");
    let main = row(&all, "main");
    assert!(main.starts_with("shown") && main.contains(" claude ") && main.contains("~/.claude ") && main.ends_with("logged in · me@example.com · Max 20x"), "{main}");
    assert!(row(&all, "second").contains("never used"), "a folder that is not there");
    let two = row(&all, "claude2");
    assert!(two.starts_with("hidden") && two.contains(" claude2 ") && two.contains("~/.claude-account-2") && two.ends_with("not logged in"), "{two}");
    let work = row(&all, "work");
    assert!(work.starts_with("hidden") && work.contains("~/elsewhere/work-claude") && work.contains("never used"), "{work}");
    // The short list says which ones it leaves out.
    let short = mac.ok(&["accounts"]);
    assert!(short.contains("not shown: claude2, work"), "{short}");

    // A new account under the next free name: its folder, its command in ~/.zshrc, its place in clb.
    let out = mac.ok(&["accounts", "add"]);
    assert!(out.contains("added claude3: its own config folder ~/.claude-account-3"), "{out}");
    assert!(out.contains("the command `claude3` is in ~/.zshrc"), "{out}");
    assert!(out.contains("clb accounts login claude3"), "{out}");
    assert_eq!(mode(&mac.path(".claude-account-3")), 0o700);
    let zshrc = std::fs::read_to_string(mac.path(".zshrc")).unwrap();
    assert!(zshrc.starts_with(ZSHRC), "no line of the file is changed:\n{zshrc}");
    assert!(
        zshrc.ends_with("# >>> clb accounts >>>\n# Commands for Claude accounts, written by `clb accounts add`: each runs claude with its own config folder.\nclaude3() { CLAUDE_CONFIG_DIR=\"$HOME/.claude-account-3\" claude \"$@\"; }\n# <<< clb accounts <<<\n"),
        "{zshrc}"
    );
    assert_eq!(std::fs::read_to_string(mac.env.home.path().join("zshrc.before-clb")).unwrap(), ZSHRC, "the file as it was is kept");
    assert!(mac.config().contains(&format!("name = \"claude3\"\nconfig_dir = \"{}\"", mac.path(".claude-account-3").display())));
    let all = mac.ok(&["accounts", "--all"]);
    assert!(row(&all, "claude3").starts_with("shown") && row(&all, "claude3").contains(" claude3 "), "{all}");
    assert!(mac.config().contains("TESTTOKEN-secret") && mac.config().contains("chat_id = 42"), "nothing else in the config changed");

    // Names and folders that are taken already.
    assert!(mac.fails(&["accounts", "add", "claude2"]).contains("claude2 is a Claude account on this Mac already"));
    assert!(mac.fails(&["accounts", "add", "main"]).contains("there is already an account named main"));
    assert!(mac.fails(&["accounts", "add", "sh"]).contains("`sh` is a command already"));
    assert!(mac.fails(&["accounts", "add", "7up"]).contains("cannot be an account's name"));
    assert!(mac.fails(&["accounts", "add", "x", "--dir", &mac.path(".claude-account-3").display().to_string()]).contains("is the folder of the account claude3 already"));
    assert!(mac.fails(&["accounts", "add", "x", "--dir", "~/.claude"]).contains("default account"));

    // A name and folder of one's own, without a shell command.
    let out = mac.ok(&["accounts", "add", "w2", "--dir", &mac.path("elsewhere/w2").display().to_string(), "--no-command"]);
    assert!(out.contains("added w2: its own config folder ~/elsewhere/w2") && out.contains("no shell command was written"), "{out}");
    assert!(!std::fs::read_to_string(mac.path(".zshrc")).unwrap().contains("w2()"));

    // Hidden: no line in `clb accounts`, and no new session under it.
    let out = mac.ok(&["accounts", "hide", "claude3"]);
    assert!(out.contains("claude3 is hidden in clb"), "{out}");
    assert!(mac.config().contains("usage_key = \"claude-account-3\"\nhidden = true"), "{}", mac.config());
    let short = mac.ok(&["accounts"]);
    assert!(!short.lines().any(|l| l.starts_with("claude3 ")) && short.contains("not shown: claude3, claude2, work"), "{short}");
    assert!(mac.fails(&["new", "-a", "claude3", "-p", &mac.env.work_dir()]).contains("the account claude3 is hidden in clb"));
    assert!(row(&mac.ok(&["accounts", "--all"]), "claude3").starts_with("hidden"));
    let doctor = mac.run(&["doctor"]);
    assert!(String::from_utf8_lossy(&doctor.stdout).contains("1 hidden: `clb accounts --all`"));

    // Shown again; and an account clb did not have is added to it by showing it.
    mac.ok(&["accounts", "show", "claude3"]);
    assert!(!mac.config().contains("hidden = true"));
    assert!(mac.ok(&["accounts"]).lines().any(|l| l.starts_with("claude3 ")));
    assert!(mac.ok(&["accounts", "show", "claude2"]).contains("claude2 is shown in clb"));
    let short = mac.ok(&["accounts"]);
    let names: Vec<&str> = short.lines().take_while(|l| !l.is_empty()).map(|l| l.split_whitespace().next().unwrap()).collect();
    assert_eq!(names, ["main", "second", "claude3", "w2", "claude2"], "{short}");
    assert!(mac.ok(&["accounts", "hide", "work"]).contains("work is not in clb"));

    // Logging in runs Claude's own login for that folder; one that was never used gets its folder.
    let out = mac.ok(&["accounts", "login", "claude2"]);
    assert!(out.contains("claude2: logged in · me@example.com · Max 20x"), "{out}");
    let out = mac.ok(&["accounts", "login", "work"]);
    assert!(out.contains("it is not shown in clb yet: `clb accounts show work`"), "{out}");
    assert!(mac.path("elsewhere/work-claude").is_dir());
    let logins = std::fs::read_to_string(mac.path("logins.txt")).unwrap();
    assert_eq!(logins, format!("{}\n{}\n", mac.path(".claude-account-2").display(), mac.path("elsewhere/work-claude").display()));
    assert!(mac.fails(&["accounts", "login", "nobody"]).contains("no Claude or Codex account named \"nobody\""));
}

#[test]
fn a_second_new_account_goes_into_the_same_block() {
    let mac = Mac::new();
    mac.ok(&["accounts", "add"]);
    mac.ok(&["accounts", "add", "claude-work"]);
    let zshrc = std::fs::read_to_string(mac.path(".zshrc")).unwrap();
    assert_eq!(zshrc.matches("# >>> clb accounts >>>").count(), 1);
    assert!(zshrc.contains("claude3() { CLAUDE_CONFIG_DIR=\"$HOME/.claude-account-3\" claude \"$@\"; }\nclaude-work() { CLAUDE_CONFIG_DIR=\"$HOME/.claude-account-work\" claude \"$@\"; }\n# <<< clb accounts <<<"), "{zshrc}");
    // Both are commands of their accounts now.
    let all = mac.ok(&["accounts", "--all"]);
    assert!(row(&all, "claude3").contains(" claude3 ") && row(&all, "claude-work").contains(" claude-work "), "{all}");
    // The next free name skips both.
    mac.ok(&["accounts", "add"]);
    assert!(mac.path(".claude-account-4").is_dir());
}

/// With the usage feed installed (`~/.claude-usage/feed`, its `sessions` folder as `usage_dir`),
/// an account clb takes in gets its status line put through the feed, as the feed's installer does
/// for the accounts it finds; otherwise clb would never have its usage.
#[test]
fn an_account_taken_in_gets_its_usage_through_the_feed() {
    let mac = Mac::new();
    let feed = mac.path(".claude-usage");
    std::fs::create_dir_all(feed.join("sessions")).unwrap();
    std::fs::write(feed.join("feed"), "#!/bin/sh\n").unwrap();
    std::fs::set_permissions(feed.join("feed"), std::fs::Permissions::from_mode(0o755)).unwrap();
    let main = mac.path(".claude").display().to_string();
    std::fs::write(feed.join("install.json"), format!(r#"{{"folders": {{"{main}": {{"command": "sh ~/.claude/statusline.sh", "had_status_line": true, "refresh_added": true}}}}}}"#)).unwrap();
    let wrapped = format!("{} 'sh ~/.claude/statusline.sh'", feed.join("feed").display());
    std::fs::write(mac.path(".claude/settings.json"), format!(r#"{{"statusLine": {{"type": "command", "command": "{wrapped}", "refreshInterval": 60}}}}"#)).unwrap();
    let config = mac.config();
    let usage_line = config.lines().find(|l| l.starts_with("usage_dir")).unwrap().to_string();
    std::fs::write(mac.env.home.path().join("config.toml"), config.replace(&usage_line, &format!("usage_dir = \"{}\"", feed.join("sessions").display()))).unwrap();
    let settings = |folder: &str| -> serde_json::Value { serde_json::from_str(&std::fs::read_to_string(mac.path(folder).join("settings.json")).unwrap()).unwrap() };

    // A new account gets the default account's status line, through the feed.
    let out = mac.ok(&["accounts", "add"]);
    assert!(out.contains("claude3's status line now goes through the usage feed"), "{out}");
    assert_eq!(settings(".claude-account-3")["statusLine"], serde_json::json!({"type": "command", "command": wrapped, "refreshInterval": 60}));

    // One that has a status line of its own, unwrapped (as an account made after the feed was
    // installed has): the doctor says so, and showing it puts it through, its own line inside.
    std::fs::write(mac.path(".claude-account-2/settings.json"), r#"{"theme": "auto", "statusLine": {"type": "command", "command": "sh ~/.claude/statusline.sh"}}"#).unwrap();
    mac.ok(&["accounts", "show", "claude2"]);
    assert_eq!(settings(".claude-account-2")["statusLine"]["command"], wrapped);
    assert_eq!(settings(".claude-account-2")["theme"], "auto");
    assert!(mac.path(".claude-account-2/settings.json.claude-usage.bak").exists());
    let record = std::fs::read_to_string(feed.join("install.json")).unwrap();
    assert!(record.contains(&mac.path(".claude-account-2").display().to_string()) && record.contains(&mac.path(".claude-account-3").display().to_string()), "{record}");

    std::fs::write(mac.path(".claude-account-2/settings.json"), r#"{"statusLine": {"type": "command", "command": "sh ~/.claude/statusline.sh"}}"#).unwrap();
    let doctor = String::from_utf8_lossy(&mac.run(&["doctor"]).stdout).to_string();
    assert!(doctor.contains("account claude2: its status line does not go through the usage feed"), "{doctor}");
    assert!(!doctor.contains("account main: its status line") && !doctor.contains("account claude3: its status line"), "{doctor}");
    let out = mac.ok(&["accounts", "show", "claude2"]);
    assert!(out.contains("claude2 is shown in clb") && out.contains("now goes through the usage feed"), "{out}");
    let doctor = String::from_utf8_lossy(&mac.run(&["doctor"]).stdout).to_string();
    assert!(!doctor.contains("account claude2: its status line"), "{doctor}");
    // Once is enough.
    let out = mac.ok(&["accounts", "show", "claude2"]);
    assert!(!out.contains("usage feed"), "{out}");
}

#[test]
fn codex_accounts_use_their_own_home_login_and_terminal() {
    let mac = Mac::new();
    let bin = mac.path("fake-codex");
    std::fs::write(&bin, r#"#!/bin/sh
set -eu
case "$*" in
  login) touch "$CODEX_HOME/ok" ;;
  "login status") test -f "$CODEX_HOME/ok" ;;
  "--no-alt-screen --ask-for-approval never resume --last") echo ready > "$CODEX_HOME/started"; exec sleep 30 ;;
  *) exit 2 ;;
esac
"#).unwrap();
    std::fs::set_permissions(&bin, std::fs::Permissions::from_mode(0o700)).unwrap();
    std::fs::write(mac.env.home.path().join("config.toml"), format!("codex_bin = {:?}\n{}", bin, mac.config())).unwrap();
    std::fs::create_dir(mac.path(".codex")).unwrap();
    mac.ok(&["accounts", "show", "codex"]);
    mac.ok(&["accounts", "add", "--provider", "codex"]);
    assert!(mac.config().contains("provider = \"codex\""));
    assert!(std::fs::read_to_string(mac.path(".zshrc")).unwrap().contains("CODEX_HOME=\"$HOME/.codex-account-2\" codex"));
    mac.ok(&["accounts", "login", "codex2"]);
    let list = mac.ok(&["accounts", "--all"]);
    assert!(row(&list, "codex").contains("not logged in"));
    assert!(row(&list, "codex2").ends_with("logged in"));
    mac.ok(&["accounts", "hide", "codex2"]);
    mac.fails(&["new", "-a", "codex2", "-p", &mac.env.work_dir()]);
    mac.ok(&["accounts", "show", "codex2"]);
    mac.fails(&["accounts", "headless", "codex2", "on"]);
    mac.fails(&["accounts", "auto-approve", "main", "on"]);
    assert!(mac.ok(&["accounts", "auto-approve", "codex2"]).contains("is off"));
    mac.ok(&["accounts", "auto-approve", "codex2", "on"]);
    assert!(mac.ok(&["accounts", "auto-approve", "codex2"]).contains("is on"));
    assert!(mac.ok(&["accounts", "auto-approve", "codex"]).contains("is off"));
    let id = mac.env.start_with(&["new", "-a", "codex2", "-p", &mac.env.work_dir(), "--continue"], &[]);
    mac.env.wait_state(&id, "running");
    for _ in 0..50 {
        if mac.path(".codex-account-2/started").exists() {
            mac.ok(&["accounts", "auto-approve", "codex2", "off"]);
            assert!(!mac.config().contains("auto_approve"));
            return;
        }
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
    panic!("Codex did not start in its own home");
}
