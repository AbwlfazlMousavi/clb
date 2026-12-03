use crate::config::{Account, Config};
use std::path::Path;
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
        found.push(Account {
            name: "claude".to_string(),
            config_dir: String::new(),
            usage_key: "claude".to_string(),
        });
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
        found.push(Account {
            name: format!("claude{n}"),
            usage_key: folder_id(&dir),
            config_dir: dir,
        });
    }
    found
}

/// Look for logged-in Claude accounts on this Mac that are not in the config yet, and add them.
/// Nothing else in the config is changed. Returns the accounts that were added.
pub fn rescan(ctx: &crate::config::Ctx) -> anyhow::Result<Vec<Account>> {
    let mut added: Vec<Account> = Vec::new();
    for mut found in discover(&crate::util::home_dir()) {
        if ctx.cfg.accounts.iter().any(|a| a.config_dir == found.config_dir) {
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
    Ok(added)
}

/// A `claude` command for one account, with the session variables removed.
pub fn claude_command(cfg: &Config, account: &Account) -> Command {
    let mut cmd = Command::new(&cfg.claude_bin);
    for var in SCRUB {
        cmd.env_remove(var);
    }
    if !account.config_dir.is_empty() {
        cmd.env("CLAUDE_CONFIG_DIR", &account.config_dir);
    }
    cmd.stdin(Stdio::null());
    cmd
}

/// Whether the account is logged in, by the CLI's own `claude auth status` exit code.
/// clb never looks at the login itself.
pub fn logged_in(cfg: &Config, account: &Account) -> Option<bool> {
    let status = claude_command(cfg, account)
        .args(["auth", "status"])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .ok()?;
    Some(status.success())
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
}
