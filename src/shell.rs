//! The shell commands that run Claude under one account, such as
//! `claude3() { CLAUDE_CONFIG_DIR="$HOME/.claude-account-3" claude "$@"; }`: finding them in the
//! shell's startup files, and writing a new one into clb's own block of one of them.
//!
//! clb never changes a line it did not write. A new command goes between the two marker lines
//! below, which clb adds at the end of the file the first time.

use anyhow::{bail, Context, Result};
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};

pub const BEGIN: &str = "# >>> clb accounts >>>";
pub const END: &str = "# <<< clb accounts <<<";
const ABOUT: &str = "# Commands for Claude accounts, written by `clb accounts add`: each runs claude with its own config folder.";

/// A shell command (a function or an alias) that runs Claude with its own config folder.
#[derive(Clone, Debug, PartialEq)]
pub struct ClaudeCommand {
    pub provider: crate::config::Provider,
    pub name: String,
    /// The folder it sets CLAUDE_CONFIG_DIR to, with `$HOME` and `~` written out.
    pub config_dir: String,
    /// The startup file it is in.
    pub file: PathBuf,
}

fn zdotdir(home: &Path) -> PathBuf {
    match std::env::var_os("ZDOTDIR") {
        Some(dir) if !dir.is_empty() => PathBuf::from(dir),
        _ => home.to_path_buf(),
    }
}

/// The startup file a new command goes into: `.zshrc` for zsh (the Mac's own shell, and the choice
/// when `$SHELL` says nothing), `.bash_profile` for bash. None for any other shell.
pub fn rc_file(home: &Path) -> Option<PathBuf> {
    let shell = std::env::var("SHELL").unwrap_or_default();
    match Path::new(&shell).file_name().and_then(|n| n.to_str()).unwrap_or("") {
        "" | "zsh" => Some(zdotdir(home).join(".zshrc")),
        "bash" => Some(home.join(".bash_profile")),
        _ => None,
    }
}

/// The startup files that are looked through for commands, each once.
fn startup_files(home: &Path) -> Vec<PathBuf> {
    let z = zdotdir(home);
    let mut files: Vec<PathBuf> = [".zshenv", ".zprofile", ".zshrc", ".zlogin"].iter().map(|f| z.join(f)).collect();
    files.extend([".bash_profile", ".bashrc", ".bash_aliases", ".profile"].iter().map(|f| home.join(f)));
    files.extend(rc_file(home));
    let mut seen = Vec::new();
    files.retain(|f| {
        let new = !seen.contains(f);
        seen.push(f.clone());
        new
    });
    files
}

/// Every command in the startup files that sets CLAUDE_CONFIG_DIR, in file order.
pub fn commands(home: &Path) -> Vec<ClaudeCommand> {
    let mut found: Vec<ClaudeCommand> = Vec::new();
    for file in startup_files(home) {
        let Ok(text) = std::fs::read_to_string(&file) else { continue };
        for provider in [crate::config::Provider::Claude, crate::config::Provider::Codex] {
          for (name, config_dir) in parse_for(&text, home, provider) {
            // A later definition of the same name is the one the shell uses.
            found.retain(|c| c.name != name);
            found.push(ClaudeCommand { provider, name, config_dir, file: file.clone() });
          }
        }
    }
    found
}

/// Whether `name` is taken in the shell already: by a function or alias in a startup file, or by
/// a program on the PATH.
pub fn taken(home: &Path, name: &str) -> Option<String> {
    for file in startup_files(home) {
        let Ok(text) = std::fs::read_to_string(&file) else { continue };
        if defines(&text, name) {
            return Some(format!("it is defined in {}", crate::util::short_path(&file)));
        }
    }
    let path = std::env::var_os("PATH").unwrap_or_default();
    for dir in std::env::split_paths(&path) {
        let candidate = dir.join(name);
        if candidate.metadata().map_or(false, |m| m.is_file() && m.permissions().mode() & 0o111 != 0) {
            return Some(format!("it is the program {}", candidate.display()));
        }
    }
    None
}

fn name_char(c: char) -> bool {
    c.is_ascii_alphanumeric() || c == '_' || c == '-'
}

/// `name() {`, `name () {`, `function name {`, `function name() {` → the name.
fn function_header(line: &str) -> Option<String> {
    let (rest, keyword) = match line.strip_prefix("function ") {
        Some(rest) => (rest.trim_start(), true),
        None => (line, false),
    };
    let name: String = rest.chars().take_while(|c| name_char(*c)).collect();
    if name.is_empty() {
        return None;
    }
    let after = rest[name.len()..].trim_start();
    (after.starts_with("()") || (keyword && (after.is_empty() || after.starts_with('{')))).then_some(name)
}

/// `alias name='…'` → the name and what is inside the quotes.
fn alias_line(line: &str) -> Option<(String, String)> {
    let rest = line.strip_prefix("alias ")?.trim_start();
    let (name, value) = rest.split_once('=')?;
    if name.is_empty() || !name.chars().all(name_char) {
        return None;
    }
    let value = value.trim();
    let inner = match value.chars().next() {
        Some(q @ ('\'' | '"')) => value[1..].rsplit_once(q).map_or(&value[1..], |(inside, _)| inside),
        _ => value,
    };
    Some((name.to_string(), inner.to_string()))
}

/// The folder a piece of shell text sets CLAUDE_CONFIG_DIR to, when it can be read without
/// running anything: a plain path, or one that starts with `$HOME`, `${HOME}` or `~`.
fn config_dir_in(text: &str, home: &Path, var: &str) -> Option<String> {

    let mut from = 0;
    while let Some(i) = text[from..].find(var).map(|i| from + i) {
        from = i + var.len();
        // Not the end of a longer name (`MY_CLAUDE_CONFIG_DIR=`).
        if text[..i].chars().last().map_or(false, |c| c.is_ascii_alphanumeric() || c == '_') {
            continue;
        }
        let rest = text[from..].trim_start_matches('\\');
        let value = match rest.chars().next() {
            Some(q @ ('"' | '\'')) => rest[1..].split(q).next().unwrap_or(""),
            _ => rest.split(|c: char| c.is_whitespace() || c == ';' || c == ')').next().unwrap_or(""),
        };
        let value = value.trim_end_matches('\\');
        let expanded = if let Some(rest) = value.strip_prefix("${HOME}").or_else(|| value.strip_prefix("$HOME")) {
            format!("{}{rest}", home.display())
        } else if value == "~" || value.starts_with("~/") {
            format!("{}{}", home.display(), &value[1..])
        } else {
            value.to_string()
        };
        if expanded.starts_with('/') && !expanded.contains('$') && !expanded.contains('`') {
            let trimmed = expanded.trim_end_matches('/');
            return Some(if trimmed.is_empty() { "/".to_string() } else { trimmed.to_string() });
        }
    }
    None
}

/// The commands a startup file's text defines that set CLAUDE_CONFIG_DIR: (name, folder).
pub fn parse(text: &str, home: &Path) -> Vec<(String, String)> {
    parse_for(text, home, crate::config::Provider::Claude)
}

fn parse_for(text: &str, home: &Path, provider: crate::config::Provider) -> Vec<(String, String)> {
    let var = if provider == crate::config::Provider::Codex { "CODEX_HOME=" } else { "CLAUDE_CONFIG_DIR=" };
    let mut found: Vec<(String, String)> = Vec::new();
    let mut function: Option<String> = None;
    let mut depth: i32 = 0;
    for raw in text.lines() {
        let line = raw.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        if let Some(name) = function_header(line) {
            function = Some(name);
            depth = 0;
        }
        if let Some((name, value)) = alias_line(line) {
            if let Some(dir) = config_dir_in(&value, home, var) {
                found.push((name, dir));
            }
        } else if let Some(name) = &function {
            if let Some(dir) = config_dir_in(line, home, var) {
                if !found.iter().any(|(n, _)| n == name) {
                    found.push((name.clone(), dir));
                }
            }
        }
        if function.is_some() {
            depth += line.matches('{').count() as i32 - line.matches('}').count() as i32;
            if depth <= 0 && line.contains('}') {
                function = None;
            }
        }
    }
    found
}

/// Whether a startup file's text defines `name` as a function or an alias.
fn defines(text: &str, name: &str) -> bool {
    text.lines().map(str::trim).filter(|l| !l.starts_with('#')).any(|line| {
        function_header(line).as_deref() == Some(name) || alias_line(line).map_or(false, |(n, _)| n == name)
    })
}

/// How the folder is written in the command: under `$HOME` when it is in the home folder.
fn shell_path(config_dir: &str, home: &Path) -> String {
    let home = home.display().to_string();
    if let Some(rest) = config_dir.strip_prefix(&home).filter(|r| r.starts_with('/')) {
        if !rest.contains(['"', '$', '`', '\\']) {
            return format!("\"$HOME{rest}\"");
        }
    }
    crate::util::shell_quote(config_dir)
}

/// The line clb writes for a command. No `env`: `VAR=… claude` still exports VAR to claude, and a
/// shell function named `claude` (a wrapper of your own) is still used.
pub fn command_line(name: &str, config_dir: &str, home: &Path) -> String {
    format!("{name}() {{ CLAUDE_CONFIG_DIR={} claude \"$@\"; }}", shell_path(config_dir, home))
}

/// The text of a startup file with a new command in clb's block (the block is added at the end
/// when the file has none yet).
pub fn with_command(text: &str, line: &str) -> String {
    let lines: Vec<&str> = text.lines().collect();
    let begin = lines.iter().position(|l| l.trim() == BEGIN);
    let end = begin.and_then(|b| lines[b..].iter().position(|l| l.trim() == END).map(|i| b + i));
    let mut out: Vec<String> = lines.iter().map(|l| l.to_string()).collect();
    match end {
        Some(end) => out.insert(end, line.to_string()),
        None => {
            if out.last().map_or(false, |l| !l.trim().is_empty()) {
                out.push(String::new());
            }
            out.extend([BEGIN.to_string(), ABOUT.to_string(), line.to_string(), END.to_string()]);
        }
    }
    out.join("\n") + "\n"
}

/// Add a command to a startup file. The file as it was is kept at `backup` first. A file that is a
/// link (to a dotfiles folder) is changed where it really is; its permissions stay the same.
pub fn add_command(file: &Path, name: &str, config_dir: &str, home: &Path, backup: &Path, provider: crate::config::Provider) -> Result<()> {
    let real = std::fs::canonicalize(file).unwrap_or_else(|_| file.to_path_buf());
    let before = match std::fs::read_to_string(&real) {
        Ok(text) => Some(text),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
        Err(e) => return Err(e).with_context(|| format!("cannot read {}", real.display())),
    };
    let text = before.clone().unwrap_or_default();
    if defines(&text, name) {
        bail!("{} already defines `{name}`", file.display());
    }
    let line = if provider == crate::config::Provider::Codex {
        format!("{name}() {{ CODEX_HOME={} codex \"$@\"; }}", shell_path(config_dir, home))
    } else { command_line(name, config_dir, home) };
    let after = with_command(&text, &line);
    if let Some(before) = &before {
        crate::config::write_private(backup, before).with_context(|| format!("cannot keep a copy of {}", real.display()))?;
    }
    let mode = std::fs::metadata(&real).map(|m| m.permissions().mode() & 0o7777).unwrap_or(0o644);
    let tmp = real.with_file_name(format!(".{}.clb{}", real.file_name().and_then(|n| n.to_str()).unwrap_or("rc"), std::process::id()));
    std::fs::write(&tmp, &after).with_context(|| format!("cannot write {}", tmp.display()))?;
    std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(mode))?;
    std::fs::rename(&tmp, &real).with_context(|| format!("cannot write {}", real.display()))?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    const ZSHRC: &str = r#"
# Claude Code marks every process it spawns
if [[ -o interactive && -n "$CLAUDECODE" ]]; then
  unset CLAUDECODE CLAUDE_CONFIG_DIR
fi

claude2() {
  CLAUDE_CONFIG_DIR="$HOME/.claude-account-2" claude "$@"
}

function claude3 {
  export CLAUDE_CONFIG_DIR=${HOME}/.claude-account-3
  claude "$@"
}
alias claude4='CLAUDE_CONFIG_DIR=~/.claude-account-4 claude'
alias work="CLAUDE_CONFIG_DIR=/Volumes/x/claude-work claude --model opus"
alias other='MY_CLAUDE_CONFIG_DIR=/nope claude'
# claude9() { CLAUDE_CONFIG_DIR="$HOME/.claude-account-9" claude "$@"; }
dyn() { CLAUDE_CONFIG_DIR="$SOMEWHERE/x" claude "$@"; }
claude5() { CLAUDE_CONFIG_DIR="$HOME/.claude-account-5/" claude "$@"; }
ls() { command ls -G "$@"; }
"#;

    #[test]
    fn commands_are_read_from_a_startup_file() {
        let home = Path::new("/Users/me");
        let found = parse(ZSHRC, home);
        assert_eq!(
            found,
            [
                ("claude2".to_string(), "/Users/me/.claude-account-2".to_string()),
                ("claude3".to_string(), "/Users/me/.claude-account-3".to_string()),
                ("claude4".to_string(), "/Users/me/.claude-account-4".to_string()),
                ("work".to_string(), "/Volumes/x/claude-work".to_string()),
                ("claude5".to_string(), "/Users/me/.claude-account-5".to_string()),
            ]
        );
        assert!(defines(ZSHRC, "ls") && defines(ZSHRC, "work") && !defines(ZSHRC, "claude9"));
    }

    #[test]
    fn a_new_command_goes_into_clbs_own_block() {
        let home = Path::new("/Users/me");
        let line = command_line("claude7", "/Users/me/.claude-account-7", home);
        assert_eq!(line, r#"claude7() { CLAUDE_CONFIG_DIR="$HOME/.claude-account-7" claude "$@"; }"#);
        assert_eq!(command_line("w", "/Volumes/it's here", home), r#"w() { CLAUDE_CONFIG_DIR='/Volumes/it'\''s here' claude "$@"; }"#);

        let once = with_command(ZSHRC, &line);
        assert!(once.starts_with(ZSHRC), "nothing before is changed");
        assert!(once.ends_with(&format!("{BEGIN}\n{ABOUT}\n{line}\n{END}\n")), "{once}");
        let twice = with_command(&once, &command_line("claude8", "/Users/me/.claude-account-8", home));
        assert_eq!(twice.matches(BEGIN).count(), 1);
        assert!(twice.contains("claude \"$@\"; }\nclaude8() {"), "{twice}");
        assert!(twice.trim_end().ends_with(END));
        // And it reads back as what was written.
        let back = parse(&twice, home);
        assert!(back.contains(&("claude7".to_string(), "/Users/me/.claude-account-7".to_string())));
        assert!(back.contains(&("claude8".to_string(), "/Users/me/.claude-account-8".to_string())));
        assert_eq!(with_command("", &line), format!("{BEGIN}\n{ABOUT}\n{line}\n{END}\n"));
    }

    #[test]
    fn a_startup_file_is_changed_where_it_really_is() {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path();
        let real = home.join("dotfiles-zshrc");
        std::fs::write(&real, "export A=1\n").unwrap();
        std::fs::set_permissions(&real, std::fs::Permissions::from_mode(0o640)).unwrap();
        std::os::unix::fs::symlink(&real, home.join(".zshrc")).unwrap();
        let backup = home.join("backup");
        let folder = home.join(".claude-account-7").display().to_string();
        add_command(&home.join(".zshrc"), "claude7", &folder, home, &backup, crate::config::Provider::Claude).unwrap();
        assert!(std::fs::symlink_metadata(home.join(".zshrc")).unwrap().file_type().is_symlink(), "the link stays a link");
        let text = std::fs::read_to_string(&real).unwrap();
        assert!(text.starts_with("export A=1\n\n# >>> clb accounts >>>"), "{text}");
        assert_eq!(std::fs::metadata(&real).unwrap().permissions().mode() & 0o777, 0o640);
        assert_eq!(std::fs::read_to_string(&backup).unwrap(), "export A=1\n");
        assert!(add_command(&home.join(".zshrc"), "claude7", &folder, home, &backup, crate::config::Provider::Claude).is_err(), "never twice");
        // A file that is not there yet is made.
        add_command(&home.join(".new-rc"), "c", &folder, home, &home.join("b2"), crate::config::Provider::Claude).unwrap();
        assert!(std::fs::read_to_string(home.join(".new-rc")).unwrap().contains("c() {"));
    }
}
