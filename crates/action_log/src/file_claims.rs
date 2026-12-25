//! One agent per function at a time. Several agents can be working in the
//! same project at once — the Agent panel's, a collaboration panel's, and
//! teammates' agents mirrored in from a shared session — so each checks here
//! before writing and records its own claim. A claim names the functions
//! (or other definitions) being changed; an empty list means the whole file,
//! for agents that can't say in advance where they'll edit. Two claims on a
//! file clash when either covers the whole file or they share a definition.
//! People typing are never blocked; this only coordinates agents.

use futures::{FutureExt as _, channel::oneshot, future::BoxFuture};
use gpui::{App, Global, SharedString};
use std::collections::{HashMap, HashSet};
use std::rc::Rc;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// Which of this user's own agents holds a file.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LocalAgent {
    /// One thread of the Agent panel. Threads are told apart so two of them
    /// working at once can't overwrite each other's edits.
    AgentPanel { thread: u64 },
    /// The collaboration panel's own agent.
    TeamAgent,
    /// An AI outside I (Claude Code, Codex, any agent in a terminal) that
    /// asked through I's local tools before it changed code.
    Outside,
}

impl LocalAgent {
    /// How `self` is named to `asker` when it holds a file `asker` wants.
    fn label_for(self, asker: LocalAgent) -> &'static str {
        match (self, asker) {
            (LocalAgent::AgentPanel { .. }, LocalAgent::AgentPanel { .. }) => {
                "another thread in your Agent panel"
            }
            (LocalAgent::AgentPanel { .. }, _) => "your Agent panel",
            (LocalAgent::TeamAgent, _) => "your AI in the I panel",
            (LocalAgent::Outside, _) => "your AI in a terminal",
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
    // What the team's server already confirmed is ours, per file and agent
    // (empty: the whole file), so each definition is asked about once.
    confirmed: HashMap<String, Vec<(LocalAgent, Vec<String>)>>,
    // Files an agent changed while the server couldn't confirm nobody else
    // was: they wait for their owner's look instead of syncing on their own.
    unconfirmed: HashSet<String>,
    // Files in teammates' open tasks, and whose task: an agent works on its
    // own task, and asks its person before changing one of these.
    teammate_tasks: HashMap<String, SharedString>,
}

/// Replaces the files in teammates' open tasks (path -> whose task).
pub fn set_teammate_tasks(cx: &mut App, owners: HashMap<String, SharedString>) {
    cx.default_global::<FileClaims>().teammate_tasks = owners;
}

/// Whose task `path` belongs to, when it's a teammate's. Task files are
/// project-relative and may or may not start with the project folder, so
/// either path may be a suffix of the other.
pub fn teammate_owner(cx: &App, path: &str) -> Option<SharedString> {
    let path = path.trim_start_matches("./");
    let tasks = &cx.try_global::<FileClaims>()?.teammate_tasks;
    tasks
        .iter()
        .find(|(owned, _)| {
            let owned = owned.trim_start_matches("./");
            !owned.is_empty()
                && (owned == path || path.ends_with(&format!("/{owned}")) || owned.ends_with(&format!("/{path}")))
        })
        .map(|(_, owner)| owner.clone())
}

/// The server's answer to "may this agent change these definitions?".
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ClaimAnswer {
    /// Ours: nobody else's agent holds any of it.
    Granted,
    /// Someone else's agent got there first.
    Taken(Conflict),
    /// No answer in time (slow or no connection). The agent may go ahead,
    /// but its change waits for review instead of syncing on its own.
    Unconfirmed,
}

/// How long an agent waits for the server before going ahead unconfirmed.
/// The answer normally takes one round trip (about 0.1 s), while the agent
/// is still writing the new code.
pub const CONFIRM_TIMEOUT: Duration = Duration::from_millis(400);

/// Asks the team's server for a claim: path, definitions (empty: whole
/// file), and which agent. Set while connected to a server that can answer.
pub type Confirm = Rc<dyn Fn(&mut App, String, Vec<String>, LocalAgent) -> oneshot::Receiver<ClaimAnswer>>;

struct ClaimConfirmer {
    owner: u64,
    confirm: Confirm,
}

impl Global for ClaimConfirmer {}

/// While in a team session, every agent's first edit to a definition asks
/// the server first. `owner` lets the same caller clear it later.
pub fn set_confirmer(cx: &mut App, owner: u64, confirm: Confirm) {
    cx.set_global(ClaimConfirmer { owner, confirm });
}

pub fn clear_confirmer(cx: &mut App, owner: u64) {
    if cx.try_global::<ClaimConfirmer>().is_some_and(|confirmer| confirmer.owner == owner) {
        cx.remove_global::<ClaimConfirmer>();
    }
    let claims = cx.default_global::<FileClaims>();
    claims.confirmed.clear();
}

/// Whether `agent` may change `symbols` in `path` (empty: anywhere in it),
/// as the team's server sees it. The server answers requests in order, so of
/// two agents asking for the same definition only the first gets it. Outside
/// a team session, and for what was already confirmed, the answer is
/// immediate.
pub fn confirm_claim(cx: &mut App, path: &str, symbols: &[String], agent: LocalAgent) -> BoxFuture<'static, ClaimAnswer> {
    let Some(confirm) = cx.try_global::<ClaimConfirmer>().map(|confirmer| confirmer.confirm.clone()) else {
        return futures::future::ready(ClaimAnswer::Granted).boxed();
    };
    let already = cx
        .try_global::<FileClaims>()
        .and_then(|claims| claims.confirmed.get(path))
        .is_some_and(|held| {
            held.iter().any(|(holder, held_symbols)| {
                *holder == agent
                    && (held_symbols.is_empty()
                        || (!symbols.is_empty() && symbols.iter().all(|symbol| held_symbols.contains(symbol))))
            })
        });
    if already {
        return futures::future::ready(ClaimAnswer::Granted).boxed();
    }
    let answer = confirm(cx, path.to_string(), symbols.to_vec(), agent);
    let timeout = cx.background_executor().timer(CONFIRM_TIMEOUT);
    let arrivals = cx.default_global::<Arrivals>().0.clone();
    let late = cx.background_executor().timer(ARRIVAL_TIMEOUT);
    let path = path.to_string();
    async move {
        let answer = futures::select_biased! {
            answer = answer.fuse() => answer.unwrap_or(ClaimAnswer::Unconfirmed),
            _ = timeout.fuse() => ClaimAnswer::Unconfirmed,
        };
        if answer != ClaimAnswer::Granted {
            return answer;
        }
        // The code is free because a teammate just finished with it, and
        // their version of the file may still be landing in this copy. The
        // agent starts from that version, never from the one it replaces.
        let landed = arrivals.lock().ok().and_then(|mut arrivals| {
            let (_, waiting) = arrivals.get_mut(&path)?;
            let (landed, wait) = oneshot::channel();
            waiting.push(landed);
            Some(wait)
        });
        let Some(landed) = landed else {
            return ClaimAnswer::Granted;
        };
        futures::select_biased! {
            _ = landed.fuse() => ClaimAnswer::Granted,
            _ = late.fuse() => ClaimAnswer::Unconfirmed,
        }
    }
    .boxed()
}

/// How long an agent that was given some code waits for a teammate's
/// version of that file, already on its way, to land in this copy. Landing
/// is a merge and a write, a few milliseconds; past this something is wrong
/// and the agent's change waits for its owner's look.
pub const ARRIVAL_TIMEOUT: Duration = Duration::from_secs(2);

/// Files a teammate's version is landing in right now: how many are on
/// their way, and who waits for the last of them. Shared, so a wait can go
/// on without the app in hand.
type Landing = Arc<Mutex<HashMap<String, (usize, Vec<oneshot::Sender<()>>)>>>;

#[derive(Default)]
struct Arrivals(Landing);

impl Global for Arrivals {}

/// Held while a teammate's version of a file is landing in this copy.
/// Dropping it, however the landing ended, lets waiting agents go on.
pub struct Arriving {
    landing: Landing,
    path: String,
}

impl Drop for Arriving {
    fn drop(&mut self) {
        let Ok(mut landing) = self.landing.lock() else {
            return;
        };
        if let Some((count, _)) = landing.get_mut(&self.path) {
            *count = count.saturating_sub(1);
            if *count == 0 {
                // The waiters' senders go with the entry: each wait ends.
                landing.remove(&self.path);
            }
        }
    }
}

/// A teammate's version of `path` reached this app and is being merged and
/// written. Until the returned guard is dropped, an agent given code in
/// that file waits for it (see `confirm_claim`).
pub fn arriving(cx: &mut App, path: &str) -> Arriving {
    let landing = cx.default_global::<Arrivals>().0.clone();
    if let Ok(mut landing) = landing.lock() {
        landing.entry(path.to_string()).or_default().0 += 1;
    }
    Arriving { landing, path: path.to_string() }
}

/// Whether a teammate's version of `path` is landing right now.
pub fn is_arriving(cx: &App, path: &str) -> bool {
    cx.try_global::<Arrivals>()
        .and_then(|arrivals| arrivals.0.lock().ok().map(|landing| landing.contains_key(path)))
        .unwrap_or(false)
}

/// Records that the server gave `agent` these definitions of `path`.
pub fn note_confirmed(cx: &mut App, path: String, symbols: Vec<String>, agent: LocalAgent) {
    let held = cx.default_global::<FileClaims>().confirmed.entry(path).or_default();
    match held.iter_mut().find(|(holder, _)| *holder == agent) {
        Some((_, existing)) if existing.is_empty() || symbols.is_empty() => existing.clear(),
        Some((_, existing)) => {
            for symbol in symbols {
                if !existing.contains(&symbol) {
                    existing.push(symbol);
                }
            }
        }
        None => held.push((agent, symbols)),
    }
}

/// An agent changed `path` without the server's go-ahead.
pub fn mark_unconfirmed(cx: &mut App, path: String) {
    cx.default_global::<FileClaims>().unconfirmed.insert(path);
}

pub fn is_unconfirmed(cx: &App, path: &str) -> bool {
    cx.try_global::<FileClaims>().is_some_and(|claims| claims.unconfirmed.contains(path))
}

/// Its owner looked and sent it anyway.
pub fn clear_unconfirmed(cx: &mut App, path: &str) {
    cx.default_global::<FileClaims>().unconfirmed.remove(path);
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

/// Drops what finished agents still hold on files where `nothing_left` says
/// there is nothing of theirs any more: the file was removed, or put back
/// as the team has it. An agent still working keeps its claim.
pub fn release_finished(cx: &mut App, nothing_left: impl Fn(&str) -> bool) {
    let claims = cx.default_global::<FileClaims>();
    let mut emptied: Vec<String> = Vec::new();
    for (path, held) in claims.local.iter_mut() {
        if held.iter().any(|claim| !claim.working) && nothing_left(path) {
            held.retain(|claim| claim.working);
            if held.is_empty() {
                emptied.push(path.clone());
            }
        }
    }
    for path in emptied {
        claims.local.remove(&path);
        claims.confirmed.remove(&path);
    }
}

pub fn release_local(cx: &mut App, path: &str) {
    let claims = cx.default_global::<FileClaims>();
    claims.local.remove(path);
    claims.confirmed.remove(path);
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
    async fn an_agent_given_code_waits_for_the_teammates_version_to_land(cx: &mut gpui::TestAppContext) {
        let agent = LocalAgent::AgentPanel { thread: 1 };
        let symbols = vec!["Cart.checkout".to_string()];
        let replies: Rc<std::cell::RefCell<Vec<oneshot::Sender<ClaimAnswer>>>> = Rc::default();
        cx.update(|cx| {
            let replies = replies.clone();
            set_confirmer(
                cx,
                7,
                Rc::new(move |_cx: &mut App, _path: String, _symbols: Vec<String>, _agent: LocalAgent| {
                    let (reply, answer) = oneshot::channel();
                    replies.borrow_mut().push(reply);
                    answer
                }),
            )
        });
        let executor = cx.foreground_executor().clone();
        let finished = |answer: BoxFuture<'static, ClaimAnswer>| {
            let done = Rc::new(std::cell::RefCell::new(None));
            let task = executor.spawn({
                let done = done.clone();
                async move { *done.borrow_mut() = Some(answer.await) }
            });
            (done, task)
        };

        // Alice's version of the file is landing, twice over, when the
        // server says the function is free.
        let (first, second) = cx.update(|cx| (arriving(cx, "cart.py"), arriving(cx, "cart.py")));
        assert!(cx.update(|cx| is_arriving(cx, "cart.py")));
        let (done, _task) = finished(cx.update(|cx| confirm_claim(cx, "cart.py", &symbols, agent)));
        replies.borrow_mut().remove(0).send(ClaimAnswer::Granted).ok();
        cx.run_until_parked();
        assert_eq!(*done.borrow(), None, "granted by the server, but the new code isn't here yet");
        drop(first);
        cx.run_until_parked();
        assert_eq!(*done.borrow(), None, "a second version is still landing");
        drop(second);
        cx.run_until_parked();
        assert_eq!(*done.borrow(), Some(ClaimAnswer::Granted));
        assert!(!cx.update(|cx| is_arriving(cx, "cart.py")));

        // Another file landing holds nobody up.
        let other = cx.update(|cx| arriving(cx, "prices.py"));
        let (done, _task) = finished(cx.update(|cx| confirm_claim(cx, "cart.py", &["Cart.add".to_string()], agent)));
        replies.borrow_mut().remove(0).send(ClaimAnswer::Granted).ok();
        cx.run_until_parked();
        assert_eq!(*done.borrow(), Some(ClaimAnswer::Granted));
        drop(other);

        // A version that never lands: the agent goes ahead, but its change
        // waits for its owner's look.
        let stuck = cx.update(|cx| arriving(cx, "cart.py"));
        let (done, _task) = finished(cx.update(|cx| confirm_claim(cx, "cart.py", &["Cart.total".to_string()], agent)));
        replies.borrow_mut().remove(0).send(ClaimAnswer::Granted).ok();
        cx.run_until_parked();
        assert_eq!(*done.borrow(), None);
        cx.executor().advance_clock(ARRIVAL_TIMEOUT + Duration::from_millis(10));
        cx.run_until_parked();
        assert_eq!(*done.borrow(), Some(ClaimAnswer::Unconfirmed));
        drop(stuck);

        // A refusal is never held up.
        let landing = cx.update(|cx| arriving(cx, "cart.py"));
        let taken = Conflict { holder: "Bob's AI".into(), symbols: symbols.clone(), teammate: true };
        let (done, _task) = finished(cx.update(|cx| confirm_claim(cx, "cart.py", &["Cart.tax".to_string()], agent)));
        replies.borrow_mut().remove(0).send(ClaimAnswer::Taken(taken.clone())).ok();
        cx.run_until_parked();
        assert_eq!(*done.borrow(), Some(ClaimAnswer::Taken(taken)));
        drop(landing);
    }

    #[gpui::test]
    async fn the_server_decides_who_gets_the_code(cx: &mut gpui::TestAppContext) {
        let agent = LocalAgent::AgentPanel { thread: 1 };
        let symbols = vec!["Cart.checkout".to_string()];
        // Outside a team session nothing is asked: yes at once.
        let answer = cx.update(|cx| confirm_claim(cx, "cart.py", &symbols, agent));
        assert_eq!(answer.await, ClaimAnswer::Granted);

        // In a session, the server's answer is what counts.
        let asked = Rc::new(std::cell::Cell::new(0));
        let replies: Rc<std::cell::RefCell<Vec<oneshot::Sender<ClaimAnswer>>>> = Rc::default();
        cx.update(|cx| {
            let (asked, replies) = (asked.clone(), replies.clone());
            set_confirmer(
                cx,
                7,
                Rc::new(move |_cx: &mut App, _path: String, _symbols: Vec<String>, _agent: LocalAgent| {
                    asked.set(asked.get() + 1);
                    let (reply, answer) = oneshot::channel();
                    replies.borrow_mut().push(reply);
                    answer
                }),
            )
        });
        let answer = cx.update(|cx| confirm_claim(cx, "cart.py", &symbols, agent));
        let taken = Conflict { holder: "Bob's AI".into(), symbols: symbols.clone(), teammate: true };
        replies.borrow_mut().remove(0).send(ClaimAnswer::Taken(taken.clone())).ok();
        assert_eq!(answer.await, ClaimAnswer::Taken(taken));

        // No answer in time: the agent goes ahead, unconfirmed.
        let answer = cx.update(|cx| confirm_claim(cx, "cart.py", &symbols, agent));
        cx.executor().advance_clock(CONFIRM_TIMEOUT + Duration::from_millis(10));
        assert_eq!(answer.await, ClaimAnswer::Unconfirmed);

        // Once granted, the same code isn't asked about again.
        cx.update(|cx| note_confirmed(cx, "cart.py".to_string(), symbols.clone(), agent));
        let before = asked.get();
        let answer = cx.update(|cx| confirm_claim(cx, "cart.py", &symbols, agent));
        assert_eq!(answer.await, ClaimAnswer::Granted);
        assert_eq!(asked.get(), before);
        // A different function still asks.
        let _pending = cx.update(|cx| confirm_claim(cx, "cart.py", &["Cart.add".to_string()], agent));
        assert_eq!(asked.get(), before + 1);

        // Leaving the session stops the asking.
        cx.update(|cx| clear_confirmer(cx, 7));
        let answer = cx.update(|cx| confirm_claim(cx, "cart.py", &["Cart.add".to_string()], agent));
        assert_eq!(answer.await, ClaimAnswer::Granted);
    }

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
            assert_eq!(conflict.describe(), "your AI in the I panel (changing `parse`)");
            assert_eq!(find_conflict(cx, "cli.py", &["render".to_string()], thread), None);
        });
    }
}
