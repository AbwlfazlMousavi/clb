//! `clb hook <Event> --clb <id> --dir <session folder>`: what the CLI runs for the hooks clb adds to
//! a session. It reads the hook input from stdin and appends it to the session's event file.
//! It only observes: it prints nothing, returns no decision and always exits 0, so it can never
//! change or block what Claude does.

use crate::journal;
use serde_json::{json, Map, Value};
use std::io::Read;
use std::path::Path;

const MAX_INPUT: u64 = 1 << 20;
const LONG_TEXT: usize = 60_000;
const SHORT_TEXT: usize = 4_000;

fn cut(s: &str, max: usize) -> String {
    if s.chars().count() <= max {
        s.to_string()
    } else {
        let kept: String = s.chars().take(max).collect();
        format!("{kept}… [cut, {} characters in all]", s.chars().count())
    }
}

fn shorten(value: Value, key: &str) -> Value {
    match value {
        Value::String(s) => {
            let max = if matches!(key, "last_assistant_message" | "prompt") { LONG_TEXT } else { SHORT_TEXT };
            Value::String(cut(&s, max))
        }
        Value::Array(items) => Value::Array(items.into_iter().take(50).map(|v| shorten(v, key)).collect()),
        Value::Object(map) => Value::Object(map.into_iter().map(|(k, v)| { let v = shorten(v, &k); (k, v) }).collect()),
        other => other,
    }
}

/// Keep what clb needs from a hook's input and leave out the bulk (tool results, long file bodies).
pub fn slim(event: &str, payload: Value) -> Value {
    match event {
        "PostToolUse" | "PostToolUseFailure" | "PermissionDenied" => {
            let mut out = Map::new();
            for key in ["session_id", "tool_name", "tool_use_id"] {
                if let Some(v) = payload.get(key) {
                    out.insert(key.to_string(), v.clone());
                }
            }
            Value::Object(out)
        }
        _ => shorten(payload, ""),
    }
}

pub fn run(event: &str, dir: &Path) -> i32 {
    let mut raw = Vec::new();
    let _ = std::io::stdin().take(MAX_INPUT).read_to_end(&mut raw);
    // A session folder that is gone means the session was removed; do not bring it back.
    if !dir.is_dir() {
        return 0;
    }
    let mut payload = serde_json::from_slice::<Value>(&raw)
        .unwrap_or_else(|_| json!({"raw": cut(&String::from_utf8_lossy(&raw), SHORT_TEXT)}));
    // A prompt is written down without the text of a secret snippet (`sessions/<id>` is two
    // folders below clb's home, where the snippets are).
    if let (Some(home), Some(prompt)) = (dir.parent().and_then(Path::parent), payload.get("prompt").and_then(Value::as_str)) {
        let safe = crate::snippets::redact(home, prompt);
        if safe != prompt {
            payload["prompt"] = json!(safe);
        }
    }
    let _ = journal::append(dir, "hook", event, slim(event, payload));
    0
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tool_results_are_left_out() {
        let slimmed = slim(
            "PostToolUse",
            json!({"session_id": "s", "tool_name": "Bash", "tool_response": {"stdout": "x".repeat(9000)}, "tool_input": {"command": "ls"}}),
        );
        assert_eq!(slimmed, json!({"session_id": "s", "tool_name": "Bash"}));
    }

    #[test]
    fn long_inputs_are_cut_but_the_answer_is_kept() {
        let slimmed = slim(
            "PermissionRequest",
            json!({"tool_name": "Write", "tool_input": {"content": "y".repeat(10_000), "file_path": "/a"}}),
        );
        let content = slimmed["tool_input"]["content"].as_str().unwrap();
        assert!(content.len() < 4_100 && content.contains("10000 characters in all"));
        assert_eq!(slimmed["tool_input"]["file_path"], "/a");

        let answer = "z".repeat(30_000);
        let stop = slim("Stop", json!({"last_assistant_message": answer.clone()}));
        assert_eq!(stop["last_assistant_message"].as_str().unwrap(), answer);
    }
}
