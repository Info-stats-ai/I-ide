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
    /// The Agent panel's agent.
    AgentPanel,
    /// The collaboration panel's own agent.
    TeamAgent,
}

impl LocalAgent {
    pub fn label(self) -> &'static str {
        match self {
            LocalAgent::AgentPanel => "your Agent panel",
            LocalAgent::TeamAgent => "your I-mode agent",
        }
    }
}

/// A claim nobody has touched for this long is treated as abandoned, so a
/// crashed or forgotten agent can't lock a file forever.
pub const CLAIM_IDLE_TIMEOUT: Duration = Duration::from_secs(10 * 60);

/// One agent per file at a time: claims by this user's agents, plus the
/// claims teammates' agents hold (mirrored in by the collaboration panel).
/// Agents check here before writing; humans typing are never blocked.
#[derive(Default)]
struct FileClaims {
    local: HashMap<String, (LocalAgent, Instant)>,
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
        Some((holder, touched)) if *holder != agent && touched.elapsed() < CLAIM_IDLE_TIMEOUT => {
            Some(holder.label().into())
        }
        _ => None,
    }
}

/// Records (or refreshes) `agent`'s claim on `path`.
pub fn claim_locally(cx: &mut App, path: String, agent: LocalAgent) {
    cx.default_global::<FileClaims>()
        .local
        .insert(path, (agent, Instant::now()));
}

pub fn release_local(cx: &mut App, path: &str) {
    cx.default_global::<FileClaims>().local.remove(path);
}

/// This user's live claims, dropping any that went idle.
pub fn local_claims(cx: &mut App) -> Vec<(String, LocalAgent)> {
    let local = &mut cx.default_global::<FileClaims>().local;
    local.retain(|_, (_, touched)| touched.elapsed() < CLAIM_IDLE_TIMEOUT);
    let mut claims: Vec<(String, LocalAgent)> = local
        .iter()
        .map(|(path, (agent, _))| (path.clone(), *agent))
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
            assert_eq!(claim_conflict(cx, "api.py", LocalAgent::TeamAgent), None);
            claim_locally(cx, "api.py".to_string(), LocalAgent::AgentPanel);
            // The same agent keeps working; the other one is turned away.
            assert_eq!(claim_conflict(cx, "api.py", LocalAgent::AgentPanel), None);
            assert_eq!(
                claim_conflict(cx, "api.py", LocalAgent::TeamAgent).as_deref(),
                Some("your Agent panel")
            );
            // A teammate's claim blocks both of this user's agents.
            set_team_claims(cx, HashMap::from([("ui.tsx".to_string(), "laura's agent".into())]));
            assert_eq!(
                claim_conflict(cx, "ui.tsx", LocalAgent::AgentPanel).as_deref(),
                Some("laura's agent")
            );
            release_local(cx, "api.py");
            assert_eq!(claim_conflict(cx, "api.py", LocalAgent::TeamAgent), None);
            assert_eq!(local_claims(cx), Vec::new());
        });
    }
}
