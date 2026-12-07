//! Naming a session. By default a session is shown under the name Claude itself gives it; the user
//! can give it another name at any time, and take that name away again.

use crate::config::Ctx;
use crate::{input, journal, registry};
use anyhow::{bail, Result};
use serde_json::json;

/// The longest name, in characters.
pub const MAX: usize = 60;

/// A name as it is kept: one line, no control characters, no spaces at the ends. An empty name is
/// allowed and means "no name of my own: show the automatic one".
pub fn clean(name: &str) -> Result<String> {
    let name = name.trim();
    if name.chars().any(|c| c.is_control()) {
        bail!("a session name is one line of text");
    }
    if name.chars().count() > MAX {
        bail!("a session name can be {MAX} characters at most");
    }
    Ok(name.to_string())
}

pub struct Renamed {
    /// The name the session is shown under now.
    pub name: String,
    /// Whether Claude was given the name too, so its own list and `claude --resume` know it.
    pub told_claude: bool,
    /// Why Claude was not told, when it was not.
    pub note: Option<String>,
}

/// Give a session a name, or with an empty name go back to the automatic one.
/// A running session is also renamed inside Claude, with Claude's own `/rename` command.
pub fn rename(ctx: &Ctx, id: &str, name: &str, origin: &str) -> Result<Renamed> {
    let wanted = clean(name)?;
    let view = registry::get(ctx, id)?;
    let mut told_claude = false;
    let mut note = None;
    if !wanted.is_empty() && view.alive && view.meta.headless {
        // Claude's /rename is a command of its interactive window; clb keeps the name.
    } else if !wanted.is_empty() && view.alive {
        if view.status.blocks_text() {
            note = Some("a dialog is open in the session, so Claude itself still has the old name; clb shows the new one".to_string());
        } else {
            // While Claude is busy, the CLI keeps the command and runs it when the turn ends.
            match input::send_text(ctx, id, &format!("/rename {wanted}"), origin, false) {
                Ok(_) => told_claude = true,
                Err(e) => note = Some(format!("Claude itself still has the old name ({e}); clb shows the new one")),
            }
        }
    }
    journal::append(&ctx.paths.session_dir(id), "clb", "Name", json!({"name": wanted, "synced": told_claude, "origin": origin}))?;
    Ok(Renamed { name: registry::get(ctx, id)?.name, told_claude, note })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_are_one_line_of_text() {
        assert_eq!(clean("  login work  ").unwrap(), "login work");
        assert_eq!(clean("رفع خطای ورود").unwrap(), "رفع خطای ورود");
        assert_eq!(clean("").unwrap(), "", "empty means: the automatic name");
        assert_eq!(clean("   ").unwrap(), "");
        assert!(clean("two\nlines").is_err());
        assert!(clean("bell\u{7}").is_err());
        assert!(clean(&"x".repeat(MAX)).is_ok());
        assert!(clean(&"x".repeat(MAX + 1)).is_err());
    }
}
