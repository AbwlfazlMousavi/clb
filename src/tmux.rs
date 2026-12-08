//! clb's private tmux server: its own socket and its own config file, so nothing here touches any
//! other tmux the user runs.

use anyhow::{bail, Context, Result};
use std::collections::HashMap;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

/// The server's config. No prefix key: every key goes to Claude. F12 (or Ctrl+\) detaches.
pub const CONF: &str = r#"# Written by clb. Changes are overwritten.
set -s escape-time 10
set -s extended-keys on
set -as terminal-features 'xterm*:extkeys'
set -as terminal-features 'xterm*:RGB'
set -g default-terminal "screen-256color"
set -g focus-events on
set -g status off
set -g prefix None
set -g mouse on
set -g history-limit 20000
set -g window-size latest
# A pane stays on screen only when claude ended with an error, so the error can be read.
set -g remain-on-exit failed
bind -n F12 detach-client
bind -n 'C-\' detach-client
"#;

#[derive(Clone, Debug)]
pub struct Tmux {
    pub bin: String,
    pub sock: PathBuf,
    pub conf: PathBuf,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct PaneInfo {
    pub pid: i32,
    pub dead: bool,
    pub dead_status: Option<i32>,
    pub attached: bool,
    pub alternate: bool,
    /// How many lines the terminal keeps from before what is on the screen.
    pub history: u32,
    /// The size of its window, in characters (0 when tmux did not say).
    pub width: u16,
    pub height: u16,
    /// The terminal title the program set. Claude Code puts its own name for the session there.
    pub title: String,
}

/// The session name out of a terminal title set by Claude Code: `✳ Fix the login test` gives
/// `Fix the login test`. A title without Claude's mark in front (tmux's default is the Mac's
/// name) and the plain `Claude Code` of a session with no name yet give nothing.
pub fn claude_title(raw: &str) -> Option<String> {
    let (mark, rest) = raw.trim().split_once(' ')?;
    if mark.is_empty() || mark.chars().any(|c| c.is_alphanumeric()) {
        return None;
    }
    let rest = rest.trim();
    (!rest.is_empty() && rest != "Claude Code").then(|| rest.to_string())
}

impl Tmux {
    fn base(&self) -> Command {
        let mut c = Command::new(&self.bin);
        c.arg("-u").arg("-S").arg(&self.sock).arg("-f").arg(&self.conf);
        // Works the same when clb itself is started inside another tmux.
        c.env_remove("TMUX");
        c
    }

    pub fn ensure_conf(&self) -> Result<()> {
        if std::fs::read_to_string(&self.conf).map_or(true, |old| old != CONF) {
            std::fs::write(&self.conf, CONF).with_context(|| format!("cannot write {}", self.conf.display()))?;
        }
        Ok(())
    }

    pub fn run(&self, args: &[&str]) -> Result<String> {
        let out = self
            .base()
            .args(args)
            .stdin(Stdio::null())
            .output()
            .with_context(|| format!("cannot run {}", self.bin))?;
        if !out.status.success() {
            bail!("tmux {}: {}", args.first().unwrap_or(&""), String::from_utf8_lossy(&out.stderr).trim());
        }
        Ok(String::from_utf8_lossy(&out.stdout).into_owned())
    }

    /// An exact session name. Without the `=`, tmux would also match by prefix.
    pub fn target(name: &str) -> String {
        format!("={name}:")
    }

    /// Start a detached session that runs `argv` directly (no shell in between).
    pub fn new_session(&self, name: &str, cwd: &Path, cols: u16, rows: u16, argv: &[String]) -> Result<()> {
        self.ensure_conf()?;
        let out = self
            .base()
            .args(["new-session", "-d", "-s", name, "-x", &cols.to_string(), "-y", &rows.to_string(), "-c"])
            .arg(cwd)
            .arg("--")
            .args(argv)
            .stdin(Stdio::null())
            .output()
            .with_context(|| format!("cannot run {}", self.bin))?;
        if !out.status.success() {
            bail!("tmux could not start the session: {}", String::from_utf8_lossy(&out.stderr).trim());
        }
        Ok(())
    }

    /// Every pane of the private server, by session name. Empty when no server is running.
    pub fn panes(&self) -> HashMap<String, PaneInfo> {
        // The title last: it may hold anything, tabs too.
        let format = "#{session_name}\t#{pane_pid}\t#{pane_dead}\t#{pane_dead_status}\t#{session_attached}\t#{alternate_on}\t#{history_size}\t#{window_width}\t#{window_height}\t#{pane_title}";
        let mut found = HashMap::new();
        let Ok(out) = self.run(&["list-panes", "-a", "-F", format]) else { return found };
        for line in out.lines() {
            let f: Vec<&str> = line.splitn(10, '\t').collect();
            if f.len() < 6 {
                continue;
            }
            found.insert(
                f[0].to_string(),
                PaneInfo {
                    pid: f[1].parse().unwrap_or(0),
                    dead: f[2] == "1",
                    dead_status: f[3].parse().ok(),
                    attached: f[4].parse::<u32>().unwrap_or(0) > 0,
                    alternate: f[5] == "1",
                    history: f.get(6).and_then(|n| n.parse().ok()).unwrap_or(0),
                    width: f.get(7).and_then(|n| n.parse().ok()).unwrap_or(0),
                    height: f.get(8).and_then(|n| n.parse().ok()).unwrap_or(0),
                    title: f.get(9).unwrap_or(&"").to_string(),
                },
            );
        }
        found
    }

    pub fn has_session(&self, name: &str) -> bool {
        self.panes().contains_key(name)
    }

    /// Press named keys (`Enter`, `Escape`, `Up`, `C-c`, a digit, …).
    pub fn send_keys(&self, name: &str, keys: &[&str]) -> Result<()> {
        let target = Self::target(name);
        let mut args = vec!["send-keys", "-t", target.as_str()];
        args.extend_from_slice(keys);
        self.run(&args).map(|_| ())
    }

    /// Type one short piece of text as keys. Only for text clb chose itself (a single character):
    /// what the user wrote always goes through `paste`.
    pub fn send_literal(&self, name: &str, text: &str) -> Result<()> {
        // tmux reads an argument that ends with `;` as "the command ends here"; `\;` is a plain one.
        let safe = match text.strip_suffix(';') {
            Some(rest) => format!("{rest}\\;"),
            None => text.to_string(),
        };
        self.run(&["send-keys", "-l", "-t", &Self::target(name), "--", &safe]).map(|_| ())
    }

    /// Put text into the session's input as a paste. The text travels over stdin, never as a
    /// command-line argument, so nothing in it can be read as a tmux command.
    pub fn paste(&self, name: &str, text: &str) -> Result<()> {
        let buffer = format!("clb-{name}");
        let mut child = self
            .base()
            .args(["load-buffer", "-b", &buffer, "-"])
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .spawn()
            .with_context(|| format!("cannot run {}", self.bin))?;
        child.stdin.take().expect("stdin was piped").write_all(text.as_bytes())?;
        let out = child.wait_with_output()?;
        if !out.status.success() {
            bail!("tmux load-buffer: {}", String::from_utf8_lossy(&out.stderr).trim());
        }
        // -p: wrapped in paste markers when the program asked for them. -d: drop the buffer after.
        self.run(&["paste-buffer", "-p", "-d", "-b", &buffer, "-t", &Self::target(name)]).map(|_| ())
    }

    /// The visible screen as text; with `history` > 0, that many earlier lines too.
    pub fn capture(&self, name: &str, history: u32) -> Result<String> {
        let target = Self::target(name);
        let start = format!("-{history}");
        let mut args = vec!["capture-pane", "-p", "-t", target.as_str()];
        if history > 0 {
            args.extend_from_slice(&["-S", start.as_str()]);
        }
        self.run(&args)
    }

    /// The screen with its colour and style codes, for telling dimmed text from typed text.
    pub fn capture_styled(&self, name: &str) -> Result<String> {
        self.run(&["capture-pane", "-p", "-e", "-t", Self::target(name).as_str()])
    }

    pub fn resize(&self, name: &str, cols: u16, rows: u16) -> Result<()> {
        self.run(&["resize-window", "-t", &Self::target(name), "-x", &cols.to_string(), "-y", &rows.to_string()])
            .map(|_| ())
    }

    pub fn kill_session(&self, name: &str) -> Result<()> {
        self.run(&["kill-session", "-t", &Self::target(name)]).map(|_| ())
    }

    /// The command that attaches the current terminal to a session.
    pub fn attach_argv(&self, name: &str) -> Vec<String> {
        vec![
            self.bin.clone(),
            "-u".into(),
            "-S".into(),
            self.sock.display().to_string(),
            "-f".into(),
            self.conf.display().to_string(),
            "attach-session".into(),
            "-t".into(),
            Self::target(name),
        ]
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_session_name_in_a_terminal_title() {
        assert_eq!(claude_title("✳ Fix the login test").as_deref(), Some("Fix the login test"));
        assert_eq!(claude_title("⠐ رفع خطای ورود").as_deref(), Some("رفع خطای ورود"), "a busy mark and Persian");
        assert_eq!(claude_title("* my name  ").as_deref(), Some("my name"));
        // No name yet, or not a title Claude set.
        assert_eq!(claude_title("✳ Claude Code"), None);
        assert_eq!(claude_title("Someones-MacBook-Pro.local"), None);
        assert_eq!(claude_title("zsh in project"), None);
        assert_eq!(claude_title("✳"), None);
        assert_eq!(claude_title(""), None);
    }
}
