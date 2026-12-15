use crate::config::{Account, Config, Ctx, Provider};
use crate::shell;
use crate::util::{home_dir, short_path};
use anyhow::{bail, Context, Result};
use serde_json::Value;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

/// Variables a running Claude session exports. If they leak into a new `claude`, it starts as a
/// nested "child session" (no transcript, no resume), so every launch removes them. The list is the
/// one in the user's own shell setup, plus two more seen in a live session.
pub const SCRUB: &[&str] = &[
    "CLAUDECODE",
    "CLAUDE_CODE_CHILD_SESSION",
    "CLAUDE_PID",
    "CLAUDE_CODE_SESSION_ID",
    "CLAUDE_CODE_SESSION_ATTENDED",
    "CLAUDE_CODE_MESSAGING_SOCKET",
    "CLAUDE_CODE_MESSAGING_TOKEN",
    "CLAUDE_CODE_ENTRYPOINT",
    "CLAUDE_CODE_EXECPATH",
    "CLAUDE_CODE_CHILD_NOTES_DIR",
    "CLAUDE_EFFORT",
    "CLAUDE_PROJECT_DIR",
    "CLAUDE_CONFIG_DIR",
];

/// `/Users/x/.claude-account-2` → `claude-account-2`; `~/.claude` → `claude`.
/// The same rule as the usage feed, so the names match its folders.
pub fn folder_id(path: &str) -> String {
    let base = Path::new(path.trim_end_matches('/'))
        .file_name()
        .map(|s| s.to_string_lossy().to_string())
        .unwrap_or_default();
    let id: String = base
        .trim_start_matches('.')
        .to_lowercase()
        .chars()
        .filter(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || matches!(c, '.' | '_' | '-'))
        .take(60)
        .collect();
    if id.is_empty() {
        "claude".to_string()
    } else {
        id
    }
}

/// The Claude config folders under a home folder: `.claude` (the default account) and
/// `.claude-account-N`, in number order.
pub fn discover(home: &Path) -> Vec<Account> {
    let mut found = Vec::new();
    if home.join(".claude").is_dir() {
        found.push(Account { name: "claude".to_string(), config_dir: String::new(), usage_key: "claude".to_string(), ..Default::default() });
    }
    let mut numbered: Vec<(u32, String)> = Vec::new();
    if let Ok(entries) = std::fs::read_dir(home) {
        for entry in entries.flatten() {
            let name = entry.file_name().to_string_lossy().to_string();
            if let Some(n) = name.strip_prefix(".claude-account-").and_then(|n| n.parse::<u32>().ok()) {
                if entry.path().is_dir() {
                    numbered.push((n, entry.path().display().to_string()));
                }
            }
        }
    }
    numbered.sort();
    for (n, dir) in numbered {
        found.push(Account { name: format!("claude{n}"), usage_key: folder_id(&dir), config_dir: dir, ..Default::default() });
    }
    let mut homes = Vec::new();
    if let Ok(entries) = std::fs::read_dir(home) {
        for entry in entries.flatten() {
            let base = entry.file_name().to_string_lossy().to_string();
            let n = if base == ".codex" { None }
                else if let Some(n) = base.strip_prefix(".codex-account-").and_then(|n| n.parse::<u32>().ok()) { Some(n) }
                else { continue };
            if entry.path().is_dir() { homes.push((n, entry.path().display().to_string())); }
        }
    }
    homes.sort();
    for (n, config_dir) in homes {
        let name = n.map_or_else(|| "codex".into(), |n| format!("codex{n}"));
        found.push(Account { provider: Provider::Codex, name, usage_key: folder_id(&config_dir), config_dir, ..Default::default() });
    }
    found
}

/// Look for logged-in Claude accounts on this Mac that are not in the config yet, and add them.
/// Nothing else in the config is changed. Returns the accounts that were added.
pub fn rescan(ctx: &Ctx) -> Result<Vec<Account>> {
    let mut added: Vec<Account> = Vec::new();
    for mut found in discover(&crate::util::home_dir()) {
        if ctx.cfg.accounts.iter().any(|a| same_folder(&a.config_dir, &found.config_dir)) {
            continue;
        }
        if logged_in(&ctx.cfg, &found) != Some(true) {
            continue;
        }
        // A name that is already used (after a rename in the config) gets a number.
        let base = found.name.clone();
        let mut n = 2;
        while ctx.cfg.accounts.iter().chain(added.iter()).any(|a| a.name == found.name) {
            found.name = format!("{base}-{n}");
            n += 1;
        }
        added.push(found);
    }
    Config::add_accounts(&ctx.paths, &added)?;
    // Their usage, as for the accounts that were there when the usage feed was installed.
    for account in added.iter().filter(|a| a.provider == Provider::Claude) {
        crate::feed::wire(&ctx.cfg, &account.config_dir);
    }
    Ok(added)
}

/// A `claude` command for one account, with the session variables removed.
pub fn codex_scrub() -> &'static [&'static str] {
    &["CODEX_HOME", "CODEX_THREAD_ID", "CODEX_CI", "CODEX_API_KEY", "OPENAI_API_KEY", "CODEX_ACCESS_TOKEN"]
}

fn codex_command(cfg: &Config, dir: &str) -> Command {
    let mut cmd = Command::new(&cfg.codex_bin);
    for var in codex_scrub() { cmd.env_remove(var); }
    cmd.env("CODEX_HOME", dir).stdin(Stdio::null());
    cmd
}

pub fn claude_command(cfg: &Config, account: &Account) -> Command {
    claude_in(cfg, &account.config_dir)
}

/// A `claude` command for a config folder ("" = the default one), with the session variables removed.
fn claude_in(cfg: &Config, config_dir: &str) -> Command {
    let mut cmd = Command::new(&cfg.claude_bin);
    for var in SCRUB {
        cmd.env_remove(var);
    }
    if !config_dir.is_empty() {
        cmd.env("CLAUDE_CONFIG_DIR", config_dir);
    }
    cmd.stdin(Stdio::null());
    cmd
}

/// Whether the account is logged in, by the CLI's own `claude auth status` exit code.
/// clb never looks at the login itself.
pub fn logged_in(cfg: &Config, account: &Account) -> Option<bool> {
    if account.provider == Provider::Codex {
        return codex_command(cfg, &account.config_dir).args(["login", "status"])
            .stdout(Stdio::null()).stderr(Stdio::null()).status().ok().map(|s| s.success());
    }
    let status = claude_command(cfg, account)
        .args(["auth", "status"])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .ok()?;
    Some(status.success())
}

// ---- every Claude account on this Mac (`clb accounts --all`) ------------------------------------

/// One Claude account on this Mac: one in clb's config, a config folder in the home folder, or a
/// folder that a shell command of yours runs Claude with.
#[derive(Clone, Debug, PartialEq)]
pub struct Found {
    pub provider: Provider,
    /// Its name in clb: the config's name, else the shell command's, else the folder's.
    pub name: String,
    /// "" = the default account (`~/.claude`, started with CLAUDE_CONFIG_DIR unset).
    pub config_dir: String,
    /// The shell command that runs Claude under it (`claude` for the default account).
    pub command: Option<String>,
    pub in_config: bool,
    /// In the config with `hidden = true`.
    pub hidden: bool,
    /// Whether the folder is there (a command can name one that was never used).
    pub exists: bool,
}

impl Found {
    /// Shown in clb: in the config and not hidden.
    pub fn shown(&self) -> bool {
        self.in_config && !self.hidden
    }

    /// The folder as people write it (`~/.claude-account-3`).
    pub fn folder(&self) -> String {
        short_path(&folder_path(&self.config_dir))
    }

    fn account(&self) -> Account {
        Account { provider: self.provider, name: self.name.clone(), config_dir: self.config_dir.clone(), usage_key: folder_id(&self.config_dir), ..Default::default() }
    }
}

fn folder_path(config_dir: &str) -> PathBuf {
    if config_dir.is_empty() {
        home_dir().join(".claude")
    } else {
        PathBuf::from(config_dir)
    }
}

/// The same folder? ("" is `~/.claude`; a link and the folder it points to are the same.)
fn same_folder(a: &str, b: &str) -> bool {
    let (a, b) = (folder_path(a), folder_path(b));
    let clean = |p: &Path| p.display().to_string().trim_end_matches('/').to_string();
    clean(&a) == clean(&b) || matches!((std::fs::canonicalize(&a), std::fs::canonicalize(&b)), (Ok(x), Ok(y)) if x == y)
}

/// Every Claude account on this Mac: first the config's, in its order (hidden ones too), then the
/// config folders found in the home folder, then the folders that only a shell command names.
pub fn all(cfg: &Config) -> Vec<Found> {
    let home = home_dir();
    let commands = shell::commands(&home);
    let command_for = |config_dir: &str, provider: Provider| -> Option<String> {
        if provider == Provider::Codex && same_folder(config_dir, &home.join(".codex").display().to_string()) {
            return Some("codex".into());
        }
        if config_dir.is_empty() || same_folder(config_dir, "") {
            return Some("claude".to_string());
        }
        commands.iter().find(|c| c.provider == provider && same_folder(&c.config_dir, config_dir)).map(|c| c.name.clone())
    };
    let mut found: Vec<Found> = cfg
        .accounts
        .iter()
        .map(|a| Found {
            name: a.name.clone(),
            config_dir: a.config_dir.clone(),
            provider: a.provider,
            command: command_for(&a.config_dir, a.provider),
            in_config: true,
            hidden: a.hidden,
            exists: folder_path(&a.config_dir).is_dir(),
        })
        .collect();
    let add = |found: &mut Vec<Found>, wanted: String, config_dir: String, provider: Provider| {
        if found.iter().any(|f| same_folder(&f.config_dir, &config_dir)) {
            return;
        }
        let config_dir = if same_folder(&config_dir, "") { String::new() } else { config_dir };
        let command = command_for(&config_dir, provider);
        let mut name = wanted.clone();
        let mut n = 2;
        while found.iter().any(|f| f.name == name) {
            name = format!("{wanted}-{n}");
            n += 1;
        }
        let exists = folder_path(&config_dir).is_dir();
        found.push(Found { provider, name, config_dir, command, in_config: false, hidden: false, exists });
    };
    for account in discover(&home) {
        let wanted = command_for(&account.config_dir, account.provider).filter(|c| c != "claude" || account.config_dir.is_empty()).unwrap_or(account.name);
        add(&mut found, wanted, account.config_dir, account.provider);
    }
    for command in &commands {
        add(&mut found, command.name.clone(), command.config_dir.clone(), command.provider);
    }
    found
}

/// What `claude auth status` says about an account: whether it is logged in, and as whom.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Login {
    /// None: the CLI could not be asked.
    pub logged_in: Option<bool>,
    pub email: String,
    /// The plan in a few words ("Max 20x", "Pro", "Console").
    pub plan: String,
}

impl Login {
    /// "logged in · me@x.com · Max 20x", "not logged in", "login not checked".
    pub fn line(&self) -> String {
        match self.logged_in {
            Some(true) => ["logged in", &self.email, &self.plan].iter().filter(|p| !p.is_empty()).copied().collect::<Vec<_>>().join(" · "),
            Some(false) => "not logged in".to_string(),
            None => "login not checked".to_string(),
        }
    }
}

/// `{"loggedIn": true, "email": …, "planTier": "max_20x"}` → a Login. Only these fields are read.
pub fn parse_status(text: &str, exit_ok: bool) -> Login {
    let value: Value = serde_json::from_str(text.trim()).unwrap_or(Value::Null);
    let text_of = |key: &str| value.get(key).and_then(Value::as_str).unwrap_or("").to_string();
    let logged_in = value.get("loggedIn").and_then(Value::as_bool).map_or(exit_ok, |v| v && exit_ok);
    if !logged_in {
        return Login { logged_in: Some(false), ..Default::default() };
    }
    let words = |raw: &str| {
        let spaced = raw.replace(['_', '-'], " ");
        let mut chars = spaced.chars();
        chars.next().map_or(String::new(), |c| c.to_uppercase().collect::<String>() + chars.as_str())
    };
    let plan = match (text_of("planTier"), text_of("subscriptionType"), text_of("authMethod")) {
        (tier, _, _) if !tier.is_empty() => words(&tier),
        (_, kind, _) if !kind.is_empty() => words(&kind),
        (_, _, method) if method == "console" || method == "api_key" => "Console".to_string(),
        _ => String::new(),
    };
    Login { logged_in: Some(true), email: text_of("email"), plan }
}

/// Ask the CLI about one account's login.
pub fn login_of(cfg: &Config, found: &Found) -> Login {
    if found.provider == Provider::Codex {
        return Login { logged_in: logged_in(cfg, &found.account()), ..Default::default() };
    }
    let config_dir = &found.config_dir;
    let output = claude_in(cfg, config_dir).args(["auth", "status", "--json"]).stderr(Stdio::null()).output();
    match output {
        Ok(out) => parse_status(&String::from_utf8_lossy(&out.stdout), out.status.success()),
        Err(_) => Login::default(),
    }
}

/// Ask about every account at once (each question takes a fraction of a second).
pub fn logins(cfg: &Config, found: &[Found]) -> Vec<Login> {
    std::thread::scope(|scope| {
        let asks: Vec<_> = found.iter().map(|f| scope.spawn(move || if f.exists { login_of(cfg, f) } else { Login { logged_in: Some(false), ..Default::default() } })).collect();
        asks.into_iter().map(|ask| ask.join().unwrap_or_default()).collect()
    })
}

/// Find an account of `clb accounts --all` by its name (or its shell command).
pub fn find(cfg: &Config, name: &str) -> Result<Found> {
    let found = all(cfg);
    if let Some(f) = found.iter().find(|f| f.name == name).or_else(|| found.iter().find(|f| f.command.as_deref() == Some(name))) {
        return Ok(f.clone());
    }
    let names: Vec<&str> = found.iter().map(|f| f.name.as_str()).collect();
    bail!("no Claude or Codex account named {name:?} on this Mac (accounts: {})", names.join(", "))
}

/// Show an account in clb, or hide it. One that is on this Mac but not in clb's config yet is
/// added to it (after the others) when it is shown. Returns the account's name in clb.
/// What `clb accounts show` / `hide` did.
#[derive(Debug)]
pub struct Shown {
    pub name: String,
    /// A shown account's status line is put through the usage feed, if it was not yet.
    pub feed: crate::feed::Wired,
}

pub fn set_shown(ctx: &Ctx, name: &str, shown: bool) -> Result<Shown> {
    let found = find(&ctx.cfg, name)?;
    if found.in_config {
        if found.hidden == shown {
            Config::set_hidden(&ctx.paths, &found.name, !shown)?;
        }
    } else if shown {
        Config::add_accounts(&ctx.paths, &[found.account()])?;
    }
    // Showing an account is also how one that was taken in without its usage gets it (doctor says so).
    let feed = if shown && found.provider == Provider::Claude { crate::feed::wire(&ctx.cfg, &found.config_dir) } else { crate::feed::Wired::NoFeed };
    Ok(Shown { name: found.name, feed })
}

// ---- a new account (`clb accounts add`) ----------------------------------------------------------

/// A name for an account and its shell command: a letter, then letters, digits, - or _.
pub fn valid_name(name: &str) -> bool {
    name.len() <= 40
        && name.chars().next().map_or(false, |c| c.is_ascii_alphabetic())
        && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
}

/// The folder a new account gets: `claude7` → `~/.claude-account-7`, `work` → `~/.claude-account-work`.
pub fn default_folder(home: &Path, name: &str) -> PathBuf {
    folder_for(home, name, Provider::Claude)
}

pub fn folder_for(home: &Path, name: &str, provider: Provider) -> PathBuf {
    let bin = provider.bin();
    let rest = name.strip_prefix(bin).map(|r| r.trim_start_matches(['-', '_'])).filter(|r| !r.is_empty()).unwrap_or(name);
    home.join(format!(".{bin}-account-{rest}"))
}

/// The next free `claudeN` (from 2 on): no account, shell command, program or folder has it yet.
pub fn next_name(cfg: &Config) -> String { next_for(cfg, Provider::Claude) }

pub fn next_for(cfg: &Config, provider: Provider) -> String {
    let bin = provider.bin();
    let home = home_dir();
    let found = all(cfg);
    (2..10_000)
        .map(|n| format!("{bin}{n}"))
        .find(|name| {
            !found.iter().any(|f| &f.name == name || f.command.as_deref() == Some(name.as_str()))
                && !folder_for(&home, name, provider).exists()
                && shell::taken(&home, name).is_none()
        })
        .unwrap_or_else(|| format!("{bin}-new"))
}

/// What `clb accounts add` did.
#[derive(Debug)]
pub struct Created {
    pub account: Account,
    /// The shell command, and the startup file it was written to (None: it was there already).
    pub command: Option<(String, Option<PathBuf>)>,
    /// The folder was there before.
    pub folder_existed: bool,
    /// Its status line, put through the usage feed so that clb has its usage.
    pub feed: crate::feed::Wired,
}

/// A new Claude account: its own config folder, a shell command that runs Claude with it (in clb's
/// block of the shell's startup file), and an entry in clb's config. Nothing is logged in: that is
/// `claude auth login` for the new folder (`clb accounts login <name>`).
pub fn create(ctx: &Ctx, name: Option<&str>, folder: Option<&str>, write_command: bool, provider: Provider) -> Result<Created> {
    let home = home_dir();
    let name = match name.map(str::trim).filter(|n| !n.is_empty()) {
        Some(n) => n.to_string(),
        None => next_for(&ctx.cfg, provider),
    };
    if !valid_name(&name) {
        bail!("{name:?} cannot be an account's name: use a letter, then letters, digits, - or _ (at most 40)");
    }
    if matches!(name.as_str(), "claude" | "clb" | "codex") {
        bail!("`{name}` is taken");
    }
    let found = all(&ctx.cfg);
    if let Some(f) = found.iter().find(|f| f.name == name) {
        if f.in_config {
            bail!("there is already an account named {name} ({})", f.folder());
        }
        bail!("{name} is a {:?} account on this Mac already ({}); `clb accounts show {name}` puts it into clb", f.provider, f.folder());
    }
    let dir = match folder.map(str::trim).filter(|d| !d.is_empty()) {
        Some(d) => {
            let p = crate::util::expand_tilde(d);
            if p.is_relative() {
                std::env::current_dir()?.join(p)
            } else {
                p
            }
        }
        None => folder_for(&home, &name, provider),
    };
    let config_dir = dir.display().to_string().trim_end_matches('/').to_string();
    if config_dir.is_empty() { bail!("choose a dedicated account folder"); }
    if same_folder(&config_dir, "") {
        bail!("~/.claude is the default account's folder, which clb has as `claude` already");
    }
    if let Some(f) = found.iter().find(|f| same_folder(&f.config_dir, &config_dir)) {
        if f.in_config {
            bail!("{} is the folder of the account {} already{}", f.folder(), f.name, if f.hidden { format!(" (hidden; `clb accounts show {}`)", f.name) } else { String::new() });
        }
        bail!("{} is the folder of the account {} already; `clb accounts show {}` puts it into clb", f.folder(), f.name, f.name);
    }
    if dir.exists() && !dir.is_dir() {
        bail!("{} is a file, not a folder", dir.display());
    }
    // The shell command: written only when it is free; one that runs this folder already is kept.
    let existing = shell::commands(&home).into_iter().find(|c| same_folder(&c.config_dir, &config_dir));
    let rc = if write_command && existing.is_none() {
        let Some(rc) = shell::rc_file(&home) else {
            bail!("clb only writes commands for zsh and bash; add it to your shell yourself, or use --no-command");
        };
        if let Some(why) = shell::taken(&home, &name) {
            bail!("`{name}` is a command already ({why}); choose another name, or use --no-command");
        }
        Some(rc)
    } else {
        None
    };

    let folder_existed = dir.is_dir();
    if !folder_existed {
        std::fs::create_dir_all(&dir).with_context(|| format!("cannot create {}", dir.display()))?;
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700))?;
    }
    if let Some(rc) = &rc {
        let backup = ctx.paths.home.join(format!("{}.before-clb", rc.file_name().and_then(|n| n.to_str()).unwrap_or("rc").trim_start_matches('.')));
        if let Err(e) = shell::add_command(rc, &name, &config_dir, &home, &backup, provider) {
            if !folder_existed {
                let _ = std::fs::remove_dir(&dir);
            }
            return Err(e);
        }
    }
    let account = Account { provider, name: name.clone(), usage_key: folder_id(&config_dir), config_dir, ..Default::default() };
    Config::add_accounts(&ctx.paths, &[account.clone()])?;
    let feed = if provider == Provider::Claude { crate::feed::wire(&ctx.cfg, &account.config_dir) } else { crate::feed::Wired::NoFeed };
    let command = match (rc, existing) {
        (Some(rc), _) => Some((name, Some(rc))),
        (None, Some(c)) => Some((c.name, None)),
        (None, None) => None,
    };
    Ok(Created { account, command, folder_existed, feed })
}

/// `claude auth login` for one account, in this terminal: the CLI opens the browser and waits.
/// Returns its exit code.
pub fn login_here(cfg: &Config, found: &Found) -> Result<i32> {
    if !found.config_dir.is_empty() && !Path::new(&found.config_dir).is_dir() {
        std::fs::create_dir_all(&found.config_dir)?;
        std::fs::set_permissions(&found.config_dir, std::fs::Permissions::from_mode(0o700))?;
    }
    let mut cmd = match found.provider {
        Provider::Claude => claude_in(cfg, &found.config_dir),
        Provider::Codex => codex_command(cfg, &found.config_dir),
    };
    if found.provider == Provider::Claude { cmd.arg("auth"); }
    let status = cmd.arg("login")
        .stdin(Stdio::inherit())
        .stdout(Stdio::inherit())
        .stderr(Stdio::inherit())
        .status()
        .with_context(|| format!("cannot run {}", found.provider.bin()))?;
    Ok(status.code().unwrap_or(1))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn folder_ids_match_the_usage_feed() {
        assert_eq!(folder_id("/Users/x/.claude-account-2"), "claude-account-2");
        assert_eq!(folder_id("/Users/x/.claude/"), "claude");
        assert_eq!(folder_id("/Users/x/.Claude Account"), "claudeaccount");
        assert_eq!(folder_id(""), "claude");
    }

    #[test]
    fn discovery_lists_default_first_then_by_number() {
        let home = tempfile::tempdir().unwrap();
        for d in [".claude", ".claude-account-10", ".claude-account-3", ".claude-backup", ".claude-account-x"] {
            std::fs::create_dir(home.path().join(d)).unwrap();
        }
        let names: Vec<String> = discover(home.path()).into_iter().map(|a| a.name).collect();
        assert_eq!(names, ["claude", "claude3", "claude10"]);
        let found = discover(home.path());
        assert_eq!(found[0].config_dir, "");
        assert_eq!(found[1].usage_key, "claude-account-3");
    }

    #[test]
    fn the_login_is_read_from_the_clis_own_status() {
        let max = r#"{"loggedIn": true, "authMethod": "claude.ai", "email": "me@x.com", "orgName": "x", "subscriptionType": "max", "planTier": "max_20x"}"#;
        assert_eq!(parse_status(max, true), Login { logged_in: Some(true), email: "me@x.com".into(), plan: "Max 20x".into() });
        assert_eq!(parse_status(max, true).line(), "logged in · me@x.com · Max 20x");
        let pro = r#"{"loggedIn": true, "subscriptionType": "pro"}"#;
        assert_eq!(parse_status(pro, true).line(), "logged in · Pro");
        assert_eq!(parse_status(r#"{"loggedIn": false, "authMethod": "none"}"#, true).line(), "not logged in");
        assert_eq!(parse_status(r#"{"loggedIn": true}"#, false).logged_in, Some(false), "a failed status is not a login");
        assert_eq!(parse_status("not json", true).logged_in, Some(true), "an older CLI that only says it by its exit code");
        assert_eq!(Login::default().line(), "login not checked");
    }

    #[test]
    fn new_accounts_get_a_folder_of_their_own() {
        let home = Path::new("/Users/me");
        assert_eq!(default_folder(home, "claude7"), Path::new("/Users/me/.claude-account-7"));
        assert_eq!(default_folder(home, "claude-work"), Path::new("/Users/me/.claude-account-work"));
        assert_eq!(default_folder(home, "work"), Path::new("/Users/me/.claude-account-work"));
        assert_eq!(default_folder(home, "claude"), Path::new("/Users/me/.claude-account-claude"));
        for good in ["claude7", "work", "w-2_x"] {
            assert!(valid_name(good), "{good}");
        }
        for bad in ["", "7up", "-x", "a b", "a/b", "a;b", "a$b", &"x".repeat(41)] {
            assert!(!valid_name(bad), "{bad}");
        }
    }
}
