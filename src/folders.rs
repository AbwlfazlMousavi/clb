//! Saved folders: a folder on this Mac kept under a short name, so a session can be started there
//! (or in a folder inside it) without typing the path. They are kept in `folders.json`.

use crate::config::{write_private, Ctx};
use crate::util::expand_tilde;
use anyhow::{anyhow, bail, Result};
use serde::{Deserialize, Serialize};
use std::path::PathBuf;

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct Folder {
    pub name: String,
    pub path: String,
}

fn file(ctx: &Ctx) -> PathBuf {
    ctx.paths.home.join("folders.json")
}

/// The saved folders, in the order they were saved.
pub fn load(ctx: &Ctx) -> Vec<Folder> {
    std::fs::read_to_string(file(ctx)).ok().and_then(|text| serde_json::from_str(&text).ok()).unwrap_or_default()
}

fn save(ctx: &Ctx, folders: &[Folder]) -> Result<()> {
    write_private(&file(ctx), &(serde_json::to_string_pretty(folders)? + "\n"))
}

/// A name is one word: letters and digits (of any language), `-`, `_` and `.`, starting with a
/// letter or a digit. So it can never look like a path or an option.
pub fn valid_name(name: &str) -> bool {
    let mut chars = name.chars();
    let Some(first) = chars.next() else { return false };
    first.is_alphanumeric() && name.chars().count() <= 40 && chars.all(|c| c.is_alphanumeric() || matches!(c, '-' | '_' | '.'))
}

/// Save a folder under a name. An existing name is given the new folder. Returns the saved entry
/// and whether the name existed before.
pub fn add(ctx: &Ctx, name: &str, path: &str) -> Result<(Folder, bool)> {
    let name = name.trim();
    if !valid_name(name) {
        bail!("{name:?} cannot be a folder name: use letters, digits, - _ . and start with a letter or a digit");
    }
    let mut folders = load(ctx);
    // The path may itself be written with a saved name (`work/api`).
    let (wanted, _) = expand(&folders, path);
    let dir = std::fs::canonicalize(&wanted).map_err(|_| anyhow!("the folder {} does not exist", wanted.display()))?;
    if !dir.is_dir() {
        bail!("{} is not a folder", dir.display());
    }
    let entry = Folder { name: name.to_string(), path: dir.display().to_string() };
    let existed = match folders.iter_mut().find(|f| f.name == name) {
        Some(old) => {
            *old = entry.clone();
            true
        }
        None => {
            folders.push(entry.clone());
            false
        }
    };
    save(ctx, &folders)?;
    Ok((entry, existed))
}

pub fn remove(ctx: &Ctx, name: &str) -> Result<Folder> {
    let mut folders = load(ctx);
    let index = folders.iter().position(|f| f.name == name).ok_or_else(|| anyhow!("no saved folder is named {name:?}"))?;
    let removed = folders.remove(index);
    save(ctx, &folders)?;
    Ok(removed)
}

/// What a typed folder means. Something that starts with `/`, `~` or `.` is a path. Otherwise the
/// part before the first `/` is looked up among the saved names: `work` is that folder and
/// `work/api` is the folder `api` inside it. Anything else is a path relative to where clb runs.
/// Returns the path, and the saved name when the text was exactly that name.
pub fn expand(folders: &[Folder], typed: &str) -> (PathBuf, Option<String>) {
    let typed = typed.trim();
    if typed.is_empty() {
        return (PathBuf::from("."), None);
    }
    if typed.starts_with(['/', '~', '.']) {
        return (expand_tilde(typed), None);
    }
    let (first, rest) = match typed.split_once('/') {
        Some((first, rest)) => (first, rest.trim_matches('/')),
        None => (typed, ""),
    };
    match folders.iter().find(|f| f.name == first) {
        Some(folder) if rest.is_empty() => (PathBuf::from(&folder.path), Some(folder.name.clone())),
        Some(folder) => (PathBuf::from(&folder.path).join(rest), None),
        None => (PathBuf::from(typed), None),
    }
}

/// The folders directly inside a folder, sorted, without hidden ones. At most `limit` are returned,
/// with the number there are in all.
pub fn children(dir: &std::path::Path, limit: usize) -> (Vec<PathBuf>, usize) {
    let mut found: Vec<PathBuf> = std::fs::read_dir(dir)
        .map(|entries| {
            entries
                .flatten()
                .map(|e| e.path())
                .filter(|p| p.is_dir() && !p.file_name().map_or(true, |n| n.to_string_lossy().starts_with('.')))
                .collect()
        })
        .unwrap_or_default();
    found.sort_by_key(|p| p.file_name().map(|n| n.to_string_lossy().to_lowercase()).unwrap_or_default());
    let total = found.len();
    found.truncate(limit);
    (found, total)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::Config;
    use crate::paths::Paths;

    fn ctx(home: &std::path::Path) -> Ctx {
        Ctx { paths: Paths { home: home.to_path_buf() }, cfg: toml::from_str::<Config>("").unwrap() }
    }

    #[test]
    fn names_are_single_words() {
        for good in ["work", "shop-api", "v2.1", "پروژه", "a", "3d_print"] {
            assert!(valid_name(good), "{good}");
        }
        for bad in ["", "a b", "a/b", "../x", "~home", "-flag", ".hidden", "_x", "a;b", "a\nb", &"x".repeat(41)] {
            assert!(!valid_name(bad), "{bad}");
        }
    }

    #[test]
    fn saving_listing_replacing_and_removing() {
        let home = tempfile::tempdir().unwrap();
        let work = tempfile::tempdir().unwrap();
        let sub = work.path().join("api");
        std::fs::create_dir(&sub).unwrap();
        let ctx = ctx(home.path());
        assert!(load(&ctx).is_empty());

        let (saved, existed) = add(&ctx, "work", &work.path().display().to_string()).unwrap();
        assert!(!existed);
        assert_eq!(saved.path, work.path().canonicalize().unwrap().display().to_string(), "the full real path is kept");
        // A saved name can be used to save a folder inside it.
        let (api, _) = add(&ctx, "api", "work/api").unwrap();
        assert_eq!(api.path, sub.canonicalize().unwrap().display().to_string());
        assert_eq!(load(&ctx).iter().map(|f| f.name.as_str()).collect::<Vec<_>>(), ["work", "api"]);

        // The same name again points it at the new folder.
        let (_, existed) = add(&ctx, "work", &sub.display().to_string()).unwrap();
        assert!(existed);
        assert_eq!(load(&ctx).len(), 2);
        assert_eq!(load(&ctx)[0].path, api.path);

        assert!(add(&ctx, "bad name", &work.path().display().to_string()).is_err());
        assert!(add(&ctx, "gone", "/definitely/not/here").is_err());
        let a_file = work.path().join("file.txt");
        std::fs::write(&a_file, "x").unwrap();
        assert!(add(&ctx, "file", &a_file.display().to_string()).is_err());

        assert_eq!(remove(&ctx, "work").unwrap().name, "work");
        assert!(remove(&ctx, "work").is_err());
        assert_eq!(load(&ctx).len(), 1);
    }

    #[test]
    fn what_typed_text_means() {
        let folders = vec![
            Folder { name: "work".into(), path: "/data/work".into() },
            Folder { name: "api".into(), path: "/data/work/api".into() },
        ];
        let path = |typed: &str| expand(&folders, typed).0.display().to_string();
        assert_eq!(expand(&folders, "work"), (PathBuf::from("/data/work"), Some("work".into())));
        assert_eq!(expand(&folders, " work/ "), (PathBuf::from("/data/work"), Some("work".into())));
        assert_eq!(expand(&folders, "work/api/v2"), (PathBuf::from("/data/work/api/v2"), None));
        // Real paths are never looked up as names.
        assert_eq!(path("/work"), "/work");
        assert_eq!(path("./work"), "./work");
        assert_eq!(path("../work"), "../work");
        assert!(path("~/work").ends_with("/work") && !path("~/work").starts_with('~'));
        // Not a saved name: an ordinary relative path.
        assert_eq!(expand(&folders, "other/x"), (PathBuf::from("other/x"), None));
        assert_eq!(expand(&folders, "Work"), (PathBuf::from("Work"), None), "names are matched exactly");
        assert_eq!(path(""), ".");
    }

    #[test]
    fn listing_the_folders_inside_a_folder() {
        let dir = tempfile::tempdir().unwrap();
        for name in ["beta", "Alpha", ".git", "gamma"] {
            std::fs::create_dir(dir.path().join(name)).unwrap();
        }
        std::fs::write(dir.path().join("a-file"), "x").unwrap();
        let names = |limit| -> (Vec<String>, usize) {
            let (found, total) = children(dir.path(), limit);
            (found.iter().map(|p| p.file_name().unwrap().to_string_lossy().to_string()).collect(), total)
        };
        assert_eq!(names(10), (vec!["Alpha".to_string(), "beta".into(), "gamma".into()], 3));
        assert_eq!(names(2), (vec!["Alpha".to_string(), "beta".into()], 3));
        assert_eq!(children(std::path::Path::new("/definitely/not/here"), 5), (vec![], 0));
    }
}
