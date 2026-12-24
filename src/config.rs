use crate::paths::Paths;
use crate::tmux::Tmux;
use anyhow::{anyhow, bail, Context, Result};
use serde::{Deserialize, Serialize};
use std::os::unix::fs::PermissionsExt;
use std::path::Path;

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Default, Copy, clap::ValueEnum)]
#[serde(rename_all = "lowercase")]
pub enum Provider {
    #[default]
    Claude,
    Codex,
}

impl Provider {
    pub fn bin(&self) -> &'static str {
        match self { Self::Claude => "claude", Self::Codex => "codex" }
    }
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Default)]
pub struct Account {
    #[serde(default)]
    pub provider: Provider,
    /// The name used everywhere in clb (`clb new --account <name>`).
    pub name: String,
    /// The Claude config folder. Empty = the default account, started with CLAUDE_CONFIG_DIR unset.
    #[serde(default)]
    pub config_dir: String,
    /// The folder name under the usage directory that holds this account's usage numbers.
    #[serde(default)]
    pub usage_key: String,
    /// Not shown in clb: no card, not offered for a new session, and `clb new` refuses it. Its
    /// sessions that are already running keep running and stay listed. (`clb accounts hide`)
    #[serde(default)]
    pub hidden: bool,
    /// Its sessions run headless (`claude -p`): for an account whose plan pays for nothing else,
    /// such as an API credit that covers the Agent SDK and `claude -p` only. (`clb accounts headless`)
    #[serde(default)]
    pub headless: bool,
    /// Start Codex with --ask-for-approval never, preserving its sandbox.
    #[serde(default)]
    pub auto_approve: bool,
}

/// The lines of one `[[accounts]]` block in the config file.
fn account_block(a: &Account) -> String {
    let mut block = format!(
        "[[accounts]]\nname = {}\nconfig_dir = {}\nusage_key = {}\n",
        toml_str(&a.name),
        toml_str(&a.config_dir),
        toml_str(&a.usage_key)
    );
    if a.provider == Provider::Codex { block.push_str("provider = \"codex\"\n"); }
    if a.auto_approve { block.push_str("auto_approve = true\n"); }
    if a.hidden {
        block.push_str("hidden = true\n");
    }
    if a.headless {
        block.push_str("headless = true\n");
    }
    block
}

#[derive(Serialize, Deserialize, Clone, Debug, Default)]
pub struct Telegram {
    #[serde(default)]
    pub token: String,
    #[serde(default)]
    pub chat_id: i64,
    #[serde(default)]
    pub proxy: String,
    /// Only for tests: another base URL instead of https://api.telegram.org.
    #[serde(default)]
    pub api_base: String,
}

#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct Config {
    #[serde(default = "default_claude")]
    pub claude_bin: String,
    #[serde(default = "default_codex")]
    pub codex_bin: String,
    #[serde(default = "default_tmux")]
    pub tmux_bin: String,
    #[serde(default = "default_usage")]
    pub usage_dir: String,
    #[serde(default = "default_max")]
    pub max_sessions: usize,
    #[serde(default = "default_cols")]
    pub cols: u16,
    #[serde(default = "default_rows")]
    pub rows: u16,
    #[serde(default)]
    pub attach_wrapper: String,
    /// Start sessions in Claude's classic screen mode, where the whole conversation stays in the
    /// terminal's scrollback (see `launch::session_argv`).
    #[serde(default = "default_true")]
    pub scrollback: bool,
    /// A second machine whose CPU, memory and GPU the page shows next to this Mac's: its ssh name
    /// (empty: none), the name to show it under, its memory in GB when ssh lands in a container
    /// that cannot see it (0: what the machine says), and a capacity file its host writes.
    #[serde(default)]
    pub remote_host: String,
    #[serde(default)]
    pub remote_name: String,
    #[serde(default)]
    pub remote_ram_gb: u32,
    #[serde(default)]
    pub remote_capacity_file: String,
    #[serde(default)]
    pub accounts: Vec<Account>,
    #[serde(default)]
    pub telegram: Telegram,
}

fn default_true() -> bool {
    true
}

fn default_codex() -> String {
    let home = crate::util::home_dir();
    let local = home.join(".local/bin/codex");
    std::iter::once(local).chain(std::env::split_paths(&std::env::var_os("PATH").unwrap_or_default())
        .filter(|p| p.is_absolute()).map(|p| p.join("codex")))
        .find(|p| p.is_file()).unwrap_or_else(|| "/opt/homebrew/bin/codex".into()).display().to_string()
}
fn default_claude() -> String {
    crate::util::home_dir().join(".local/bin/claude").display().to_string()
}
fn default_tmux() -> String {
    for candidate in ["/opt/homebrew/bin/tmux", "/usr/local/bin/tmux"] {
        if Path::new(candidate).exists() {
            return candidate.to_string();
        }
    }
    "tmux".to_string()
}
fn default_usage() -> String {
    crate::util::home_dir().join(".clb/usage").display().to_string()
}
/// The highest `max_sessions` the page offers to set (each session is a Claude process of its own).
pub const MAX_SESSIONS_CEILING: usize = 500;

fn default_max() -> usize {
    12
}
fn default_cols() -> u16 {
    80
}
fn default_rows() -> u16 {
    40
}

fn toml_str(s: &str) -> String {
    format!("\"{}\"", s.replace('\\', "\\\\").replace('"', "\\\""))
}

impl Config {
    /// The text of a new config file, with comments.
    pub fn template(accounts: &[Account], attach_wrapper: &str) -> String {
        let mut out = String::new();
        out.push_str("# clb configuration. Keep this file private (mode 0600): it holds the Telegram bot token.\n\n");
        out.push_str(&format!("claude_bin = {}\n", toml_str(&default_claude())));
        out.push_str(&format!("tmux_bin = {}\n", toml_str(&default_tmux())));
        out.push_str("# Where a status-line script of yours writes each account's usage numbers (read only; see the README).\n");
        out.push_str(&format!("usage_dir = {}\n", toml_str(&default_usage())));
        out.push_str("# The most sessions that may be alive at once.\n");
        out.push_str(&format!("max_sessions = {}\n", default_max()));
        out.push_str("# Size of a session's screen while no terminal is attached (what Telegram shows).\n");
        out.push_str(&format!("cols = {}\nrows = {}\n", default_cols(), default_rows()));
        out.push_str("# A program to run `clb attach` through in Apple Terminal (for example one that shapes right-to-left text). Empty = none.\n");
        out.push_str(&format!("attach_wrapper = {}\n", toml_str(attach_wrapper)));
        out.push_str("# true: sessions start in Claude's classic screen mode, where the whole conversation stays in the\n");
        out.push_str("# terminal's scrollback, so the page and the bot can show every earlier line. false: Claude chooses\n");
        out.push_str("# (its full-screen mode keeps the conversation inside Claude; clb then scrolls it with Claude's keys).\n");
        out.push_str("scrollback = true\n");
        out.push_str("# A second machine to show next to this Mac (CPU, memory, GPU), asked over ssh with one short\n");
        out.push_str("# read-only command every 20 seconds. remote_host = its ssh name (\"\" = none).\n");
        out.push_str("remote_host = \"\"\n");
        out.push_str("remote_name = \"\"\n");
        out.push_str("# Its memory in GB, when ssh lands in a container that cannot see it (0 = what it says).\n");
        out.push_str("remote_ram_gb = 0\n");
        out.push_str("# A file on it with lines such as LOAD1=…, MEM_AVAIL_GB=…, STATE=…, WHY=\"…\" (\"\" = none).\n");
        out.push_str("remote_capacity_file = \"\"\n");
        out.push_str("\n# Accounts, in the order they are shown everywhere. config_dir = \"\" is the default account\n");
        out.push_str("# (started with CLAUDE_CONFIG_DIR unset). clb never picks or switches accounts by itself.\n");
        out.push_str("# hidden = true leaves an account out of clb (`clb accounts hide <name>`; `clb accounts --all` lists them all).\n");
        for a in accounts {
            out.push('\n');
            out.push_str(&account_block(a));
        }
        out.push_str("\n[telegram]\n");
        out.push_str("# The token from @BotFather. Put it here yourself and never share it.\n");
        out.push_str("token = \"\"\n");
        out.push_str("# Set by `clb pair`. Only this chat can use the bot.\n");
        out.push_str("chat_id = 0\n");
        out.push_str("# Optional proxy to reach Telegram: \"socks5://127.0.0.1:1080\" or \"http://127.0.0.1:8080\".\n");
        out.push_str("proxy = \"\"\n");
        out
    }

    pub fn load(paths: &Paths) -> Result<Config> {
        let path = paths.config();
        let text = std::fs::read_to_string(&path)
            .with_context(|| format!("cannot read {} (run `clb init` first)", path.display()))?;
        let cfg: Config = toml::from_str(&text).with_context(|| format!("{} is not valid", path.display()))?;
        let mut seen = std::collections::HashSet::new();
        for a in &cfg.accounts {
            if a.auto_approve && a.provider != Provider::Codex {
                bail!("auto_approve is only available for Codex accounts ({})", a.name);
            }
            if a.provider == Provider::Codex && (!Path::new(&a.config_dir).is_absolute() || a.headless) {
                bail!("Codex account {} requires an absolute config_dir and interactive mode", a.name);
            }
            if a.name.is_empty() || !a.name.chars().all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_') {
                bail!("account name {:?} in {} must be letters, digits, - or _", a.name, path.display());
            }
            if !seen.insert(a.name.clone()) {
                bail!("account name {:?} appears twice in {}", a.name, path.display());
            }
        }
        Ok(cfg)
    }

    /// True when only the owner can read the config file.
    pub fn is_private(paths: &Paths) -> bool {
        std::fs::metadata(paths.config())
            .map(|m| m.permissions().mode() & 0o077 == 0)
            .unwrap_or(false)
    }

    /// The most sessions that may run at once: the `max_sessions` line at the top of the config
    /// file (before the first `[table]`), keeping everything else (comments too).
    pub fn set_max_sessions(paths: &Paths, max: usize) -> Result<()> {
        if !(1..=MAX_SESSIONS_CEILING).contains(&max) {
            bail!("the most sessions at once is a number from 1 to {MAX_SESSIONS_CEILING}");
        }
        let path = paths.config();
        let text = std::fs::read_to_string(&path)?;
        let mut lines: Vec<String> = text.lines().map(str::to_string).collect();
        let first_table = lines.iter().position(|l| l.trim().starts_with('[')).unwrap_or(lines.len());
        let line = format!("max_sessions = {max}");
        match lines[..first_table].iter().position(|l| l.trim().strip_prefix("max_sessions").map_or(false, |rest| rest.trim_start().starts_with('='))) {
            Some(at) => lines[at] = line,
            None => lines.insert(first_table, line),
        }
        let text = lines.join("\n") + "\n";
        // Never leave a config that cannot be read.
        toml::from_str::<Config>(&text).context("the new config would not be valid")?;
        write_private(&path, &text)
    }

    /// Write a new chat id into the config file, keeping everything else (comments too).
    pub fn set_chat_id(paths: &Paths, chat_id: i64) -> Result<()> {
        Self::set_telegram(paths, "chat_id", &chat_id.to_string())
    }

    /// Set a text value (the token, the proxy) in the `[telegram]` part of the config file.
    pub fn set_telegram_text(paths: &Paths, key: &str, value: &str) -> Result<()> {
        Self::set_telegram(paths, key, &toml_str(value))
    }

    /// Replace one `key = value` line in the `[telegram]` part, keeping everything else.
    fn set_telegram(paths: &Paths, key: &str, value: &str) -> Result<()> {
        let path = paths.config();
        let text = std::fs::read_to_string(&path)?;
        let mut in_telegram = false;
        let mut done = false;
        let mut last_telegram_line = None;
        let mut lines: Vec<String> = Vec::new();
        for line in text.lines() {
            let trimmed = line.trim();
            if trimmed.starts_with('[') {
                in_telegram = trimmed == "[telegram]";
            }
            let is_key = trimmed.strip_prefix(key).map_or(false, |rest| rest.trim_start().starts_with('='));
            if in_telegram && !done && is_key {
                lines.push(format!("{key} = {value}"));
                done = true;
            } else {
                lines.push(line.to_string());
            }
            if in_telegram {
                last_telegram_line = Some(lines.len());
            }
        }
        if !done {
            match last_telegram_line {
                Some(at) => lines.insert(at, format!("{key} = {value}")),
                None => {
                    lines.push("[telegram]".to_string());
                    lines.push(format!("{key} = {value}"));
                }
            }
        }
        write_private(&path, &(lines.join("\n") + "\n"))
    }

    /// Add accounts to the config file, after the ones already there, keeping everything else.
    pub fn add_accounts(paths: &Paths, new: &[Account]) -> Result<()> {
        if new.is_empty() {
            return Ok(());
        }
        let path = paths.config();
        let text = std::fs::read_to_string(&path)?;
        let lines: Vec<&str> = text.lines().collect();
        // After the last accounts block: just before the next `[table]` that follows it, else at
        // the first other table, else at the end.
        let last_account = lines.iter().rposition(|l| l.trim() == "[[accounts]]");
        let from = last_account.map_or(0, |i| i + 1);
        let at = lines[from..]
            .iter()
            .position(|l| l.trim().starts_with('[') && (last_account.is_some() || l.trim() != "[[accounts]]"))
            .map_or(lines.len(), |i| from + i);
        let mut block = String::new();
        for a in new {
            block.push_str(&account_block(a));
            block.push('\n');
        }
        let mut out: Vec<String> = lines[..at].iter().map(|l| l.to_string()).collect();
        if out.last().map_or(false, |l| !l.trim().is_empty()) {
            out.push(String::new());
        }
        out.push(block.trim_end().to_string());
        out.push(String::new());
        out.extend(lines[at..].iter().map(|l| l.to_string()));
        let text = out.join("\n") + "\n";
        // Never leave a config that cannot be read.
        toml::from_str::<Config>(&text).context("the new config would not be valid")?;
        write_private(&path, &text)
    }

    /// Show or hide one account of the config file: `hidden = true` in its block, or no such line.
    /// Everything else in the file (comments, order, the other accounts) stays as it is.
    pub fn set_hidden(paths: &Paths, name: &str, hidden: bool) -> Result<()> {
        Self::set_switch(paths, name, "hidden", hidden, |a| a.hidden)
    }

    pub fn set_auto_approve(paths: &Paths, account: &Account, on: bool) -> Result<()> {
        if account.provider != Provider::Codex { bail!("auto-approve is only available for Codex accounts"); }
        Self::set_switch(paths, &account.name, "auto_approve", on, |a| a.auto_approve)
    }

    /// Make an account's sessions headless (`headless = true`), or interactive again.
    pub fn set_headless(paths: &Paths, name: &str, headless: bool) -> Result<()> {
        Self::set_switch(paths, name, "headless", headless, |a| a.headless)
    }

    /// Set or take away a `<key> = true` line in one account's block of the config file, and
    /// change nothing else in the file.
    fn set_switch(paths: &Paths, name: &str, key: &str, on: bool, read: fn(&Account) -> bool) -> Result<()> {
        let path = paths.config();
        let text = std::fs::read_to_string(&path)?;
        let lines: Vec<&str> = text.lines().collect();
        // Each `[[accounts]]` block runs to the next table. Find the one whose name is this account.
        let starts: Vec<usize> = lines.iter().enumerate().filter(|(_, l)| l.trim() == "[[accounts]]").map(|(i, _)| i).collect();
        let end_of = |start: usize| lines[start + 1..].iter().position(|l| l.trim().starts_with('[')).map_or(lines.len(), |i| start + 1 + i);
        let named = |line: &str| {
            key_of(line.trim()) == Some("name")
                && toml::from_str::<toml::Table>(line.trim()).ok().and_then(|t| t.get("name").and_then(|v| v.as_str()).map(|v| v == name)).unwrap_or(false)
        };
        let Some(&start) = starts.iter().find(|&&s| lines[s + 1..end_of(s)].iter().any(|l| named(l))) else {
            bail!("no account named {name:?} in {}", path.display());
        };
        let end = end_of(start);
        // The block without that key's line, and `<key> = true` after its last key when switching
        // it on (so a blank line or a comment that follows the block stays after it).
        let mut block: Vec<String> = lines[start..end].iter().filter(|l| key_of(l.trim()) != Some(key)).map(|l| l.to_string()).collect();
        if on {
            let last_key = block.iter().rposition(|l| key_of(l.trim()).is_some()).unwrap_or(0);
            block.insert(last_key + 1, format!("{key} = true"));
        }
        let mut out: Vec<String> = lines[..start].iter().map(|l| l.to_string()).collect();
        out.extend(block);
        out.extend(lines[end..].iter().map(|l| l.to_string()));
        let text = out.join("\n") + "\n";
        let cfg = toml::from_str::<Config>(&text).context("the new config would not be valid")?;
        if cfg.accounts.iter().find(|a| a.name == name).map(read) != Some(on) {
            bail!("the account {name:?} could not be changed in {}", path.display());
        }
        write_private(&path, &text)
    }

    /// The accounts that are shown in clb, in the config's order.
    pub fn shown(&self) -> impl Iterator<Item = &Account> {
        self.accounts.iter().filter(|a| !a.hidden)
    }
}

/// `name = "x"` → `name`; anything that is not a `key = value` line → None.
fn key_of(line: &str) -> Option<&str> {
    if line.starts_with('#') {
        return None;
    }
    let (key, _) = line.split_once('=')?;
    let key = key.trim();
    (!key.is_empty() && key.chars().all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')).then_some(key)
}

/// Write a file that only the owner can read.
pub fn write_private(path: &Path, text: &str) -> Result<()> {
    let tmp = path.with_extension(format!("tmp{}", std::process::id()));
    std::fs::write(&tmp, text).with_context(|| format!("cannot write {}", tmp.display()))?;
    std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(0o600))?;
    std::fs::rename(&tmp, path).with_context(|| format!("cannot write {}", path.display()))?;
    Ok(())
}

/// Everything a command needs: where the files are and what the config says.
#[derive(Clone, Debug)]
pub struct Ctx {
    pub paths: Paths,
    pub cfg: Config,
}

impl Ctx {
    pub fn load() -> Result<Ctx> {
        let paths = Paths::new();
        let cfg = Config::load(&paths)?;
        paths.ensure()?;
        Ok(Ctx { paths, cfg })
    }

    pub fn tmux(&self) -> Tmux {
        Tmux {
            bin: self.cfg.tmux_bin.clone(),
            sock: self.paths.tmux_sock(),
            conf: self.paths.tmux_conf(),
        }
    }

    pub fn account(&self, name: &str) -> Result<&Account> {
        self.cfg.accounts.iter().find(|a| a.name == name).ok_or_else(|| {
            let names: Vec<&str> = self.cfg.shown().map(|a| a.name.as_str()).collect();
            anyhow!("no account named {:?} in clb (accounts: {}; `clb accounts --all` lists every one on this Mac)", name, names.join(", "))
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn template_parses_and_chat_id_is_replaced_in_place() {
        let dir = tempfile::tempdir().unwrap();
        let paths = Paths { home: dir.path().to_path_buf() };
        let accounts = vec![
            Account { name: "claude".into(), config_dir: "".into(), usage_key: "claude".into(), ..Default::default() },
            Account { name: "claude3".into(), config_dir: "/x/.claude-account-3".into(), usage_key: "claude-account-3".into(), ..Default::default() },
        ];
        write_private(&paths.config(), &Config::template(&accounts, "rtl-wrap")).unwrap();
        let cfg = Config::load(&paths).unwrap();
        assert_eq!(cfg.accounts, accounts);
        assert_eq!(cfg.attach_wrapper, "rtl-wrap");
        assert_eq!(cfg.telegram.chat_id, 0);
        assert!(Config::is_private(&paths));

        Config::set_chat_id(&paths, 4242).unwrap();
        let text = std::fs::read_to_string(paths.config()).unwrap();
        assert!(text.contains("# Set by `clb pair`"), "comments are kept");
        assert_eq!(Config::load(&paths).unwrap().telegram.chat_id, 4242);
        assert!(Config::is_private(&paths));
    }

    #[test]
    fn values_and_accounts_are_added_without_losing_anything() {
        let dir = tempfile::tempdir().unwrap();
        let paths = Paths { home: dir.path().to_path_buf() };
        let first = Account { name: "claude".into(), config_dir: "".into(), usage_key: "claude".into(), ..Default::default() };
        write_private(&paths.config(), &Config::template(&[first.clone()], "")).unwrap();

        Config::set_telegram_text(&paths, "token", "123:AB\"c").unwrap();
        Config::set_telegram_text(&paths, "proxy", "socks5://127.0.0.1:1080").unwrap();
        Config::set_chat_id(&paths, 77).unwrap();
        let cfg = Config::load(&paths).unwrap();
        assert_eq!(cfg.telegram.token, "123:AB\"c", "quotes in a value are kept as they are");
        assert_eq!(cfg.telegram.proxy, "socks5://127.0.0.1:1080");
        assert_eq!(cfg.telegram.chat_id, 77);

        let more = vec![
            Account { name: "claude7".into(), config_dir: "/x/.claude-account-7".into(), usage_key: "claude-account-7".into(), ..Default::default() },
            Account { name: "claude8".into(), config_dir: "/x/.claude-account-8".into(), usage_key: "claude-account-8".into(), ..Default::default() },
        ];
        Config::add_accounts(&paths, &more).unwrap();
        let cfg = Config::load(&paths).unwrap();
        assert_eq!(cfg.accounts.iter().map(|a| a.name.as_str()).collect::<Vec<_>>(), ["claude", "claude7", "claude8"]);
        assert_eq!(cfg.accounts[0], first);
        assert_eq!(cfg.telegram.token, "123:AB\"c", "the telegram part is still there");
        assert_eq!(cfg.telegram.chat_id, 77);
        let text = std::fs::read_to_string(paths.config()).unwrap();
        assert!(text.contains("# Set by `clb pair`"), "comments are kept");
        assert!(Config::is_private(&paths));

        // A key that is not in the file yet is added to the telegram part.
        let stripped: String = text.lines().filter(|l| !l.starts_with("proxy")).collect::<Vec<_>>().join("\n");
        write_private(&paths.config(), &stripped).unwrap();
        Config::set_telegram_text(&paths, "proxy", "http://127.0.0.1:8080").unwrap();
        assert_eq!(Config::load(&paths).unwrap().telegram.proxy, "http://127.0.0.1:8080");

        // A config with no accounts at all gets them before the telegram part.
        write_private(&paths.config(), &Config::template(&[], "")).unwrap();
        Config::add_accounts(&paths, &more[..1]).unwrap();
        assert_eq!(Config::load(&paths).unwrap().accounts.len(), 1);
    }

    #[test]
    fn an_account_is_hidden_and_shown_in_place() {
        let dir = tempfile::tempdir().unwrap();
        let paths = Paths { home: dir.path().to_path_buf() };
        let accounts = vec![
            Account { name: "claude".into(), config_dir: "".into(), usage_key: "claude".into(), ..Default::default() },
            Account { name: "claude3".into(), config_dir: "/x/.claude-account-3".into(), usage_key: "claude-account-3".into(), ..Default::default() },
        ];
        write_private(&paths.config(), &Config::template(&accounts, "")).unwrap();
        Config::set_chat_id(&paths, 9).unwrap();
        let before = std::fs::read_to_string(paths.config()).unwrap();

        Config::set_hidden(&paths, "claude", true).unwrap();
        let cfg = Config::load(&paths).unwrap();
        assert!(cfg.accounts[0].hidden && !cfg.accounts[1].hidden);
        assert_eq!(cfg.shown().map(|a| a.name.as_str()).collect::<Vec<_>>(), ["claude3"]);
        let text = std::fs::read_to_string(paths.config()).unwrap();
        assert!(text.contains("usage_key = \"claude\"\nhidden = true\n\n[[accounts]]"), "{text}");
        // Hiding twice leaves one line; showing again gives back the file as it was.
        Config::set_hidden(&paths, "claude", true).unwrap();
        assert_eq!(std::fs::read_to_string(paths.config()).unwrap().lines().filter(|l| *l == "hidden = true").count(), 1);
        Config::set_hidden(&paths, "claude", false).unwrap();
        assert_eq!(std::fs::read_to_string(paths.config()).unwrap(), before);

        // The last account, right before the telegram part.
        Config::set_hidden(&paths, "claude3", true).unwrap();
        let cfg = Config::load(&paths).unwrap();
        assert!(cfg.accounts[1].hidden);
        assert_eq!(cfg.telegram.chat_id, 9);
        assert!(Config::is_private(&paths));
        assert!(Config::set_hidden(&paths, "nobody", true).is_err());
        // A hidden account written by add_accounts keeps its line.
        let extra = Account { name: "claude7".into(), config_dir: "/x/.claude-account-7".into(), usage_key: "claude-account-7".into(), hidden: true, ..Default::default() };
        Config::add_accounts(&paths, &[extra]).unwrap();
        assert!(Config::load(&paths).unwrap().accounts[2].hidden);
    }

    #[test]
    fn duplicate_account_names_are_refused() {
        let dir = tempfile::tempdir().unwrap();
        let paths = Paths { home: dir.path().to_path_buf() };
        let a = Account { name: "a".into(), config_dir: "".into(), usage_key: "claude".into(), ..Default::default() };
        write_private(&paths.config(), &Config::template(&[a.clone(), a], "")).unwrap();
        assert!(Config::load(&paths).is_err());
    }
}
