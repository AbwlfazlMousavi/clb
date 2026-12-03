//! Snippets: pieces of text saved once under a name (a prompt that is used often, a credential),
//! to be put into a prompt with one click on the page.
//!
//! They are kept in `snippets.json` in clb's home, readable by the user only. A session cannot
//! read that folder. A snippet marked secret is never shown on the page, and its text is left
//! out of clb's own records of what was sent.

use crate::config::{write_private, Ctx};
use crate::util::one_line;
use anyhow::{bail, Result};
use serde::{Deserialize, Serialize};
use std::path::Path;

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct Snippet {
    pub name: String,
    pub text: String,
    /// A credential or the like: its text is hidden on the page and left out of clb's records.
    #[serde(default)]
    pub secret: bool,
}

const MAX_SNIPPETS: usize = 100;
const MAX_TEXT: usize = 20_000;
const MAX_NAME: usize = 40;

fn file(home: &Path) -> std::path::PathBuf {
    home.join("snippets.json")
}

pub fn load(home: &Path) -> Vec<Snippet> {
    std::fs::read_to_string(file(home)).ok().and_then(|text| serde_json::from_str(&text).ok()).unwrap_or_default()
}

fn store(home: &Path, snippets: &[Snippet]) -> Result<()> {
    write_private(&file(home), &serde_json::to_string_pretty(snippets)?)
}

/// What the page may show of a snippet: the start of its text, or dots for a secret one.
pub fn preview(snippet: &Snippet) -> String {
    if snippet.secret {
        "••••••".to_string()
    } else {
        one_line(&snippet.text, 80)
    }
}

/// Save a snippet under a name. A snippet with that name (capital letters do not matter) is
/// replaced, in its place in the list.
pub fn save(ctx: &Ctx, name: &str, text: &str, secret: bool) -> Result<()> {
    let name = name.trim();
    if name.is_empty() || name.chars().count() > MAX_NAME || name.chars().any(char::is_control) {
        bail!("a snippet needs a name of 1 to {MAX_NAME} characters");
    }
    if text.trim().is_empty() {
        bail!("the snippet has no text");
    }
    if text.len() > MAX_TEXT {
        bail!("the snippet is too long (at most {MAX_TEXT} bytes)");
    }
    let home = &ctx.paths.home;
    let mut all = load(home);
    let new = Snippet { name: name.to_string(), text: text.to_string(), secret };
    match all.iter().position(|s| s.name.eq_ignore_ascii_case(name)) {
        Some(at) => all[at] = new,
        None if all.len() >= MAX_SNIPPETS => bail!("there are {MAX_SNIPPETS} snippets already; remove one first"),
        None => all.push(new),
    }
    store(home, &all)
}

/// Remove a snippet. False when there was none with that name.
pub fn remove(ctx: &Ctx, name: &str) -> Result<bool> {
    let home = &ctx.paths.home;
    let mut all = load(home);
    let before = all.len();
    all.retain(|s| !s.name.eq_ignore_ascii_case(name.trim()));
    if all.len() == before {
        return Ok(false);
    }
    store(home, &all)?;
    Ok(true)
}

pub fn get(ctx: &Ctx, name: &str) -> Option<Snippet> {
    load(&ctx.paths.home).into_iter().find(|s| s.name.eq_ignore_ascii_case(name.trim()))
}

/// A text as clb may write it down: the text of every secret snippet replaced by its name.
/// (Very short secrets are left alone: replacing two letters everywhere would only garble text.)
pub fn redact(home: &Path, text: &str) -> String {
    let mut secrets: Vec<Snippet> = load(home).into_iter().filter(|s| s.secret && s.text.trim().chars().count() >= 4).collect();
    // The longest first, so that a secret that contains another one is replaced whole.
    secrets.sort_by_key(|s| std::cmp::Reverse(s.text.len()));
    let mut out = text.to_string();
    for secret in secrets {
        out = out.replace(secret.text.trim(), &format!("‹{}›", secret.name));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_secret_is_written_down_as_its_name() {
        let home = tempfile::tempdir().unwrap();
        let all = vec![
            Snippet { name: "db password".into(), text: "s3cr3t-P@ss".into(), secret: true },
            Snippet { name: "db url".into(), text: "postgres://app:s3cr3t-P@ss@db/app".into(), secret: true },
            Snippet { name: "review".into(), text: "Review this change for bugs.".into(), secret: false },
            Snippet { name: "pin".into(), text: "42".into(), secret: true },
        ];
        store(home.path(), &all).unwrap();
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(std::fs::metadata(file(home.path())).unwrap().permissions().mode() & 0o777, 0o600, "readable by the user only");
        assert_eq!(redact(home.path(), "log in with s3cr3t-P@ss and review"), "log in with ‹db password› and review");
        assert_eq!(redact(home.path(), "use postgres://app:s3cr3t-P@ss@db/app now"), "use ‹db url› now", "the longer secret is replaced whole");
        assert_eq!(redact(home.path(), "Review this change for bugs. The answer is 42."), "Review this change for bugs. The answer is 42.", "what is not secret, or too short to tell, stays");
        assert_eq!((preview(&all[0]), preview(&all[2])), ("••••••".to_string(), "Review this change for bugs.".to_string()));
        assert_eq!(redact(tempfile::tempdir().unwrap().path(), "nothing saved"), "nothing saved");
    }
}
