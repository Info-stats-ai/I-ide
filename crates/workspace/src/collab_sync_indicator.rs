//! A generic, feature-agnostic place for a collaborative-sync status dot on
//! a tab, alongside the existing dirty/conflict indicator (see
//! `pane::render_item_indicator`). This crate has no reason to know that
//! `blueprint_panel` exists — it only exposes a path -> status map that any
//! feature could populate, the same way `has_conflict`/`is_dirty` are
//! generic concepts every `Item` already understands. `blueprint_panel`
//! writes into this; nothing in `workspace` or `editor` depends on it.

use gpui::{App, Global, Hsla, SharedString};
use std::collections::HashSet;
use std::collections::HashMap;

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum CollabSyncState {
    /// Joined and synced as of the last known edit.
    Synced,
    /// An edit landed since the last sync and a send is debounced/in flight.
    Pending,
}

#[derive(Default)]
struct CollabSyncIndicators(HashMap<String, CollabSyncState>);

impl Global for CollabSyncIndicators {}

/// Whether a collaborative session is live, which is when the tab bar
/// offers its "sync this file to the team" button.
#[derive(Default)]
struct CollabSessionActive(bool);

impl Global for CollabSessionActive {}

pub fn set_session_active(cx: &mut App, active: bool) {
    cx.default_global::<CollabSessionActive>().0 = active;
}

pub fn session_active(cx: &App) -> bool {
    cx.try_global::<CollabSessionActive>()
        .is_some_and(|active| active.0)
}

/// Records `path`'s current sync status. Keyed by project-relative path
/// (as `ProjectPath::path.as_unix_str()` renders it) rather than an entity
/// id, since this needs to be looked up from `render_item_indicator` with
/// only the `ItemHandle` the tab bar already has in hand.
pub fn set_status(cx: &mut App, path: String, state: CollabSyncState) {
    cx.default_global::<CollabSyncIndicators>().0.insert(path, state);
}

/// Removes `path`'s entry entirely — used when a session disconnects, so a
/// stale sync dot doesn't linger on a tab that's no longer being tracked.
pub fn clear_status(cx: &mut App, path: &str) {
    cx.default_global::<CollabSyncIndicators>().0.remove(path);
}

pub fn status_for(cx: &App, path: &str) -> Option<CollabSyncState> {
    cx.try_global::<CollabSyncIndicators>()?.0.get(path).copied()
}

/// Someone changing a file in the session, shown as a colored chip next to
/// the file in the project panel ("bob", "laura's agent").
#[derive(Clone, PartialEq)]
pub struct CollabFileEditor {
    pub label: SharedString,
    pub color: Hsla,
}

#[derive(Default)]
struct CollabFileEditors(HashMap<String, Vec<CollabFileEditor>>);

impl Global for CollabFileEditors {}

/// Replaces everyone shown as editing project-relative `path`; an empty
/// list clears it.
pub fn set_file_editors(cx: &mut App, path: String, editors: Vec<CollabFileEditor>) {
    let map = &mut cx.default_global::<CollabFileEditors>().0;
    if editors.is_empty() {
        map.remove(&path);
    } else {
        map.insert(path, editors);
    }
}

pub fn clear_file_editors(cx: &mut App) {
    cx.default_global::<CollabFileEditors>().0.clear();
}

pub fn file_editors(cx: &App, path: &str) -> Vec<CollabFileEditor> {
    cx.try_global::<CollabFileEditors>()
        .and_then(|editors| editors.0.get(path).cloned())
        .unwrap_or_default()
}

/// Project-relative paths an AI agent (the Agent panel's, say) has edited
/// and nobody has shared yet. Whatever runs the agent records them; a
/// collaboration feature can then credit the agent when the file is shared.
#[derive(Default)]
struct AgentEditedPaths(HashSet<String>);

impl Global for AgentEditedPaths {}

pub fn mark_agent_edited(cx: &mut App, path: String) {
    cx.default_global::<AgentEditedPaths>().0.insert(path);
}

/// Returns whether `path` was agent-edited, and forgets it.
pub fn take_agent_edited(cx: &mut App, path: &str) -> bool {
    cx.default_global::<AgentEditedPaths>().0.remove(path)
}

pub fn agent_edited_paths(cx: &App) -> Vec<String> {
    let mut paths: Vec<String> = cx
        .try_global::<AgentEditedPaths>()
        .map(|paths| paths.0.iter().cloned().collect())
        .unwrap_or_default();
    paths.sort();
    paths
}

/// What each file held before an AI agent's still-unreviewed edits to it,
/// by project-relative path. Whatever runs the agent notes it when the file
/// first shows up as changed. It stays after the edits are kept or rejected,
/// so a collaboration feature can tell a change that was put back from one
/// that stands.
#[derive(Default)]
struct AgentBaseTexts(HashMap<String, String>);

impl Global for AgentBaseTexts {}

/// Larger files aren't remembered: their runs simply stay listed.
const AGENT_BASE_MAX_BYTES: usize = 1024 * 1024;
const AGENT_BASES_KEPT: usize = 200;

pub fn note_agent_base(cx: &mut App, path: String, text: String) {
    let bases = &mut cx.default_global::<AgentBaseTexts>().0;
    if text.len() > AGENT_BASE_MAX_BYTES {
        bases.remove(&path);
        return;
    }
    if bases.len() >= AGENT_BASES_KEPT
        && !bases.contains_key(&path)
        && let Some(oldest) = bases.keys().next().cloned()
    {
        bases.remove(&oldest);
    }
    bases.insert(path, text);
}

pub fn agent_base(cx: &App, path: &str) -> Option<String> {
    cx.try_global::<AgentBaseTexts>().and_then(|bases| bases.0.get(path).cloned())
}
