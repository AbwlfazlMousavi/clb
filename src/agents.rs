//! The CLI's own list of live sessions, `claude agents --json`. clb uses it for two things only:
//! to correct a status the hooks cannot report (a turn interrupted from the keyboard, a picker left
//! open) and to show sessions that were started outside clb. clb works without it.

use crate::accounts::claude_command;
use crate::config::{Account, Config, Ctx};
use crate::journal;
use crate::state::{SessionView, Status};
use crate::util::now_ms;
use serde_json::{json, Value};
use std::io::Read;
use std::process::Stdio;
use std::time::{Duration, Instant};

#[derive(Clone, Debug, Default, PartialEq)]
pub struct AgentInfo {
    pub pid: i32,
    pub session_id: String,
    pub cwd: String,
    pub name: String,
    /// `busy`, `waiting` or `idle`.
    pub status: String,
    pub waiting_for: String,
    pub kind: String,
}

pub fn parse(text: &str) -> Option<Vec<AgentInfo>> {
    let value: Value = serde_json::from_str(text).ok()?;
    let s = |v: &Value, k: &str| v.get(k).and_then(Value::as_str).unwrap_or("").to_string();
    Some(
        value
            .as_array()?
            .iter()
            .filter(|v| v.is_object())
            .map(|v| AgentInfo {
                pid: v.get("pid").and_then(Value::as_i64).unwrap_or(0) as i32,
                session_id: s(v, "sessionId"),
                cwd: s(v, "cwd"),
                name: s(v, "name"),
                status: s(v, "status"),
                waiting_for: s(v, "waitingFor"),
                kind: s(v, "kind"),
            })
            .collect(),
    )
}

/// The live sessions of one account, or `None` when the CLI could not say.
pub fn probe(cfg: &Config, account: &Account) -> Option<Vec<AgentInfo>> {
    if account.provider == crate::config::Provider::Codex { return None; }
    let mut child = claude_command(cfg, account)
        .args(["agents", "--json"])
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .ok()?;
    let mut stdout = child.stdout.take()?;
    let reader = std::thread::spawn(move || {
        let mut text = String::new();
        let _ = stdout.read_to_string(&mut text);
        text
    });
    let deadline = Instant::now() + Duration::from_secs(15);
    loop {
        match child.try_wait() {
            Ok(Some(status)) => {
                let text = reader.join().ok()?;
                return if status.success() { parse(&text) } else { None };
            }
            Ok(None) if Instant::now() < deadline => std::thread::sleep(Duration::from_millis(40)),
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                return None;
            }
        }
    }
}

fn matching<'a>(view: &SessionView, agents: &'a [AgentInfo]) -> Option<&'a AgentInfo> {
    agents
        .iter()
        .find(|a| Some(a.pid) == view.pid && a.pid > 0)
        .or_else(|| agents.iter().find(|a| !a.session_id.is_empty() && view.claude_ids.contains(&a.session_id)))
}

/// What the CLI's list changes about a view: the status to record, if the two disagree.
/// A disagreement right after an event is ignored, because the CLI's list may lag behind.
pub fn correction(view: &SessionView, agent: &AgentInfo, now_ms: u64) -> Option<Value> {
    let settled = now_ms.saturating_sub(view.last_ts) > 4000;
    let change = match (agent.status.as_str(), &view.status) {
        ("idle", Status::Busy | Status::Waiting(_)) => settled,
        ("busy", Status::Waiting(_)) => settled,
        ("waiting", Status::Busy | Status::Idle) => settled,
        _ => false,
    };
    change.then(|| json!({"status": agent.status, "waiting_for": agent.waiting_for}))
}

/// Compare clb's running sessions with the CLI's list and record the corrections.
/// Only accounts that have a session worth checking are asked. Returns how many were corrected.
pub fn reconcile(ctx: &Ctx, views: &[SessionView], only_active: bool) -> usize {
    let mut corrected = 0;
    for account in &ctx.cfg.accounts {
        let mine: Vec<&SessionView> = views
            .iter()
            .filter(|v| v.alive && v.meta.account == account.name)
            .filter(|v| !only_active || matches!(v.status, Status::Busy | Status::Waiting(_)))
            .collect();
        if mine.is_empty() {
            continue;
        }
        let Some(agents) = probe(&ctx.cfg, account) else { continue };
        for view in mine {
            let Some(agent) = matching(view, &agents) else { continue };
            if let Some(payload) = correction(view, agent, now_ms()) {
                if journal::append(&ctx.paths.session_dir(&view.meta.id), "clb", "Probe", payload).is_ok() {
                    corrected += 1;
                }
            }
        }
    }
    corrected
}

/// Sessions the CLI lists that clb did not start, per account. They can be seen, not controlled.
pub fn others(ctx: &Ctx, views: &[SessionView]) -> Vec<(String, AgentInfo)> {
    let mut found = Vec::new();
    for account in ctx.cfg.shown() {
        let Some(agents) = probe(&ctx.cfg, account) else { continue };
        for agent in agents {
            let ours = views.iter().any(|v| {
                v.meta.account == account.name && (v.pid == Some(agent.pid) || v.claude_ids.contains(&agent.session_id))
            });
            if !ours {
                found.push((account.name.clone(), agent));
            }
        }
    }
    found
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::state::SessionMeta;

    fn view(status: Status, last_ts: u64) -> SessionView {
        SessionView {
            name: "n".into(),
            named_by: "folder",
            meta: SessionMeta {
                id: "k3f9".into(),
                account: "a".into(),
                config_dir: String::new(),
                cwd: "/".into(),
                name: "n".into(),
                argv: vec![],
                created_at: 0,
                origin: "local".into(),
                headless: false,
            },
            status,
            alive: true,
            pid: Some(500),
            attached: false,
            claude_ids: vec!["s1".into()],
            last_prompt: None,
            last_result: None,
            last_result_ts: 0,
            pending: None,
            dialog_seq: 0,
            last_ts,
            model: None,
            permission_mode: None,
        }
    }

    #[test]
    fn parses_the_cli_output() {
        let text = r#"[{"pid":500,"kind":"interactive","startedAt":1,"sessionId":"s1","status":"waiting","waitingFor":"permission prompt","cwd":"/p","name":"x"},{"pid":"bad"},7]"#;
        let agents = parse(text).unwrap();
        assert_eq!(agents.len(), 2);
        assert_eq!(agents[0].pid, 500);
        assert_eq!(agents[0].waiting_for, "permission prompt");
        assert_eq!(agents[1].pid, 0);
        assert!(parse("not json").is_none());
        assert!(parse("{}").is_none());
    }

    #[test]
    fn corrects_only_settled_disagreements() {
        let idle = AgentInfo { pid: 500, status: "idle".into(), ..Default::default() };
        // Interrupted from the keyboard: the hooks still say busy.
        assert!(correction(&view(Status::Busy, 1_000), &idle, 10_000).is_some());
        // The same, but the last event is one second old: the list may just be behind.
        assert!(correction(&view(Status::Busy, 9_000), &idle, 10_000).is_none());
        assert!(correction(&view(Status::Idle, 1_000), &idle, 10_000).is_none());

        let waiting = AgentInfo { pid: 500, status: "waiting".into(), waiting_for: "dialog open".into(), ..Default::default() };
        let fix = correction(&view(Status::Idle, 1_000), &waiting, 10_000).unwrap();
        assert_eq!(fix["waiting_for"], "dialog open");

        let busy = AgentInfo { pid: 500, status: "busy".into(), ..Default::default() };
        assert!(correction(&view(Status::Waiting("permission".into()), 1_000), &busy, 10_000).is_some());
        assert!(correction(&view(Status::Idle, 1_000), &busy, 10_000).is_none());
    }

    #[test]
    fn matches_by_pid_then_by_session_id() {
        let v = view(Status::Busy, 0);
        let by_pid = [AgentInfo { pid: 500, session_id: "other".into(), ..Default::default() }];
        assert!(matching(&v, &by_pid).is_some());
        let by_id = [AgentInfo { pid: 9, session_id: "s1".into(), ..Default::default() }];
        assert!(matching(&v, &by_id).is_some());
        let neither = [AgentInfo { pid: 9, session_id: "zz".into(), ..Default::default() }];
        assert!(matching(&v, &neither).is_none());
    }
}
