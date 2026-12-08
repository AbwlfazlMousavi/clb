//! The prompts a session was sent, newest first: what the page's message box goes back through
//! with ↑, as a terminal goes back through its history.
//!
//! They come from the session's event file: each prompt Claude took (from clb, the page, the bot,
//! or typed into its own window), a `/command` sent through clb (not one clb typed for a button),
//! and the prompts of the session it was resumed from. What Claude adds by itself
//! (`<task-notification>` and the like) is left out, and so is a prompt that was written down cut
//! short. A secret snippet's text is written down as its name (`‹name›`, see `snippets::redact`).

use crate::journal::{self, Event};
use serde_json::Value;
use std::path::Path;

/// How many prompts a session keeps for going back through.
pub const KEEP: usize = 200;

/// Prompts that Claude itself puts in as if they were typed: reports of background work, messages
/// from other agents, the output of local commands.
const NOT_TYPED: &[&str] = &[
    "<task-notification",
    "<agent-message",
    "<system-reminder",
    "<local-command",
    "<command-name",
    "<command-message",
    "<bash-input",
    "<bash-stdout",
    "<bash-stderr",
    "<user-prompt-submit-hook",
];

fn typed(text: &str) -> bool {
    let start = text.trim_start();
    !start.is_empty() && !NOT_TYPED.iter().any(|tag| start.starts_with(tag)) && !text.trim_end().ends_with(" characters in all]")
}

/// The prompts in one event, oldest first.
fn of_event(e: &Event) -> Vec<String> {
    let text = |key: &str| e.str(key).map(str::to_string).into_iter().collect::<Vec<_>>();
    match (e.src.as_str(), e.event.as_str()) {
        ("hook", "UserPromptSubmit") | ("run", "Prompt") => text("prompt"),
        // A command sent through clb (Claude reports no prompt for most of them). Not one clb
        // typed itself for a button (`/rename`, `/model`, `/usage`), nor a text that was written
        // down shortened.
        ("clb", "Send") if e.str("by") != Some("clb") => text("text").into_iter().filter(|t| t.starts_with('/') && !t.ends_with('…')).collect(),
        // Carried over from the session this one was resumed from.
        ("clb", "History") => e.payload.get("prompts").and_then(Value::as_array).into_iter().flatten().filter_map(Value::as_str).map(str::to_string).collect(),
        _ => Vec::new(),
    }
}

/// A session's prompts, newest first, each once (where it was sent last), at most `KEEP`.
pub fn of(dir: &Path) -> Vec<String> {
    let (events, _) = journal::read_from(dir, 0);
    // What clb typed for a button stays out also when Claude reported it as a prompt.
    let own: std::collections::HashSet<&str> = events.iter().filter(|e| e.src == "clb" && e.event == "Send" && e.str("by") == Some("clb")).filter_map(|e| e.str("text")).collect();
    newest_first(events.iter().flat_map(of_event).filter(|t| !own.contains(t.as_str())))
}

fn newest_first(oldest_first: impl Iterator<Item = String>) -> Vec<String> {
    let all: Vec<String> = oldest_first.filter(|t| typed(t)).collect();
    let mut seen = std::collections::HashSet::new();
    let mut out = Vec::new();
    for text in all.into_iter().rev() {
        if seen.insert(text.trim().to_string()) {
            out.push(text);
            if out.len() == KEEP {
                break;
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn the_typed_prompts_newest_first_each_once() {
        let dir = tempfile::tempdir().unwrap();
        let note = |src: &str, event: &str, payload: Value| journal::append(dir.path(), src, event, payload).unwrap();
        note("clb", "History", json!({"prompts": ["from before", "fix it"]}));
        note("clb", "Send", json!({"text": "fix it"}));
        note("hook", "UserPromptSubmit", json!({"prompt": "fix it"}));
        note("hook", "UserPromptSubmit", json!({"prompt": "<task-notification>\n<task-id>x</task-id>"}));
        note("hook", "UserPromptSubmit", json!({"prompt": "  <agent-message from=\"a\">hi</agent-message>"}));
        note("clb", "Send", json!({"text": "/compact"}));
        note("clb", "Send", json!({"text": "/a long command…"}));
        note("clb", "Send", json!({"text": "/rename by a button", "by": "clb"}));
        note("hook", "UserPromptSubmit", json!({"prompt": "/rename by a button"}));
        note("hook", "UserPromptSubmit", json!({"prompt": "line one\nline two"}));
        note("hook", "UserPromptSubmit", json!({"prompt": "much text… [cut, 70000 characters in all]"}));
        note("run", "Prompt", json!({"prompt": "headless one"}));
        note("hook", "UserPromptSubmit", json!({"prompt": "   "}));
        note("hook", "Stop", json!({"last_assistant_message": "not a prompt"}));
        assert_eq!(of(dir.path()), ["headless one", "line one\nline two", "/compact", "fix it", "from before"]);
    }

    #[test]
    fn at_most_keep() {
        let many = (0..KEEP + 50).map(|n| format!("prompt {n}"));
        let kept = newest_first(many);
        assert_eq!(kept.len(), KEEP);
        assert_eq!(kept[0], format!("prompt {}", KEEP + 49));
    }
}
