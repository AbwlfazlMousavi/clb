use anyhow::{Context, Result};
use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;

/// Where clb keeps its files: `$CLB_HOME`, else `~/.clb`.
#[derive(Clone, Debug)]
pub struct Paths {
    pub home: PathBuf,
}

impl Default for Paths {
    fn default() -> Self {
        Self::new()
    }
}

impl Paths {
    pub fn new() -> Self {
        let home = match std::env::var_os("CLB_HOME") {
            Some(v) if !v.is_empty() => PathBuf::from(v),
            _ => crate::util::home_dir().join(".clb"),
        };
        Paths { home }
    }

    pub fn config(&self) -> PathBuf {
        self.home.join("config.toml")
    }
    pub fn run_dir(&self) -> PathBuf {
        self.home.join("run")
    }
    pub fn tmux_sock(&self) -> PathBuf {
        self.run_dir().join("tmux.sock")
    }
    pub fn tmux_conf(&self) -> PathBuf {
        self.home.join("tmux.conf")
    }
    pub fn sessions_dir(&self) -> PathBuf {
        self.home.join("sessions")
    }
    pub fn session_dir(&self, id: &str) -> PathBuf {
        self.sessions_dir().join(id)
    }
    pub fn lock_flag(&self) -> PathBuf {
        self.home.join("locked")
    }

    /// Create the folders, private to the user.
    pub fn ensure(&self) -> Result<()> {
        for dir in [self.home.clone(), self.run_dir(), self.sessions_dir()] {
            std::fs::create_dir_all(&dir).with_context(|| format!("cannot create {}", dir.display()))?;
            std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700))
                .with_context(|| format!("cannot set permissions on {}", dir.display()))?;
        }
        Ok(())
    }
}
