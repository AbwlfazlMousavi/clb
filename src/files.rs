//! Files and pictures put into a message on the page: dropped on the message box, pasted into
//! it, or picked with Attach. The browser gives the page a file's bytes, never its path, so the
//! page sends the bytes here; they are kept in `~/.clb/files` (private to the user) and the message
//! names them by their path, the way a file dropped into Claude's terminal is named. A picture's
//! path is pasted on its own, so Claude attaches the picture (`[Image #N]`).

use crate::input::Part;
use crate::paths::Paths;
use anyhow::{bail, Context, Result};
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};

/// The largest file the page can put into a message.
pub const MAX_SIZE: usize = 32 * 1024 * 1024;

/// Files older than this are removed when the next one is kept.
const KEEP_DAYS: u64 = 30;

pub fn dir(paths: &Paths) -> PathBuf {
    paths.home.join("files")
}

/// A file that was kept.
#[derive(Debug, PartialEq)]
pub struct Kept {
    /// Its name in `~/.clb/files`: what a message names it by.
    pub token: String,
    pub path: PathBuf,
    /// One of the kinds of picture Claude attaches (PNG, JPEG, GIF, WebP), by its content.
    pub image: bool,
}

/// The kind of picture the bytes are, by their first bytes: its usual extension.
pub fn image_kind(bytes: &[u8]) -> Option<&'static str> {
    if bytes.starts_with(b"\x89PNG\r\n\x1a\n") {
        Some("png")
    } else if bytes.starts_with(b"\xff\xd8\xff") {
        Some("jpg")
    } else if bytes.starts_with(b"GIF87a") || bytes.starts_with(b"GIF89a") {
        Some("gif")
    } else if bytes.len() >= 12 && &bytes[..4] == b"RIFF" && &bytes[8..12] == b"WEBP" {
        Some("webp")
    } else {
        None
    }
}

/// A file name that is safe on the command line and in a message: letters, digits, `.`, `-`
/// and `_`; anything else becomes `-`. Never empty, never hidden, at most 80 characters.
pub fn safe_name(name: &str) -> String {
    let base = name.rsplit(['/', '\\']).next().unwrap_or("");
    let mut out = String::new();
    for c in base.chars() {
        let c = if c.is_alphanumeric() || matches!(c, '.' | '-' | '_') { c } else { '-' };
        if c == '-' && out.ends_with('-') {
            continue;
        }
        out.push(c);
    }
    let out = out.trim_matches(|c| c == '-' || c == '.').to_string();
    let out = if out.is_empty() { "file".to_string() } else { out };
    if out.chars().count() <= 80 {
        return out;
    }
    // Keep the extension when the name is cut.
    let ext = out.rsplit_once('.').map(|(_, e)| e).filter(|e| e.len() <= 10).unwrap_or("");
    let head: String = out.chars().take(80 - ext.len() - 1).collect();
    if ext.is_empty() { head } else { format!("{head}.{ext}") }
}

/// Keep a file the page sent: under a name of its own, with a picture's real extension.
pub fn keep(paths: &Paths, name: &str, bytes: &[u8]) -> Result<Kept> {
    if bytes.len() > MAX_SIZE {
        bail!("the file is larger than {} MB", MAX_SIZE / 1024 / 1024);
    }
    let dir = dir(paths);
    std::fs::create_dir_all(&dir).with_context(|| format!("cannot create {}", dir.display()))?;
    std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700))?;
    prune(&dir);
    let kind = image_kind(bytes);
    let mut name = safe_name(name);
    if let Some(ext) = kind {
        let has = name.rsplit_once('.').map(|(_, e)| e.to_ascii_lowercase());
        let fits = matches!((ext, has.as_deref()), ("jpg", Some("jpg" | "jpeg")) | ("png", Some("png")) | ("gif", Some("gif")) | ("webp", Some("webp")));
        if !fits {
            name = format!("{name}.{ext}");
        }
    }
    let id = uuid::Uuid::new_v4().simple().to_string();
    let token = format!("{}-{name}", &id[..8]);
    let path = dir.join(&token);
    std::fs::write(&path, bytes).with_context(|| format!("cannot write {}", path.display()))?;
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600))?;
    Ok(Kept { token, path, image: kind.is_some() })
}

/// The path of a kept file, from its token; `None` when there is no such file. A token is only
/// ever a name in `~/.clb/files`, never a path.
pub fn find(paths: &Paths, token: &str) -> Option<Kept> {
    if token.is_empty() || token.starts_with('.') || token.contains(['/', '\\']) || token != safe_name(token) {
        return None;
    }
    let path = dir(paths).join(token);
    if !path.is_file() {
        return None;
    }
    let mut head = [0u8; 12];
    let read = std::fs::File::open(&path).and_then(|mut f| std::io::Read::read(&mut f, &mut head)).ok()?;
    Some(Kept { token: token.to_string(), image: image_kind(&head[..read]).is_some(), path })
}

/// Remove the files that were kept more than `KEEP_DAYS` ago.
fn prune(dir: &Path) {
    let Ok(entries) = std::fs::read_dir(dir) else { return };
    let limit = std::time::Duration::from_secs(KEEP_DAYS * 24 * 3600);
    for entry in entries.flatten() {
        let old = entry.metadata().and_then(|m| m.modified()).ok().and_then(|t| t.elapsed().ok()).map_or(false, |age| age > limit);
        if old {
            let _ = std::fs::remove_file(entry.path());
        }
    }
}

/// A message from the page: its text, with marks like `[Image #1]` or `[File #2 notes.txt]` in it,
/// and the kept file each mark stands for. A picture becomes a part of its own (its path is
/// pasted alone, so Claude attaches it); any other file becomes its path in the text.
pub fn parts(paths: &Paths, text: &str, marks: &[(String, String)]) -> Result<Vec<Part>> {
    let mut found = Vec::new();
    for (mark, token) in marks {
        if mark.is_empty() || !text.contains(mark.as_str()) {
            continue;
        }
        let Some(kept) = find(paths, token) else {
            bail!("the file of {mark} is not there any more; put it into the message again");
        };
        found.push((mark.as_str(), kept));
    }
    let mut parts: Vec<Part> = Vec::new();
    let mut rest = text;
    loop {
        // The mark that comes first in what is left.
        let next = found.iter().filter_map(|(mark, kept)| rest.find(mark).map(|at| (at, *mark, kept))).min_by_key(|(at, mark, _)| (*at, usize::MAX - mark.len()));
        let Some((at, mark, kept)) = next else {
            parts.push(Part::Text(rest.to_string()));
            break;
        };
        parts.push(Part::Text(rest[..at].to_string()));
        parts.push(if kept.image { Part::Image(kept.path.clone()) } else { Part::Text(kept.path.display().to_string()) });
        rest = &rest[at + mark.len()..];
    }
    Ok(crate::input::clean_parts(&parts))
}

#[cfg(test)]
mod tests {
    use super::*;

    const PNG: &[u8] = b"\x89PNG\r\n\x1a\n\0\0\0\rIHDR";

    fn paths() -> (tempfile::TempDir, Paths) {
        let dir = tempfile::tempdir().unwrap();
        let paths = Paths { home: dir.path().to_path_buf() };
        (dir, paths)
    }

    #[test]
    fn names_are_made_safe() {
        assert_eq!(safe_name("Screen Shot 2026-12-05 at 10.12.01.png"), "Screen-Shot-2026-12-05-at-10.12.01.png");
        assert_eq!(safe_name("../../etc/passwd"), "passwd");
        assert_eq!(safe_name(".env"), "env");
        assert_eq!(safe_name("گزارش نهایی.pdf"), "گزارش-نهایی.pdf");
        assert_eq!(safe_name("$(rm -rf).txt"), "rm-rf-.txt");
        assert_eq!(safe_name(""), "file");
        let long = format!("{}.json", "a".repeat(200));
        assert_eq!(safe_name(&long).chars().count(), 80);
        assert!(safe_name(&long).ends_with("a.json"));
    }

    #[test]
    fn a_picture_is_known_by_its_content() {
        assert_eq!(image_kind(PNG), Some("png"));
        assert_eq!(image_kind(b"\xff\xd8\xff\xe0JFIF"), Some("jpg"));
        assert_eq!(image_kind(b"GIF89a.."), Some("gif"));
        assert_eq!(image_kind(b"RIFF\0\0\0\0WEBPVP8 "), Some("webp"));
        assert_eq!(image_kind(b"%PDF-1.7"), None);
        assert_eq!(image_kind(b""), None);
    }

    #[test]
    fn files_are_kept_found_and_put_into_a_message() {
        let (_dir, paths) = paths();
        let shot = keep(&paths, "my shot.png", PNG).unwrap();
        assert!(shot.image && shot.token.ends_with("-my-shot.png"), "{shot:?}");
        assert_eq!(std::fs::metadata(&shot.path).unwrap().permissions().mode() & 0o777, 0o600);
        assert_eq!(std::fs::metadata(dir(&paths)).unwrap().permissions().mode() & 0o777, 0o700);
        // A picture without its extension gets it; a file named .png that is no picture is a file.
        let pasted = keep(&paths, "image", PNG).unwrap();
        assert!(pasted.image && pasted.token.ends_with("-image.png"));
        let fake = keep(&paths, "fake.png", b"hello").unwrap();
        assert!(!fake.image);
        let notes = keep(&paths, "notes.txt", b"some notes").unwrap();

        assert_eq!(find(&paths, &shot.token), Some(Kept { token: shot.token.clone(), path: shot.path.clone(), image: true }));
        for token in ["", "../config.toml", "/etc/passwd", ".hidden", "no-such-file", "a b"] {
            assert_eq!(find(&paths, token), None, "{token}");
        }

        let marks = vec![
            ("[Image #1]".to_string(), shot.token.clone()),
            ("[File #2 notes.txt]".to_string(), notes.token.clone()),
            ("[Image #3]".to_string(), "not-there.png".to_string()),
        ];
        let parts = parts(&paths, "look at [Image #1] and [File #2 notes.txt], then [Image #1] again", &marks[..2]).unwrap();
        assert_eq!(
            parts,
            [
                Part::Text("look at ".into()),
                Part::Image(shot.path.clone()),
                Part::Text(format!(" and {}, then ", notes.path.display())),
                Part::Image(shot.path.clone()),
                Part::Text(" again".into()),
            ]
        );
        // A mark that is not in the text is not needed; one that is, and whose file is gone, is an error.
        assert!(super::parts(&paths, "only text", &marks).is_ok());
        assert!(super::parts(&paths, "and [Image #3]", &marks).unwrap_err().to_string().contains("[Image #3]"));
        // `[Image #1]` is not taken for the start of `[Image #10]`.
        let marks = vec![("[Image #1]".to_string(), shot.token.clone()), ("[Image #10]".to_string(), pasted.token.clone())];
        let parts = super::parts(&paths, "[Image #10][Image #1]", &marks).unwrap();
        assert_eq!(parts, [Part::Image(pasted.path.clone()), Part::Image(shot.path.clone())]);
    }

    #[test]
    fn too_large_is_refused() {
        let (_dir, paths) = paths();
        assert!(keep(&paths, "big.bin", &vec![0u8; MAX_SIZE + 1]).is_err());
    }
}
