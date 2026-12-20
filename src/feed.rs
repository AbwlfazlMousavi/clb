//! The usage feed: `~/.claude-usage/feed`, a status-line wrapper of the user's that writes each
//! account's 5-hour and 7-day numbers to `<usage_dir>/<account>/<session>.json`, the files clb reads.
//! It sees an account only while that account's status line runs through it, and its installer
//! wraps the accounts that are there when it runs. An account clb takes in later (`clb accounts
//! add`, `show`, `--rescan`) would have no usage, so clb wraps it the same way the installer does:
//! the account's own status line inside the feed (the default account's when it has none), a
//! `settings.json.claude-usage.bak` copy, and a line in the feed's `install.json`, so that the
//! feed's own uninstall puts the status line back.
//!
//! clb does this only when `usage_dir` is the feed's `sessions` folder and the feed is there.

use crate::config::Config;
use crate::util::{expand_tilde, home_dir};
use anyhow::{bail, Context, Result};
use serde_json::{json, Value};
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};

/// What every command the feed's installer writes contains (`feed`, or `feed.py`).
const MARK: &str = "/.claude-usage/feed";
const BACKUP_SUFFIX: &str = ".claude-usage.bak";
/// A status line without its own refresh gets this, as from the installer: an idle session then
/// still reports now and then.
const DEFAULT_REFRESH: u64 = 60;

/// What happened to an account's status line.
#[derive(Debug, PartialEq)]
pub enum Wired {
    /// There is no feed: the usage files come from some other script, or there are none.
    NoFeed,
    /// It runs through the feed already.
    Already,
    /// It runs through the feed now. `before`: the status line it had ("" for none).
    Now { before: String },
    /// It could not be changed.
    Failed(String),
}

impl Wired {
    /// A sentence for the person, when something was done or went wrong.
    pub fn note(&self, name: &str) -> Option<String> {
        match self {
            Wired::Now { .. } => Some(format!(
                "{name}'s status line now goes through the usage feed (~/.claude-usage/feed), so clb shows its usage once a session of it has run (its settings.json is kept as settings.json{BACKUP_SUFFIX})"
            )),
            Wired::Failed(why) => Some(format!("{name}'s status line could not be put through the usage feed, so clb shows no usage for it: {why}")),
            Wired::NoFeed | Wired::Already => None,
        }
    }
}

/// The feed's folder, when the config's `usage_dir` is its `sessions` folder and the feed is there.
pub fn home(cfg: &Config) -> Option<PathBuf> {
    let dir = expand_tilde(cfg.usage_dir.trim_end_matches('/'));
    if dir.file_name()? != "sessions" {
        return None;
    }
    let home = dir.parent()?.to_path_buf();
    (executable(&home.join("feed")) || home.join("feed.py").is_file()).then_some(home)
}

fn executable(path: &Path) -> bool {
    std::fs::metadata(path).map_or(false, |m| m.is_file() && m.permissions().mode() & 0o111 != 0)
}

/// The command that runs the feed, as the installer writes it: the compiled wrapper, else Python
/// with `feed.py`.
fn runner(home: &Path) -> Vec<String> {
    let binary = home.join("feed");
    if executable(&binary) {
        return vec![binary.display().to_string()];
    }
    let tools = "/Library/Developer/CommandLineTools/usr/bin/python3";
    let python = if executable(Path::new(tools)) { tools } else { "/usr/bin/python3" };
    vec![python.to_string(), home.join("feed.py").display().to_string()]
}

fn is_wrapped(command: &str, home: &Path) -> bool {
    command.contains(MARK) || command.contains(&home.join("feed").display().to_string())
}

/// A word for `sh`, quoted the way Python's `shlex.quote` does (the installer's own quoting).
fn quote(word: &str) -> String {
    if word.is_empty() {
        return "''".to_string();
    }
    if word.chars().all(|c| c.is_ascii_alphanumeric() || "@%+=:,./-_".contains(c)) {
        return word.to_string();
    }
    format!("'{}'", word.replace('\'', "'\"'\"'"))
}

/// An account's Claude config folder: its `CLAUDE_CONFIG_DIR`, or `~/.claude` for the default one.
pub fn folder_of(config_dir: &str) -> PathBuf {
    if config_dir.is_empty() {
        home_dir().join(".claude")
    } else {
        PathBuf::from(config_dir.trim_end_matches('/'))
    }
}

fn read_json(path: &Path) -> Result<Option<Value>> {
    match std::fs::read_to_string(path) {
        Ok(text) => {
            let value: Value = serde_json::from_str(&text).with_context(|| format!("{} is not valid JSON; clb left it alone", path.display()))?;
            if !value.is_object() {
                bail!("{} is not a JSON object; clb left it alone", path.display());
            }
            Ok(Some(value))
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e).with_context(|| format!("cannot read {}", path.display())),
    }
}

/// Write a JSON file in place of the old one in one step. `keep_mode`: with the old one's mode
/// (`mode` for a new file); else always `mode`.
fn write_json(path: &Path, value: &Value, mode: u32, keep_mode: bool) -> Result<()> {
    let old = std::fs::metadata(path).ok().filter(|_| keep_mode).map(|m| m.permissions().mode() & 0o777);
    let mode = old.unwrap_or(mode);
    let temporary = path.with_extension(format!("json.{}.tmp", std::process::id()));
    std::fs::write(&temporary, serde_json::to_string_pretty(value)? + "\n").with_context(|| format!("cannot write {}", temporary.display()))?;
    std::fs::set_permissions(&temporary, std::fs::Permissions::from_mode(mode))?;
    std::fs::rename(&temporary, path).with_context(|| format!("cannot write {}", path.display()))?;
    Ok(())
}

/// The status line the default account had before the feed wrapped it (from the install record).
fn default_status_line(home: &Path) -> String {
    let record = read_json(&home.join("install.json")).ok().flatten().unwrap_or_else(|| json!({}));
    let key = home_dir().join(".claude").display().to_string();
    record["folders"][key.as_str()]["command"].as_str().unwrap_or("").to_string()
}

/// Whether an account's status line runs through the feed; `None` when there is no feed.
pub fn wired(cfg: &Config, config_dir: &str) -> Option<bool> {
    let home = home(cfg)?;
    let settings = read_json(&folder_of(config_dir).join("settings.json")).ok().flatten();
    let command = settings.as_ref().and_then(|s| s["statusLine"]["command"].as_str()).unwrap_or("");
    Some(is_wrapped(command, &home))
}

/// How often a running clb looks again whether something took an account's status line out of
/// the feed (`keep_wired`).
const RECHECK_SECS: u64 = 60;

/// Put the shown accounts' status lines back through the feed when something else rewrote their
/// `settings.json` without it (Claude Code's `/statusline`, another tool's installer, a hand edit):
/// the feed then hears nothing from that account, and clb would show its usage as old as the day
/// it happened. Only for a folder the feed's install record still lists, so that after the feed's
/// own uninstall nothing is put back. Looks at most once a minute per process. Returns the
/// accounts it put back.
pub fn keep_wired(cfg: &Config) -> Vec<String> {
    use std::sync::Mutex;
    static LAST: Mutex<u64> = Mutex::new(0);
    let now = crate::util::now_secs();
    {
        let Ok(mut last) = LAST.lock() else { return Vec::new() };
        if *last != 0 && now.saturating_sub(*last) < RECHECK_SECS {
            return Vec::new();
        }
        *last = now;
    }
    rewire(cfg)
}

/// `keep_wired` without its once-a-minute limit.
fn rewire(cfg: &Config) -> Vec<String> {
    let Some(home) = home(cfg) else { return Vec::new() };
    let record = read_json(&home.join("install.json")).ok().flatten().unwrap_or_else(|| json!({}));
    let mut put_back = Vec::new();
    for account in cfg.shown() {
        let folder = folder_of(&account.config_dir);
        if record["folders"].get(folder.display().to_string().as_str()).is_none() {
            continue;
        }
        if wired(cfg, &account.config_dir) != Some(false) {
            continue;
        }
        if matches!(wire_with(&home, &folder), Ok(Wired::Now { .. })) {
            put_back.push(account.name.clone());
        }
    }
    put_back
}

/// Put one account's status line through the feed (nothing when there is no feed, or it does
/// already). Its folder is made when it is not there yet, as for an account that was never used.
pub fn wire(cfg: &Config, config_dir: &str) -> Wired {
    let Some(home) = home(cfg) else { return Wired::NoFeed };
    match wire_with(&home, &folder_of(config_dir)) {
        Ok(done) => done,
        Err(e) => Wired::Failed(format!("{e:#}")),
    }
}

fn wire_with(home: &Path, folder: &Path) -> Result<Wired> {
    let path = folder.join("settings.json");
    let existing = read_json(&path)?;
    let mut settings = existing.clone().unwrap_or_else(|| json!({}));
    let line = settings.get("statusLine").filter(|l| l.is_object()).cloned();
    let had_status_line = line.is_some();
    let mut line = line.unwrap_or_else(|| json!({"type": "command"}));
    let before = line["command"].as_str().unwrap_or("").to_string();
    if is_wrapped(&before, home) {
        return Ok(Wired::Already);
    }
    // Without a status line of its own it gets the default account's, as the user's others have.
    let inner = if before.is_empty() { default_status_line(home) } else { before.clone() };
    let mut command = runner(home).iter().map(|w| quote(w)).collect::<Vec<_>>().join(" ");
    if !inner.is_empty() {
        command = format!("{command} {}", quote(&inner));
    }
    line["type"] = json!("command");
    line["command"] = json!(command);
    let refresh_added = line.get("refreshInterval").is_none();
    if refresh_added {
        line["refreshInterval"] = json!(DEFAULT_REFRESH);
    }
    settings["statusLine"] = line;

    // Written down first, as the installer does, so that its uninstall can always put it back.
    let record_path = home.join("install.json");
    let mut record = read_json(&record_path)?.unwrap_or_else(|| json!({"folders": {}}));
    if !record["folders"].is_object() {
        record["folders"] = json!({});
    }
    record["folders"][folder.display().to_string()] = json!({"command": before, "had_status_line": had_status_line, "refresh_added": refresh_added});
    write_json(&record_path, &record, 0o600, false)?;

    if existing.is_some() {
        let backup = folder.join(format!("settings.json{BACKUP_SUFFIX}"));
        if !backup.exists() {
            std::fs::copy(&path, &backup).with_context(|| format!("cannot keep a copy of {}", path.display()))?;
        }
    } else if !folder.is_dir() {
        std::fs::create_dir_all(folder).with_context(|| format!("cannot create {}", folder.display()))?;
        std::fs::set_permissions(folder, std::fs::Permissions::from_mode(0o700))?;
    }
    write_json(&path, &settings, 0o644, true)?;
    Ok(Wired::Now { before })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A pretend feed in a temporary folder: `<tmp>/.claude-usage/{feed,sessions,install.json}`.
    fn feed() -> (tempfile::TempDir, PathBuf, Config) {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path().join(".claude-usage");
        std::fs::create_dir_all(home.join("sessions")).unwrap();
        std::fs::write(home.join("feed"), "#!/bin/sh\n").unwrap();
        std::fs::set_permissions(home.join("feed"), std::fs::Permissions::from_mode(0o755)).unwrap();
        let default = home_dir().join(".claude").display().to_string();
        std::fs::write(home.join("install.json"), json!({"folders": {default: {"command": "sh ~/.claude/statusline.sh", "had_status_line": true, "refresh_added": true}}}).to_string()).unwrap();
        let cfg = config(&home.join("sessions").display().to_string());
        (dir, home, cfg)
    }

    fn config(usage_dir: &str) -> Config {
        toml::from_str(&format!("usage_dir = {:?}", usage_dir)).unwrap()
    }

    fn settings(folder: &Path) -> Value {
        serde_json::from_str(&std::fs::read_to_string(folder.join("settings.json")).unwrap()).unwrap()
    }

    #[test]
    fn quoted_like_the_installer() {
        assert_eq!(quote("/Users/x/.claude-usage/feed"), "/Users/x/.claude-usage/feed");
        assert_eq!(quote("sh ~/.claude/statusline.sh"), "'sh ~/.claude/statusline.sh'");
        assert_eq!(quote("echo 'hi'"), "'echo '\"'\"'hi'\"'\"''");
        assert_eq!(quote(""), "''");
    }

    #[test]
    fn only_with_the_feed_there() {
        let (_dir, home, cfg) = feed();
        assert_eq!(super::home(&cfg), Some(home.clone()));
        let other = config("/somewhere/usage");
        assert_eq!(super::home(&other), None);
        assert_eq!(wire(&other, "/x/.claude-account-7"), Wired::NoFeed);
        assert_eq!(wired(&other, "/x/.claude-account-7"), None);
        std::fs::remove_file(home.join("feed")).unwrap();
        assert_eq!(super::home(&cfg), None, "no feed in the folder");
    }

    #[test]
    fn a_status_line_of_its_own_is_wrapped_and_written_down() {
        let (dir, home, cfg) = feed();
        let folder = dir.path().join(".claude-account-7");
        std::fs::create_dir(&folder).unwrap();
        let before = r#"{"theme": "auto", "statusLine": {"type": "command", "command": "sh ~/.claude/statusline.sh"}}"#;
        std::fs::write(folder.join("settings.json"), before).unwrap();
        let config_dir = folder.display().to_string();
        assert_eq!(wired(&cfg, &config_dir), Some(false));

        assert_eq!(wire(&cfg, &config_dir), Wired::Now { before: "sh ~/.claude/statusline.sh".into() });
        let now = settings(&folder);
        assert_eq!(now["theme"], "auto", "the rest stays");
        assert_eq!(now["statusLine"], json!({"type": "command", "command": format!("{} 'sh ~/.claude/statusline.sh'", home.join("feed").display()), "refreshInterval": 60}));
        assert_eq!(std::fs::read_to_string(folder.join("settings.json.claude-usage.bak")).unwrap(), before, "the file as it was is kept");
        let record: Value = serde_json::from_str(&std::fs::read_to_string(home.join("install.json")).unwrap()).unwrap();
        assert_eq!(record["folders"][config_dir.as_str()], json!({"command": "sh ~/.claude/statusline.sh", "had_status_line": true, "refresh_added": true}));
        assert_eq!(record["folders"].as_object().unwrap().len(), 2, "the record's other folders stay");
        assert_eq!(std::fs::metadata(home.join("install.json")).unwrap().permissions().mode() & 0o777, 0o600);
        assert_eq!(wired(&cfg, &config_dir), Some(true));

        // Once is enough: the second time changes nothing.
        assert_eq!(wire(&cfg, &config_dir), Wired::Already);
        assert_eq!(settings(&folder), now);
    }

    #[test]
    fn a_new_folder_gets_the_default_accounts_status_line() {
        let (dir, home, cfg) = feed();
        let folder = dir.path().join(".claude-account-8");
        assert_eq!(wire(&cfg, &folder.display().to_string()), Wired::Now { before: String::new() });
        assert_eq!(std::fs::metadata(&folder).unwrap().permissions().mode() & 0o777, 0o700);
        assert_eq!(settings(&folder), json!({"statusLine": {"type": "command", "command": format!("{} 'sh ~/.claude/statusline.sh'", home.join("feed").display()), "refreshInterval": 60}}));
        assert!(!folder.join("settings.json.claude-usage.bak").exists(), "there was nothing to keep");
        let record: Value = serde_json::from_str(&std::fs::read_to_string(home.join("install.json")).unwrap()).unwrap();
        assert_eq!(record["folders"][folder.display().to_string()], json!({"command": "", "had_status_line": false, "refresh_added": true}), "uninstalling takes the status line away again");
        // A refresh of the user's own stays.
        let mine = dir.path().join(".claude-account-9");
        std::fs::create_dir(&mine).unwrap();
        std::fs::write(mine.join("settings.json"), r#"{"statusLine": {"type": "command", "command": "my-line", "refreshInterval": 5}}"#).unwrap();
        wire(&cfg, &mine.display().to_string());
        assert_eq!(settings(&mine)["statusLine"]["refreshInterval"], 5);
        assert_eq!(settings(&mine)["statusLine"]["command"], format!("{} my-line", home.join("feed").display()));
    }

    #[test]
    fn a_status_line_something_rewrote_is_put_back() {
        let (dir, home, _) = feed();
        let wrapped = dir.path().join(".claude-account-3");
        let stripped = dir.path().join(".claude-account-4");
        let never = dir.path().join(".claude-account-5");
        let hidden = dir.path().join(".claude-account-6");
        let plain = r#"{"theme": "dark", "statusLine": {"type": "command", "command": "sh ~/.claude/statusline.sh"}}"#;
        for folder in [&wrapped, &stripped, &never, &hidden] {
            std::fs::create_dir(folder).unwrap();
            std::fs::write(folder.join("settings.json"), plain).unwrap();
        }
        let usage_dir = home.join("sessions").display().to_string();
        let mut text = format!("usage_dir = {usage_dir:?}\n");
        for (name, folder, hide) in [("a", &wrapped, false), ("b", &stripped, false), ("c", &never, false), ("d", &hidden, true)] {
            text += &format!("[[accounts]]\nname = {name:?}\nconfig_dir = {:?}\nusage_key = {name:?}\nhidden = {hide}\n", folder.display().to_string());
        }
        let cfg: Config = toml::from_str(&text).unwrap();
        for folder in [&wrapped, &stripped, &hidden] {
            assert!(matches!(wire(&cfg, &folder.display().to_string()), Wired::Now { .. }));
        }
        assert!(rewire(&cfg).is_empty(), "nothing to do while every status line goes through the feed");

        // Something writes `stripped`'s and `hidden`'s settings again, without the feed.
        let mine = r#"{"theme": "light", "statusLine": {"type": "command", "command": "my-line"}}"#;
        std::fs::write(stripped.join("settings.json"), mine).unwrap();
        std::fs::write(hidden.join("settings.json"), mine).unwrap();
        assert_eq!(rewire(&cfg), vec!["b".to_string()], "only a shown account the feed was installed in");
        let now = settings(&stripped);
        assert_eq!(now["theme"], "light", "the rest of the new settings stays");
        assert_eq!(now["statusLine"]["command"], format!("{} my-line", home.join("feed").display()), "the new status line is the one wrapped");
        assert_eq!(settings(&never)["statusLine"]["command"], "sh ~/.claude/statusline.sh", "a folder the feed was never put in is left alone");
        assert_eq!(settings(&hidden)["statusLine"]["command"], "my-line", "a hidden account is left alone");
        let record: Value = serde_json::from_str(&std::fs::read_to_string(home.join("install.json")).unwrap()).unwrap();
        assert_eq!(record["folders"][stripped.display().to_string()]["command"], "my-line", "uninstalling puts back the new one");
        assert!(rewire(&cfg).is_empty());
    }

    #[test]
    fn a_broken_settings_file_is_left_alone() {
        let (dir, _home, cfg) = feed();
        let folder = dir.path().join(".claude-account-5");
        std::fs::create_dir(&folder).unwrap();
        std::fs::write(folder.join("settings.json"), "{ not json").unwrap();
        let Wired::Failed(why) = wire(&cfg, &folder.display().to_string()) else { panic!("should fail") };
        assert!(why.contains("not valid JSON"), "{why}");
        assert_eq!(std::fs::read_to_string(folder.join("settings.json")).unwrap(), "{ not json");
    }
}
