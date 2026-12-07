//! Two things that are changed inside a running session: the permission mode (Shift+Tab cycles it,
//! as at the keyboard) and the model (Claude's own `/model`).

use crate::config::Ctx;
use crate::keys::Key;
use crate::state::SessionView;
use crate::util::sleep_ms;
use crate::{input, registry, screen};
use anyhow::{bail, Result};

/// The permission mode shown on a session's screen: the CLI writes it under the input box
/// (`⏵⏵ auto mode on`, `⏸ plan mode on`, `⏵⏵ accept edits on`, …).
pub fn mode_on_screen(text: &str) -> Option<String> {
    const KNOWN: &[(&str, &str)] = &[
        ("bypass permissions on", "bypass permissions"),
        ("accept edits on", "accept edits"),
        ("plan mode on", "plan mode"),
        ("auto mode on", "auto mode"),
        ("manual mode on", "manual mode"),
    ];
    for line in text.lines().rev() {
        let lower = line.to_lowercase();
        if let Some((_, name)) = KNOWN.iter().find(|(needle, _)| lower.contains(needle)) {
            return Some(name.to_string());
        }
        // A mode this list does not know yet: `<word> mode on`.
        if let Some(at) = lower.find(" mode on") {
            if let Some(word) = lower[..at].split_whitespace().last().filter(|w| w.chars().all(char::is_alphanumeric)) {
                return Some(format!("{word} mode"));
            }
        }
    }
    None
}

/// The same names for the mode a hook reported with the last turn.
pub fn mode_name(reported: &str) -> String {
    match reported {
        "default" | "manual" => "manual mode".to_string(),
        "acceptEdits" => "accept edits".to_string(),
        "plan" => "plan mode".to_string(),
        "auto" => "auto mode".to_string(),
        "bypassPermissions" => "bypass permissions".to_string(),
        "dontAsk" => "don't ask".to_string(),
        other => other.to_string(),
    }
}

/// The mode a session is in now: what its screen says, else what it reported with its last turn.
pub fn mode(ctx: &Ctx, view: &SessionView) -> Option<String> {
    // A headless session has no line that shows it: its runner reports each change.
    if view.alive && !view.meta.headless {
        if let Some(found) = screen::peek(ctx, &view.meta.tmux_name()).ok().and_then(|text| mode_on_screen(&text)) {
            return Some(found);
        }
    }
    view.permission_mode.clone()
}

/// Go to the next permission mode, as Shift+Tab does at the keyboard, and say which one it is now.
/// Not while a dialog is open: there Shift+Tab would answer the dialog instead.
pub fn next_mode(ctx: &Ctx, id: &str, origin: &str) -> Result<String> {
    let view = registry::get(ctx, id)?;
    if !view.alive {
        bail!("session {id} is not running");
    }
    if view.status.blocks_text() {
        return Err(input::DialogOpen("a dialog is open in the session; answer it first, then change the mode".into()).into());
    }
    if view.meta.headless {
        let next = crate::headless::next_mode(view.permission_mode.as_deref());
        return set_mode_headless(ctx, id, next, origin);
    }
    let before = mode(ctx, &view);
    input::send_key(ctx, id, Key::ShiftTab, origin)?;
    // The CLI redraws the line under the input box; wait for it to change.
    for _ in 0..12 {
        sleep_ms(150);
        let now = screen::peek(ctx, &view.meta.tmux_name()).ok().and_then(|text| mode_on_screen(&text));
        if let Some(now) = now.filter(|now| Some(now) != before.as_ref()) {
            // Remembered, so the mode is also known while a dialog covers the line that shows it.
            let _ = crate::journal::append(&ctx.paths.session_dir(id), "clb", "Mode", serde_json::json!({"mode": now, "origin": origin}));
            return Ok(now);
        }
    }
    Ok(mode(ctx, &registry::get(ctx, id)?).unwrap_or_else(|| "unknown (look at the screen)".to_string()))
}

/// A model name as it can be typed after `/model`: an alias (`opus`, `sonnet`) or a full name.
pub fn valid_model(name: &str) -> bool {
    !name.is_empty() && name.len() <= 80 && name.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.' | ':' | '[' | ']'))
}

/// Change the model of a running session with Claude's own `/model`. With a name the model is set;
/// without one Claude shows its list on the session's screen, to choose with the keys.
/// Note that Claude saves the choice as the default model for new sessions of that account.
pub fn set_model(ctx: &Ctx, id: &str, name: Option<&str>, origin: &str) -> Result<input::Sent> {
    let view = registry::get(ctx, id)?;
    if view.meta.headless {
        return set_model_headless(ctx, id, &view, name, origin);
    }
    let command = match name.map(str::trim).filter(|n| !n.is_empty()) {
        Some(name) if valid_model(name) => format!("/model {name}"),
        Some(name) => bail!("{name:?} does not look like a model name (for example: opus, sonnet, haiku)"),
        None => "/model".to_string(),
    };
    input::send_text(ctx, id, &command, origin, false)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_mode_is_read_from_the_line_under_the_input_box() {
        let screen = "❯ \n────\n  ◆ Opus 5.5 │ ctx 0%\n  ⏵⏵ auto mode on (shift+tab to cycle) · ← for agents";
        assert_eq!(mode_on_screen(screen).as_deref(), Some("auto mode"));
        assert_eq!(mode_on_screen("  ⏸ manual mode on").as_deref(), Some("manual mode"));
        assert_eq!(mode_on_screen("  ⏵⏵ accept edits on (shift+tab to cycle)").as_deref(), Some("accept edits"));
        assert_eq!(mode_on_screen("  ⏸ plan mode on (shift+tab to cycle)").as_deref(), Some("plan mode"));
        assert_eq!(mode_on_screen("  ⏵⏵ bypass permissions on").as_deref(), Some("bypass permissions"));
        assert_eq!(mode_on_screen("  ⏸ careful mode on").as_deref(), Some("careful mode"), "a mode added later");
        // The newest line counts: text further up that mentions a mode does not.
        assert_eq!(mode_on_screen("I turned plan mode on for you\n  ⏵⏵ auto mode on").as_deref(), Some("auto mode"));
        assert_eq!(mode_on_screen("nothing here\n> hello"), None);
    }

    #[test]
    fn reported_modes_get_the_same_names() {
        assert_eq!(mode_name("default"), "manual mode");
        assert_eq!(mode_name("acceptEdits"), "accept edits");
        assert_eq!(mode_name("plan"), "plan mode");
        assert_eq!(mode_name("auto"), "auto mode");
        assert_eq!(mode_name("somethingNew"), "somethingNew");
    }

    #[test]
    fn model_names_cannot_carry_anything_else() {
        for good in ["opus", "sonnet", "claude-opus-5-5", "claude-fable-5-2[1m]", "us.anthropic.claude-sonnet-5-5:0"] {
            assert!(valid_model(good), "{good}");
        }
        for bad in ["", "opus; rm -rf", "two words", "opus\n/exit", "$(id)", &"x".repeat(81)] {
            assert!(!valid_model(bad), "{bad}");
        }
    }
}

/// The permission mode of a headless session: asked of Claude through its runner, which reports
/// the mode Claude says it is in now.
fn set_mode_headless(ctx: &Ctx, id: &str, mode: &str, origin: &str) -> Result<String> {
    let dir = ctx.paths.session_dir(id);
    let before = crate::journal::len(&dir);
    let started = crate::util::now_ms();
    crate::headless::post(&dir, serde_json::json!({"mode": mode}))?;
    let _ = crate::journal::append(&dir, "clb", "ModeAsked", serde_json::json!({"mode": mode, "origin": origin}));
    let done = input::wait_for(&dir, before, started, 3000, |e| e.src == crate::headless::SRC && ((e.event == "Mode" && e.str("mode") == Some(mode)) || e.event == "Refused"));
    let now = registry::get(ctx, id)?;
    match now.permission_mode {
        Some(shown) if done && shown == mode_name(mode) => Ok(shown),
        _ => bail!("Claude did not change to {} (see `clb screen {id}`)", mode_name(mode)),
    }
}

/// The model of a headless session: a name is needed, as there is no list to pick from on a screen.
/// The change is for this session only.
fn set_model_headless(ctx: &Ctx, id: &str, view: &SessionView, name: Option<&str>, origin: &str) -> Result<input::Sent> {
    let Some(name) = name.map(str::trim).filter(|n| !n.is_empty()) else {
        bail!("a headless session has no list of models to show; give a name (for example: opus, sonnet, haiku)");
    };
    if !valid_model(name) {
        bail!("{name:?} does not look like a model name (for example: opus, sonnet, haiku)");
    }
    if !view.alive {
        bail!("session {id} is not running");
    }
    let dir = ctx.paths.session_dir(id);
    let before = crate::journal::len(&dir);
    let started = crate::util::now_ms();
    crate::headless::post(&dir, serde_json::json!({"model": name}))?;
    let _ = crate::journal::append(&dir, "clb", "ModelAsked", serde_json::json!({"model": name, "origin": origin}));
    let changed = input::wait_for(&dir, before, started, 3000, |e| e.src == crate::headless::SRC && (e.event == "Model" || e.event == "Refused"));
    let refused = crate::journal::read_from(&dir, before).0.into_iter().find(|e| e.src == crate::headless::SRC && e.event == "Refused");
    if let Some(e) = refused {
        bail!("Claude did not change the model: {}", e.str("error").unwrap_or("refused"));
    }
    if !changed {
        bail!("Claude did not answer the change of model (see `clb screen {id}`)");
    }
    Ok(input::Sent { queued: false, command: true, confirmed: Some(true) })
}
