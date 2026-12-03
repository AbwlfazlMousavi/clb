//! A session's event file, `events.jsonl`: one JSON object per line, only ever appended.
//! Hooks write what the CLI reports (`src: "hook"`); clb writes what it did (`src: "clb"`).

use crate::util::now_ms;
use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::io::{Read, Seek, SeekFrom, Write};
use std::os::unix::fs::OpenOptionsExt;
use std::os::unix::io::AsRawFd;
use std::path::{Path, PathBuf};

#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct Event {
    /// Epoch milliseconds.
    pub ts: u64,
    pub src: String,
    pub event: String,
    #[serde(default)]
    pub payload: Value,
}

impl Event {
    pub fn is_hook(&self, name: &str) -> bool {
        self.src == "hook" && self.event == name
    }
    pub fn str(&self, key: &str) -> Option<&str> {
        self.payload.get(key).and_then(Value::as_str)
    }
}

pub fn file(dir: &Path) -> PathBuf {
    dir.join("events.jsonl")
}

/// Append one event. Safe with many writers at once: one locked write per line.
pub fn append(dir: &Path, src: &str, event: &str, payload: Value) -> Result<()> {
    let mut line = serde_json::to_vec(&json!({"v": 1, "ts": now_ms(), "src": src, "event": event, "payload": payload}))?;
    line.push(b'\n');
    let path = file(dir);
    let mut f = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .mode(0o600)
        .open(&path)
        .with_context(|| format!("cannot open {}", path.display()))?;
    unsafe { libc::flock(f.as_raw_fd(), libc::LOCK_EX) };
    let result = f.write_all(&line);
    unsafe { libc::flock(f.as_raw_fd(), libc::LOCK_UN) };
    result.with_context(|| format!("cannot write {}", path.display()))
}

/// The complete lines from byte `offset` on, and the offset to continue from next time.
/// A half-written last line is left for the next read.
pub fn read_from(dir: &Path, offset: u64) -> (Vec<Event>, u64) {
    let Ok(mut f) = std::fs::File::open(file(dir)) else { return (Vec::new(), offset) };
    let len = f.metadata().map(|m| m.len()).unwrap_or(0);
    let start = if offset > len { 0 } else { offset };
    if f.seek(SeekFrom::Start(start)).is_err() {
        return (Vec::new(), offset);
    }
    let mut buf = Vec::new();
    if f.read_to_end(&mut buf).is_err() {
        return (Vec::new(), offset);
    }
    let Some(last_newline) = buf.iter().rposition(|b| *b == b'\n') else { return (Vec::new(), start) };
    let events = buf[..last_newline]
        .split(|b| *b == b'\n')
        .filter_map(|line| serde_json::from_slice::<Event>(line).ok())
        .collect();
    (events, start + last_newline as u64 + 1)
}

pub fn read_all(dir: &Path) -> Vec<Event> {
    read_from(dir, 0).0
}

pub fn len(dir: &Path) -> u64 {
    std::fs::metadata(file(dir)).map(|m| m.len()).unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn appends_and_reads_back_in_steps() {
        let dir = tempfile::tempdir().unwrap();
        append(dir.path(), "hook", "SessionStart", json!({"session_id": "a"})).unwrap();
        let (first, offset) = read_from(dir.path(), 0);
        assert_eq!(first.len(), 1);
        assert!(first[0].is_hook("SessionStart"));
        assert_eq!(first[0].str("session_id"), Some("a"));

        append(dir.path(), "clb", "Send", json!({"text": "سلام"})).unwrap();
        let (second, end) = read_from(dir.path(), offset);
        assert_eq!(second.len(), 1);
        assert_eq!(second[0].str("text"), Some("سلام"));
        assert_eq!(end, len(dir.path()));
        assert_eq!(read_all(dir.path()).len(), 2);
    }

    #[test]
    fn a_half_written_line_waits_for_the_next_read() {
        let dir = tempfile::tempdir().unwrap();
        append(dir.path(), "hook", "Stop", json!({})).unwrap();
        let whole = len(dir.path());
        let mut f = std::fs::OpenOptions::new().append(true).open(file(dir.path())).unwrap();
        f.write_all(b"{\"v\":1,\"ts\":1,\"src\":\"hook\"").unwrap();
        let (events, offset) = read_from(dir.path(), 0);
        assert_eq!(events.len(), 1);
        assert_eq!(offset, whole);
        f.write_all(b",\"event\":\"Stop\"}\nnot json\n").unwrap();
        let (events, offset) = read_from(dir.path(), offset);
        assert_eq!(events.len(), 1, "the bad line is skipped");
        assert_eq!(offset, len(dir.path()));
    }

    #[test]
    fn many_writers_never_mix_lines() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().to_path_buf();
        let threads: Vec<_> = (0..8)
            .map(|t| {
                let path = path.clone();
                std::thread::spawn(move || {
                    for i in 0..50 {
                        append(&path, "hook", "PostToolUse", json!({"n": t * 100 + i, "pad": "x".repeat(300)})).unwrap();
                    }
                })
            })
            .collect();
        for t in threads {
            t.join().unwrap();
        }
        let text = std::fs::read_to_string(file(&path)).unwrap();
        assert_eq!(text.lines().count(), 400);
        assert_eq!(read_all(&path).len(), 400);
    }
}
