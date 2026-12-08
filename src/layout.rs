//! How the user arranged the sessions: groups of their own (workspaces that are not a folder) and
//! the order of the running sessions in the page's list. Kept in `layout.json` in clb's home.
//!
//! A session in a group belongs to that group only: it is not in its folder's workspace any more
//! until it is taken out again. Sessions are named by id; one that is forgotten leaves its group
//! and the order, and a resumed one takes the old one's place (`replace`).

use anyhow::{bail, Result};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Group {
    /// A short, stable handle (`g` and six hex digits), as a folder's is `w…`.
    pub key: String,
    pub name: String,
    /// Its sessions, in the order they were put in.
    #[serde(default)]
    pub sessions: Vec<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Layout {
    /// Running sessions in the order the user put them; the others follow in their own order.
    #[serde(default)]
    pub order: Vec<String>,
    #[serde(default)]
    pub groups: Vec<Group>,
}

fn file(home: &Path) -> PathBuf {
    home.join("layout.json")
}

/// The longest name a group can have.
const NAME_MAX: usize = 40;

pub fn load(home: &Path) -> Layout {
    std::fs::read_to_string(file(home)).ok().and_then(|text| serde_json::from_str(&text).ok()).unwrap_or_default()
}

pub fn save(home: &Path, layout: &Layout) -> Result<()> {
    crate::config::write_private(&file(home), &serde_json::to_string_pretty(layout)?)
}

/// Read, change and write the layout in one step.
pub fn edit<T>(home: &Path, change: impl FnOnce(&mut Layout) -> Result<T>) -> Result<T> {
    let mut layout = load(home);
    let out = change(&mut layout)?;
    save(home, &layout)?;
    Ok(out)
}

fn clean_name(name: &str) -> Result<String> {
    let name = name.split_whitespace().collect::<Vec<_>>().join(" ");
    if name.is_empty() {
        bail!("a group needs a name");
    }
    if name.chars().count() > NAME_MAX {
        bail!("a group's name can be {NAME_MAX} characters at most");
    }
    if name.eq_ignore_ascii_case("all") {
        bail!("\"All\" is the name of every session together; choose another name");
    }
    Ok(name)
}

impl Layout {
    /// The group a session is in.
    pub fn group_of(&self, id: &str) -> Option<&Group> {
        self.groups.iter().find(|g| g.sessions.iter().any(|s| s == id))
    }

    /// The group a user means: its handle, or its name (capital letters do not matter).
    pub fn find(&self, wanted: &str) -> Option<&Group> {
        let wanted = wanted.trim();
        self.groups.iter().find(|g| g.key == wanted).or_else(|| self.groups.iter().find(|g| g.name.eq_ignore_ascii_case(wanted)))
    }

    fn at(&self, wanted: &str) -> Result<usize> {
        let key = self.find(wanted).map(|g| g.key.clone());
        match key.and_then(|key| self.groups.iter().position(|g| g.key == key)) {
            Some(at) => Ok(at),
            None => bail!("no group is called {wanted:?} (see `clb ws`)"),
        }
    }

    /// A new, empty group. Returns its handle.
    pub fn create(&mut self, name: &str) -> Result<String> {
        let name = clean_name(name)?;
        if self.find(&name).is_some() {
            bail!("there is a group called {name:?} already");
        }
        let key = loop {
            let key = format!("g{}", &uuid::Uuid::new_v4().simple().to_string()[..6]);
            if self.groups.iter().all(|g| g.key != key) {
                break key;
            }
        };
        self.groups.push(Group { key: key.clone(), name, sessions: Vec::new() });
        Ok(key)
    }

    /// Put sessions into a group (made when there is none by that name). A session is in one
    /// group at most: it leaves the one it was in. Returns the group's handle.
    pub fn put(&mut self, group: &str, ids: &[String]) -> Result<String> {
        let key = match self.find(group) {
            Some(g) => g.key.clone(),
            None => self.create(group)?,
        };
        self.take_out(ids);
        let at = self.at(&key)?;
        for id in ids {
            if !self.groups[at].sessions.contains(id) {
                self.groups[at].sessions.push(id.clone());
            }
        }
        Ok(key)
    }

    /// Take sessions out of their groups: back to their folders' workspaces. Returns how many were in one.
    pub fn take_out(&mut self, ids: &[String]) -> usize {
        let mut taken = 0;
        for g in &mut self.groups {
            let before = g.sessions.len();
            g.sessions.retain(|s| !ids.contains(s));
            taken += before - g.sessions.len();
        }
        taken
    }

    pub fn rename(&mut self, group: &str, name: &str) -> Result<()> {
        let at = self.at(group)?;
        let name = clean_name(name)?;
        if self.find(&name).map_or(false, |g| g.key != self.groups[at].key) {
            bail!("there is a group called {name:?} already");
        }
        self.groups[at].name = name;
        Ok(())
    }

    /// Remove a group; its sessions go back to their folders' workspaces. Returns it.
    pub fn drop_group(&mut self, group: &str) -> Result<Group> {
        let at = self.at(group)?;
        Ok(self.groups.remove(at))
    }

    /// The running sessions in this order (the ones not named keep their places after them).
    pub fn set_order(&mut self, ids: &[String]) {
        let mut seen = std::collections::HashSet::new();
        self.order = ids.iter().filter(|id| seen.insert(id.as_str())).cloned().collect();
    }

    /// Where a session is in the user's order (None: it was never put anywhere).
    pub fn position(&self, id: &str) -> Option<usize> {
        self.order.iter().position(|s| s == id)
    }

    /// A resumed session takes the place of the one it came from: its group and its place.
    pub fn replace(&mut self, old: &str, new: &str) {
        for id in self.order.iter_mut().chain(self.groups.iter_mut().flat_map(|g| g.sessions.iter_mut())) {
            if id == old {
                *id = new.to_string();
            }
        }
    }

    /// Leave out sessions that no longer exist (forgotten). Returns whether anything changed.
    pub fn prune(&mut self, exists: impl Fn(&str) -> bool) -> bool {
        let before = self.clone();
        self.order.retain(|id| exists(id));
        for g in &mut self.groups {
            g.sessions.retain(|id| exists(id));
        }
        *self != before
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ids(list: &[&str]) -> Vec<String> {
        list.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn a_session_is_in_one_group_at_most() {
        let mut l = Layout::default();
        let review = l.put("Review", &ids(&["a1", "b2"])).unwrap();
        assert!(review.starts_with('g') && review.len() == 7);
        assert_eq!(l.group_of("a1").unwrap().name, "Review");
        // Into another group: it leaves the first one.
        let later = l.put("later", &ids(&["a1"])).unwrap();
        assert_eq!(l.group_of("a1").unwrap().key, later);
        assert_eq!(l.find("REVIEW").unwrap().sessions, ids(&["b2"]));
        // By its handle too, and nothing is put in twice.
        assert_eq!(l.put(&review, &ids(&["b2", "b2"])).unwrap(), review);
        assert_eq!(l.find(&review).unwrap().sessions, ids(&["b2"]));
        assert_eq!(l.take_out(&ids(&["a1", "zz"])), 1);
        assert!(l.group_of("a1").is_none());
    }

    #[test]
    fn names_are_checked() {
        let mut l = Layout::default();
        assert!(l.create("  ").is_err());
        assert!(l.create("all").is_err());
        assert!(l.create(&"x".repeat(41)).is_err());
        l.create("  two   words ").unwrap();
        assert_eq!(l.groups[0].name, "two words");
        assert!(l.create("Two Words").is_err(), "taken, whatever the capitals");
        l.create("other").unwrap();
        assert!(l.rename("other", "two words").is_err());
        l.rename("other", "Other one").unwrap();
        l.rename("Other one", "other one").unwrap();
        assert!(l.rename("nobody", "x").is_err());
        let dropped = l.drop_group("other one").unwrap();
        assert_eq!(dropped.name, "other one");
        assert_eq!(l.groups.len(), 1);
    }

    #[test]
    fn a_resumed_session_keeps_its_place_and_a_forgotten_one_leaves() {
        let mut l = Layout::default();
        l.set_order(&ids(&["c3", "a1", "c3", "b2"]));
        assert_eq!(l.order, ids(&["c3", "a1", "b2"]));
        l.put("g", &ids(&["a1"])).unwrap();
        l.replace("a1", "n9");
        assert_eq!(l.order, ids(&["c3", "n9", "b2"]));
        assert_eq!(l.group_of("n9").unwrap().name, "g");
        assert_eq!(l.position("b2"), Some(2));
        assert!(l.prune(|id| id != "c3"));
        assert_eq!(l.order, ids(&["n9", "b2"]));
        assert!(!l.prune(|_| true));
    }

    #[test]
    fn it_is_kept_in_a_private_file() {
        let home = tempfile::tempdir().unwrap();
        assert_eq!(load(home.path()), Layout::default());
        let key = edit(home.path(), |l| l.put("Review", &ids(&["a1"]))).unwrap();
        let again = load(home.path());
        assert_eq!(again.find("review").unwrap().key, key);
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(std::fs::metadata(home.path().join("layout.json")).unwrap().permissions().mode() & 0o777, 0o600);
    }
}
