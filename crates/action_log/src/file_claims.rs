//! One agent per function at a time. Several agents can be working in the
//! same project at once — the Agent panel's, a collaboration panel's, and
//! teammates' agents mirrored in from a shared session — so each checks here
//! before writing and records its own claim. A claim names the functions
//! (or other definitions) being changed; an empty list means the whole file,
//! for agents that can't say in advance where they'll edit. Two claims on a
//! file clash when either covers the whole file or they share a definition.
//! People typing are never blocked; this only coordinates agents.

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
    // Empty: the whole file.
    symbols: Vec<String>,
    touched: Instant,
    // Cleared when the agent's turn ends. A finished agent no longer blocks
    // this user's other agents (its edits are already in the file), but the
    // claim is still shown to teammates until the file is synced.
    working: bool,
}

/// A teammate's agent's claim on a file, as the collaboration server reports it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TeamClaim {
    pub holder: SharedString,
    // Empty: the whole file.
    pub symbols: Vec<String>,
}

/// A claim nobody has touched for this long is treated as abandoned, so a
/// crashed or forgotten agent can't lock a file forever.
pub const CLAIM_IDLE_TIMEOUT: Duration = Duration::from_secs(10 * 60);

#[derive(Default)]
struct FileClaims {
    // Per file, one claim per agent: several of this user's agents can work
    // in one file at once, on different definitions.
    local: HashMap<String, Vec<LocalClaim>>,
    team: HashMap<String, Vec<TeamClaim>>,
}

impl Global for FileClaims {}

/// The definitions two claims both cover, or `None` when they don't clash.
/// An empty list on either side covers the whole file.
pub fn overlap(a: &[String], b: &[String]) -> Option<Vec<String>> {
    if a.is_empty() || b.is_empty() {
        return Some(if a.is_empty() { b.to_vec() } else { a.to_vec() });
    }
    let shared: Vec<String> = a.iter().filter(|symbol| b.contains(symbol)).cloned().collect();
    (!shared.is_empty()).then_some(shared)
}

/// Another agent already holding what an agent wants to change.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Conflict {
    pub holder: SharedString,
    /// The definitions both want (empty: the other claim covers the whole file).
    pub symbols: Vec<String>,
    /// The holder is a teammate's agent rather than another of this user's.
    pub teammate: bool,
}

impl Conflict {
    pub fn describe(&self) -> SharedString {
        if self.symbols.is_empty() {
            self.holder.clone()
        } else {
            let names: Vec<String> = self.symbols.iter().map(|symbol| format!("`{symbol}`")).collect();
            format!("{} (changing {})", self.holder, names.join(", ")).into()
        }
    }
}

/// Who else is editing `path`, if anyone, from `agent`'s point of view, as a
/// whole-file claim.
pub fn claim_conflict(cx: &App, path: &str, agent: LocalAgent) -> Option<SharedString> {
    find_conflict(cx, path, &[], agent).map(|conflict| conflict.describe())
}

/// Who else is editing any of `symbols` in `path` (empty: anywhere in it).
pub fn find_conflict(cx: &App, path: &str, symbols: &[String], agent: LocalAgent) -> Option<Conflict> {
    let claims = cx.try_global::<FileClaims>()?;
    for claim in claims.team.get(path).into_iter().flatten() {
        if let Some(shared) = overlap(symbols, &claim.symbols) {
            return Some(Conflict {
                holder: claim.holder.clone(),
                symbols: shared,
                teammate: true,
            });
        }
    }
    for claim in claims.local.get(path).into_iter().flatten() {
        if !claim.working || claim.agent == agent || claim.touched.elapsed() >= CLAIM_IDLE_TIMEOUT {
            continue;
        }
        if let Some(shared) = overlap(symbols, &claim.symbols) {
            return Some(Conflict {
                holder: claim.agent.label_for(agent).into(),
                symbols: shared,
                teammate: false,
            });
        }
    }
    None
}

/// Who else holds the *whole* of `path`. An agent about to make targeted
/// edits checks this first; each edit then checks its own definitions.
pub fn whole_file_conflict(cx: &App, path: &str, agent: LocalAgent) -> Option<SharedString> {
    let claims = cx.try_global::<FileClaims>()?;
    if let Some(claim) = claims.team.get(path).into_iter().flatten().find(|claim| claim.symbols.is_empty()) {
        return Some(claim.holder.clone());
    }
    claims
        .local
        .get(path)
        .into_iter()
        .flatten()
        .find(|claim| {
            claim.working && claim.agent != agent && claim.symbols.is_empty() && claim.touched.elapsed() < CLAIM_IDLE_TIMEOUT
        })
        .map(|claim| claim.agent.label_for(agent).into())
}

/// Another of this user's agents edited `path` recently, even if it has
/// finished. Its work may not be what `agent` last saw.
pub fn recently_edited_by_other(cx: &App, path: &str, agent: LocalAgent) -> Option<SharedString> {
    cx.try_global::<FileClaims>()?
        .local
        .get(path)?
        .iter()
        .find(|claim| claim.agent != agent && claim.touched.elapsed() < CLAIM_IDLE_TIMEOUT)
        .map(|claim| claim.agent.label_for(agent).into())
}

/// Records (or refreshes) `agent`'s claim on the whole of `path`.
pub fn claim_locally(cx: &mut App, path: String, agent: LocalAgent) {
    claim_locally_in(cx, path, Vec::new(), agent);
}

/// Records `agent`'s claim on `symbols` in `path` (empty: the whole file),
/// adding to what it already holds there.
pub fn claim_locally_in(cx: &mut App, path: String, symbols: Vec<String>, agent: LocalAgent) {
    let claims = cx.default_global::<FileClaims>().local.entry(path).or_default();
    match claims.iter_mut().find(|claim| claim.agent == agent) {
        Some(existing) => {
            existing.symbols = if !existing.working {
                symbols
            } else if existing.symbols.is_empty() || symbols.is_empty() {
                Vec::new()
            } else {
                let mut merged = existing.symbols.clone();
                merged.extend(symbols.into_iter().filter(|symbol| !existing.symbols.contains(symbol)));
                merged
            };
            existing.touched = Instant::now();
            existing.working = true;
        }
        None => claims.push(LocalClaim {
            agent,
            symbols,
            touched: Instant::now(),
            working: true,
        }),
    }
}

/// `agent` stopped (its turn ended or was cancelled): its files stop
/// blocking this user's other agents.
pub fn finish_turn(cx: &mut App, agent: LocalAgent) {
    for claim in cx.default_global::<FileClaims>().local.values_mut().flatten() {
        if claim.agent == agent {
            claim.working = false;
        }
    }
}

pub fn release_local(cx: &mut App, path: &str) {
    cx.default_global::<FileClaims>().local.remove(path);
}

/// This user's live claims — path, agent, and the definitions claimed (empty:
/// the whole file) — dropping any that went idle.
pub fn local_claims(cx: &mut App) -> Vec<(String, LocalAgent, Vec<String>)> {
    let local = &mut cx.default_global::<FileClaims>().local;
    for claims in local.values_mut() {
        claims.retain(|claim| claim.touched.elapsed() < CLAIM_IDLE_TIMEOUT);
    }
    local.retain(|_, claims| !claims.is_empty());
    let mut claims: Vec<(String, LocalAgent, Vec<String>)> = local
        .iter()
        .flat_map(|(path, claims)| claims.iter().map(|claim| (path.clone(), claim.agent, claim.symbols.clone())))
        .collect();
    claims.sort_by(|a, b| a.0.cmp(&b.0));
    claims
}

/// Replaces the teammates' claims, as the collaboration server reports them.
pub fn set_team_claims(cx: &mut App, claims: HashMap<String, Vec<TeamClaim>>) {
    cx.default_global::<FileClaims>().team = claims;
}

/// The definitions the text at `range` sits in, qualified by what they're
/// nested in ("Store.add_loan"), from the buffer's outline; "(top level)" for
/// code outside any definition.
pub fn definitions_in(snapshot: &language::BufferSnapshot, range: std::ops::Range<usize>) -> Vec<String> {
    use text::ToOffset as _;
    let items: Vec<(usize, std::ops::Range<usize>, String)> = snapshot
        .outline(None)
        .items
        .into_iter()
        .map(|item| {
            let name: String = item
                .name_ranges
                .iter()
                .filter_map(|range| item.text.get(range.clone()))
                .collect::<Vec<_>>()
                .join("");
            let name = if name.trim().is_empty() { item.text.to_string() } else { name };
            let range = item.range.start.to_offset(snapshot)..item.range.end.to_offset(snapshot);
            (item.depth, range, name.trim().to_string())
        })
        .collect();
    definitions_touched(&items, range)
}

/// The definitions `edit` touches, qualified by what they're nested in
/// ("TaskStore.complete"): the innermost ones, or "(top level)" for code
/// outside any definition. `items` are outline entries in document order:
/// depth, byte range, name.
pub fn definitions_touched(items: &[(usize, std::ops::Range<usize>, String)], edit: std::ops::Range<usize>) -> Vec<String> {
    let mut qualified = Vec::with_capacity(items.len());
    let mut stack: Vec<(usize, String)> = Vec::new();
    for (depth, _, name) in items {
        while stack.last().is_some_and(|(parent_depth, _)| parent_depth >= depth) {
            stack.pop();
        }
        let full = match stack.last() {
            Some((_, parent)) => format!("{parent}.{name}"),
            None => name.clone(),
        };
        stack.push((*depth, full.clone()));
        qualified.push(full);
    }
    let touches = |range: &std::ops::Range<usize>| range.start < edit.end.max(edit.start + 1) && edit.start < range.end;
    let touched: Vec<usize> = (0..items.len()).filter(|&i| touches(&items[i].1)).collect();
    let innermost: Vec<String> = touched
        .iter()
        .filter(|&&i| {
            !touched.iter().any(|&j| {
                j != i && items[j].0 > items[i].0 && items[j].1.start >= items[i].1.start && items[j].1.end <= items[i].1.end
            })
        })
        .map(|&i| qualified[i].clone())
        .collect();
    if innermost.is_empty() { vec!["(top level)".to_string()] } else { innermost }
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
            assert_eq!(
                local_claims(cx),
                vec![("api.py".to_string(), thread_a, Vec::new())]
            );
            // A teammate's whole-file claim blocks both of this user's agents.
            set_team_claims(
                cx,
                HashMap::from([(
                    "ui.tsx".to_string(),
                    vec![TeamClaim { holder: "laura's agent".into(), symbols: Vec::new() }],
                )]),
            );
            assert_eq!(
                claim_conflict(cx, "ui.tsx", thread_b).as_deref(),
                Some("laura's agent")
            );
            release_local(cx, "api.py");
            assert_eq!(claim_conflict(cx, "api.py", LocalAgent::TeamAgent), None);
            assert_eq!(local_claims(cx), Vec::new());
        });
    }

    #[gpui::test]
    fn agents_share_a_file_but_not_a_function(cx: &mut gpui::TestAppContext) {
        cx.update(|cx| {
            let complete = vec!["TaskStore.complete".to_string()];
            let add = vec!["TaskStore.add".to_string()];
            set_team_claims(
                cx,
                HashMap::from([(
                    "store.py".to_string(),
                    vec![TeamClaim { holder: "bob's agent".into(), symbols: complete.clone() }],
                )]),
            );
            // A different function in the same file is fine.
            assert_eq!(find_conflict(cx, "store.py", &add, LocalAgent::TeamAgent), None);
            // The same function is caught, and named.
            let conflict = find_conflict(cx, "store.py", &complete, LocalAgent::TeamAgent).unwrap();
            assert!(conflict.teammate);
            assert_eq!(conflict.describe(), "bob's agent (changing `TaskStore.complete`)");
            // Rewriting the whole file clashes with any claim in it.
            assert!(claim_conflict(cx, "store.py", LocalAgent::TeamAgent).is_some());

            // Two of this user's agents can work in one file on different functions.
            let thread_a = LocalAgent::AgentPanel { thread: 1 };
            claim_locally_in(cx, "store.py".to_string(), vec!["Store.search".to_string()], thread_a);
            claim_locally_in(cx, "store.py".to_string(), vec!["Store.add_loan".to_string()], LocalAgent::TeamAgent);
            assert_eq!(find_conflict(cx, "store.py", &["Store.add_loan".to_string()], thread_a).map(|c| c.teammate), Some(false));
            assert_eq!(find_conflict(cx, "store.py", &["Store.search".to_string()], LocalAgent::TeamAgent).map(|c| c.teammate), Some(false));
            assert_eq!(whole_file_conflict(cx, "store.py", thread_a), None, "nobody holds the whole file");

            // This user's own agents follow the same rule, and claims add up.
            let thread = LocalAgent::AgentPanel { thread: 7 };
            claim_locally_in(cx, "cli.py".to_string(), vec!["main".to_string()], LocalAgent::TeamAgent);
            claim_locally_in(cx, "cli.py".to_string(), vec!["parse".to_string()], LocalAgent::TeamAgent);
            let conflict = find_conflict(cx, "cli.py", &["parse".to_string()], thread).unwrap();
            assert!(!conflict.teammate);
            assert_eq!(conflict.describe(), "your I-mode agent (changing `parse`)");
            assert_eq!(find_conflict(cx, "cli.py", &["render".to_string()], thread), None);
        });
    }
}
