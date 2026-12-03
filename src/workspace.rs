//! Workspaces: the sessions that run in the same folder belong together. A workspace is that
//! folder. Nothing is stored for it: it exists while a session of it does.

use crate::config::Ctx;
use crate::folders::{self, Folder};
use crate::state::{SessionView, Status};
use std::path::Path;

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Workspace {
    /// A short, stable handle for the folder (for a button or a link).
    pub key: String,
    /// The name the folder was saved under, else the folder's own name.
    pub name: String,
    pub path: String,
    /// Its running sessions, and how many of them work or wait for the user.
    pub open: usize,
    pub working: usize,
    pub waiting: usize,
    pub closed: usize,
}

/// The handle of a folder: `w` and six hex digits.
pub fn key(path: &str) -> String {
    let mut hash: u32 = 0x811c_9dc5;
    for byte in path.bytes() {
        hash = (hash ^ byte as u32).wrapping_mul(0x0100_0193);
    }
    format!("w{:06x}", hash & 0x00ff_ffff)
}

/// The workspaces of these sessions: those with a running session first, each group by name.
pub fn named(views: &[SessionView], saved: &[Folder]) -> Vec<Workspace> {
    let mut found: Vec<Workspace> = Vec::new();
    for v in views {
        let at = match found.iter().position(|w| w.path == v.meta.cwd) {
            Some(at) => at,
            None => {
                found.push(Workspace { key: key(&v.meta.cwd), path: v.meta.cwd.clone(), ..Workspace::default() });
                found.len() - 1
            }
        };
        let space = &mut found[at];
        match &v.status {
            Status::Exited => space.closed += 1,
            status => {
                space.open += 1;
                space.working += matches!(status, Status::Busy | Status::Background(_)) as usize;
                space.waiting += matches!(status, Status::Waiting(_) | Status::NeedsAttention) as usize;
            }
        }
    }
    let own = |path: &str| {
        let last = Path::new(path).file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_else(|| path.to_string());
        saved.iter().find(|f| f.path == path).map(|f| f.name.clone()).unwrap_or(last)
    };
    let names: Vec<String> = found.iter().map(|w| own(&w.path)).collect();
    for (i, space) in found.iter_mut().enumerate() {
        // Two folders with the same name are told apart by the folder they are in.
        let twice = names.iter().filter(|n| **n == names[i]).count() > 1;
        let parent = Path::new(&space.path).parent().and_then(|p| p.file_name()).map(|n| n.to_string_lossy().to_string());
        space.name = match (twice, parent) {
            (true, Some(parent)) => format!("{} ({parent})", names[i]),
            _ => names[i].clone(),
        };
    }
    found.sort_by_key(|w| (w.open == 0, w.name.to_lowercase()));
    found
}

pub fn list(ctx: &Ctx, views: &[SessionView]) -> Vec<Workspace> {
    named(views, &folders::load(ctx))
}

/// The workspace a user means: its handle, its name (capital letters do not matter) or its folder.
pub fn find<'a>(spaces: &'a [Workspace], wanted: &str) -> Option<&'a Workspace> {
    let wanted = wanted.trim();
    spaces.iter().find(|w| w.key == wanted || w.path == wanted).or_else(|| spaces.iter().find(|w| w.name.eq_ignore_ascii_case(wanted)))
}

/// One short line about a workspace: `shop-api · 11 open · 6 working · 1 waiting`.
pub fn line(space: &Workspace) -> String {
    let mut parts = vec![space.name.clone(), format!("{} open", space.open)];
    if space.working > 0 {
        parts.push(format!("{} working", space.working));
    }
    if space.waiting > 0 {
        parts.push(format!("{} waiting", space.waiting));
    }
    parts.join(" · ")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::state::{Fold, SessionMeta};

    fn session(id: &str, cwd: &str, status: Status) -> SessionView {
        let meta = SessionMeta { id: id.into(), cwd: cwd.into(), ..SessionMeta::default() };
        let mut view = crate::state::view(&meta, &Fold::default(), None, 0);
        view.status = status;
        view
    }

    #[test]
    fn sessions_of_one_folder_are_one_workspace() {
        let views = vec![
            session("aa11", "/work/shop", Status::Busy),
            session("bb22", "/work/api", Status::Idle),
            session("cc33", "/work/shop", Status::Waiting("permission".into())),
            session("dd44", "/work/shop", Status::Background("shell response".into())),
            session("ee55", "/old/notes", Status::Exited),
        ];
        let saved = vec![Folder { name: "store".into(), path: "/work/shop".into() }];
        let spaces = named(&views, &saved);
        let rows: Vec<(&str, usize, usize, usize, usize)> = spaces.iter().map(|w| (w.name.as_str(), w.open, w.working, w.waiting, w.closed)).collect();
        // The saved name is used; a folder with only closed sessions comes last.
        assert_eq!(rows, [("api", 1, 0, 0, 0), ("store", 3, 2, 1, 0), ("notes", 0, 0, 0, 1)]);
        assert_eq!(line(&spaces[1]), "store · 3 open · 2 working · 1 waiting");
        assert_eq!(line(&spaces[0]), "api · 1 open");
        // Found by handle, name or folder.
        let handle = key("/work/shop");
        assert!(handle.len() == 7 && handle.starts_with('w'));
        assert_eq!(find(&spaces, &handle).map(|w| w.name.as_str()), Some("store"));
        assert_eq!(find(&spaces, "API").map(|w| w.path.as_str()), Some("/work/api"));
        assert_eq!(find(&spaces, "/old/notes").map(|w| w.name.as_str()), Some("notes"));
        assert!(find(&spaces, "nothing").is_none());
    }

    #[test]
    fn folders_with_the_same_name_are_told_apart() {
        let views = vec![session("aa11", "/one/app", Status::Idle), session("bb22", "/two/app", Status::Idle)];
        let names: Vec<String> = named(&views, &[]).into_iter().map(|w| w.name).collect();
        assert_eq!(names, ["app (one)", "app (two)"]);
        assert_ne!(key("/one/app"), key("/two/app"));
    }
}
