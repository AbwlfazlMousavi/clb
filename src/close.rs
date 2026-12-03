//! Closing a session for real: the CLI process ends and nothing of it is left running.

use crate::config::Ctx;
use crate::journal;
use crate::registry;
use crate::tmux::Tmux;
use crate::util::{pid_alive, sleep_ms};
use anyhow::Result;
use serde_json::json;

#[derive(Debug, PartialEq)]
pub struct Closed {
    /// The CLI was running when the close started.
    pub was_running: bool,
    /// It did not leave by itself and had to be stopped.
    pub forced: bool,
    /// Checked at the end: the process no longer exists.
    pub gone: bool,
}

fn ended(tmux: &Tmux, name: &str, pid: i32) -> bool {
    match tmux.panes().get(name) {
        None => !pid_alive(pid),
        Some(pane) => pane.dead,
    }
}

fn wait_ended(tmux: &Tmux, name: &str, pid: i32, ms: u64) -> bool {
    let mut waited = 0;
    loop {
        if ended(tmux, name, pid) {
            return true;
        }
        if waited >= ms {
            return false;
        }
        sleep_ms(100);
        waited += 100;
    }
}

fn wait_dead(pid: i32, ms: u64) -> bool {
    let mut waited = 0;
    while pid_alive(pid) && waited < ms {
        sleep_ms(100);
        waited += 100;
    }
    !pid_alive(pid)
}

/// Close a session. First the CLI's own way out (Ctrl+C until it exits, which lets it save and
/// run its end-of-session steps), then the tmux session, then the process itself if it is still there.
pub fn close(ctx: &Ctx, id: &str, origin: &str) -> Result<Closed> {
    let view = registry::get(ctx, id)?;
    let dir = ctx.paths.session_dir(id);
    let tmux = ctx.tmux();
    let name = view.meta.tmux_name();
    let Some(pane) = tmux.panes().get(&name).cloned() else {
        return Ok(Closed { was_running: false, forced: false, gone: true });
    };
    let pid = pane.pid;
    let was_running = !pane.dead;
    let mut forced = false;

    if was_running {
        let mut left = false;
        for _ in 0..4 {
            let _ = tmux.send_keys(&name, &["C-c"]);
            if wait_ended(&tmux, &name, pid, 600) {
                left = true;
                break;
            }
        }
        if !left {
            left = wait_ended(&tmux, &name, pid, 2500);
        }
        forced = !left;
    }
    if tmux.has_session(&name) {
        let _ = tmux.kill_session(&name);
    }
    if !wait_dead(pid, 2000) {
        forced = true;
        unsafe { libc::kill(pid, libc::SIGTERM) };
        if !wait_dead(pid, 2000) {
            unsafe { libc::kill(pid, libc::SIGKILL) };
            wait_dead(pid, 1000);
        }
    }
    let gone = !pid_alive(pid);
    let _ = journal::append(&dir, "clb", "Closed", json!({"origin": origin, "forced": forced, "gone": gone}));
    Ok(Closed { was_running, forced, gone })
}
