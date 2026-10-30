//! One agent per file at a time. Several agents can be working in the same
//! project at once — the Agent panel's, a collaboration panel's, and
//! teammates' agents mirrored in from a shared session — so each checks here
//! before writing a file and records its own claim. People typing are never
//! blocked; this only coordinates agents.

use gpui::{App, Global, SharedString};
use std::collections::HashMap;
use std::time::{Duration, Instant};

/// Which of this user's own agents holds a file.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LocalAgent {
    /// One thread of the Agent panel. Threads are told apart so two of them
    /// working at once can't overwrite each other's edits.
    AgentPanel { thread: u64 },
    /// The collaboration panel's own agent.
    TeamAgent,
}

impl LocalAgent {
    /// How `self` is named to `asker` when it holds a file `asker` wants.
    fn label_for(self, asker: LocalAgent) -> &'static str {
        match (self, asker) {
            (LocalAgent::AgentPanel { .. }, LocalAgent::AgentPanel { .. }) => {
                "another thread in your Agent panel"
            }
            (LocalAgent::AgentPanel { .. }, LocalAgent::TeamAgent) => "your Agent panel",
            (LocalAgent::TeamAgent, _) => "your I-mode agent",
        }
    }
}

struct LocalClaim {
    agent: LocalAgent,
    touched: Instant,
    // Cleared when the agent's turn ends. A finished agent no longer blocks
    // this user's other agents (its edits are already in the file), but the
    // claim is still shown to teammates until the file is synced.
    working: bool,
}

/// A claim nobody has touched for this long is treated as abandoned, so a
/// crashed or forgotten agent can't lock a file forever.
pub const CLAIM_IDLE_TIMEOUT: Duration = Duration::from_secs(10 * 60);

/// One agent per file at a time: claims by this user's agents, plus the
/// claims teammates' agents hold (mirrored in by the collaboration panel).
/// Agents check here before writing; humans typing are never blocked.
#[derive(Default)]
struct FileClaims {
    local: HashMap<String, LocalClaim>,
    // path -> who holds it, e.g. "laura's agent".
    team: HashMap<String, SharedString>,
}

impl Global for FileClaims {}

/// Who else is editing `path`, if anyone, from `agent`'s point of view.
pub fn claim_conflict(cx: &App, path: &str, agent: LocalAgent) -> Option<SharedString> {
    let claims = cx.try_global::<FileClaims>()?;
    if let Some(holder) = claims.team.get(path) {
        return Some(holder.clone());
    }
    match claims.local.get(path) {
        Some(claim)
            if claim.working && claim.agent != agent && claim.touched.elapsed() < CLAIM_IDLE_TIMEOUT =>
        {
            Some(claim.agent.label_for(agent).into())
        }
        _ => None,
    }
}

/// Another of this user's agents edited `path` recently, even if it has
/// finished. Its work may not be what `agent` last saw.
pub fn recently_edited_by_other(cx: &App, path: &str, agent: LocalAgent) -> Option<SharedString> {
    let claim = cx.try_global::<FileClaims>()?.local.get(path)?;
    (claim.agent != agent && claim.touched.elapsed() < CLAIM_IDLE_TIMEOUT)
        .then(|| claim.agent.label_for(agent).into())
}

/// Records (or refreshes) `agent`'s claim on `path`.
pub fn claim_locally(cx: &mut App, path: String, agent: LocalAgent) {
    cx.default_global::<FileClaims>().local.insert(
        path,
        LocalClaim {
            agent,
            touched: Instant::now(),
            working: true,
        },
    );
}

/// `agent` stopped (its turn ended or was cancelled): its files stop
/// blocking this user's other agents.
pub fn finish_turn(cx: &mut App, agent: LocalAgent) {
    for claim in cx.default_global::<FileClaims>().local.values_mut() {
        if claim.agent == agent {
            claim.working = false;
        }
    }
}

pub fn release_local(cx: &mut App, path: &str) {
    cx.default_global::<FileClaims>().local.remove(path);
}

/// This user's live claims, dropping any that went idle.
pub fn local_claims(cx: &mut App) -> Vec<(String, LocalAgent)> {
    let local = &mut cx.default_global::<FileClaims>().local;
    local.retain(|_, claim| claim.touched.elapsed() < CLAIM_IDLE_TIMEOUT);
    let mut claims: Vec<(String, LocalAgent)> = local
        .iter()
        .map(|(path, claim)| (path.clone(), claim.agent))
        .collect();
    claims.sort_by(|a, b| a.0.cmp(&b.0));
    claims
}

/// Replaces the teammates' claims, as the collaboration server reports them.
pub fn set_team_claims(cx: &mut App, claims: HashMap<String, SharedString>) {
    cx.default_global::<FileClaims>().team = claims;
}

pub fn clear_claims(cx: &mut App) {
    let claims = cx.default_global::<FileClaims>();
    claims.local.clear();
    claims.team.clear();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[gpui::test]
    fn one_agent_per_file(cx: &mut gpui::TestAppContext) {
        cx.update(|cx| {
            let thread_a = LocalAgent::AgentPanel { thread: 1 };
            let thread_b = LocalAgent::AgentPanel { thread: 2 };
            assert_eq!(claim_conflict(cx, "api.py", LocalAgent::TeamAgent), None);
            claim_locally(cx, "api.py".to_string(), thread_a);
            // The same agent keeps working; the other ones are turned away.
            assert_eq!(claim_conflict(cx, "api.py", thread_a), None);
            assert_eq!(
                claim_conflict(cx, "api.py", LocalAgent::TeamAgent).as_deref(),
                Some("your Agent panel")
            );
            assert_eq!(
                claim_conflict(cx, "api.py", thread_b).as_deref(),
                Some("another thread in your Agent panel")
            );
            // Once its turn ends it stops blocking, but teammates still see it.
            finish_turn(cx, thread_a);
            assert_eq!(claim_conflict(cx, "api.py", thread_b), None);
            assert_eq!(
                recently_edited_by_other(cx, "api.py", thread_b).as_deref(),
                Some("another thread in your Agent panel")
            );
            assert_eq!(recently_edited_by_other(cx, "api.py", thread_a), None);
            assert_eq!(local_claims(cx), vec![("api.py".to_string(), thread_a)]);
            // A teammate's claim blocks both of this user's agents.
            set_team_claims(cx, HashMap::from([("ui.tsx".to_string(), "laura's agent".into())]));
            assert_eq!(
                claim_conflict(cx, "ui.tsx", thread_b).as_deref(),
                Some("laura's agent")
            );
            release_local(cx, "api.py");
            assert_eq!(claim_conflict(cx, "api.py", LocalAgent::TeamAgent), None);
            assert_eq!(local_claims(cx), Vec::new());
        });
    }
}
