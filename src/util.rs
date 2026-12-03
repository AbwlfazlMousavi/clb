use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

pub fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

pub fn now_secs() -> u64 {
    now_ms() / 1000
}

pub fn home_dir() -> PathBuf {
    PathBuf::from(std::env::var_os("HOME").unwrap_or_else(|| "/".into()))
}

/// `~` and `~/x` become paths under the home folder; everything else is returned as it is.
pub fn expand_tilde(s: &str) -> PathBuf {
    if s == "~" {
        return home_dir();
    }
    if let Some(rest) = s.strip_prefix("~/") {
        return home_dir().join(rest);
    }
    PathBuf::from(s)
}

/// A path for display: the home folder is shown as `~`.
pub fn short_path(p: &Path) -> String {
    match p.strip_prefix(home_dir()) {
        Ok(rest) if rest.as_os_str().is_empty() => "~".to_string(),
        Ok(rest) => format!("~/{}", rest.display()),
        Err(_) => p.display().to_string(),
    }
}

/// `45s`, `12m`, `3h 5m`, `2d 4h`.
pub fn fmt_dur(secs: u64) -> String {
    if secs < 60 {
        format!("{secs}s")
    } else if secs < 3600 {
        format!("{}m", secs / 60)
    } else if secs < 86_400 {
        let (h, m) = (secs / 3600, (secs % 3600) / 60);
        if m == 0 {
            format!("{h}h")
        } else {
            format!("{h}h {m}m")
        }
    } else {
        let (d, h) = (secs / 86_400, (secs % 86_400) / 3600);
        if h == 0 {
            format!("{d}d")
        } else {
            format!("{d}d {h}h")
        }
    }
}

/// At most `max` characters; a longer string ends with `…`.
pub fn truncate(s: &str, max: usize) -> String {
    if s.chars().count() <= max {
        return s.to_string();
    }
    let mut out: String = s.chars().take(max.saturating_sub(1)).collect();
    out.push('…');
    out
}

/// The text as one line (line breaks become spaces), at most `max` characters.
pub fn one_line(s: &str, max: usize) -> String {
    let flat = s.split_whitespace().collect::<Vec<_>>().join(" ");
    truncate(&flat, max)
}

/// Quote a string for `/bin/sh`.
pub fn shell_quote(s: &str) -> String {
    format!("'{}'", s.replace('\'', "'\\''"))
}

pub fn pid_alive(pid: i32) -> bool {
    if pid <= 1 {
        return false;
    }
    // Signal 0 checks for existence only. EPERM still means the process exists.
    let ok = unsafe { libc::kill(pid, 0) } == 0;
    ok || std::io::Error::last_os_error().raw_os_error() == Some(libc::EPERM)
}

/// Open a link or a file with the Mac's `open` (the browser for a link, Terminal for a
/// `.command` file). `CLB_OPEN` names another program; the tests use that so nothing really opens.
pub fn open_with_system(target: &str) -> bool {
    let program = std::env::var("CLB_OPEN").unwrap_or_else(|_| "/usr/bin/open".to_string());
    std::process::Command::new(program).arg(target).status().map_or(false, |s| s.success())
}

pub fn sleep_ms(ms: u64) {
    std::thread::sleep(std::time::Duration::from_millis(ms));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn durations() {
        assert_eq!(fmt_dur(5), "5s");
        assert_eq!(fmt_dur(125), "2m");
        assert_eq!(fmt_dur(3600), "1h");
        assert_eq!(fmt_dur(3900), "1h 5m");
        assert_eq!(fmt_dur(90_000), "1d 1h");
    }

    #[test]
    fn truncation_counts_characters() {
        assert_eq!(truncate("سلام دنیا", 20), "سلام دنیا");
        assert_eq!(truncate("abcdef", 4), "abc…");
        assert_eq!(one_line("a\n  b\tc", 10), "a b c");
    }

    #[test]
    fn quoting() {
        assert_eq!(shell_quote("it's"), "'it'\\''s'");
    }
}
