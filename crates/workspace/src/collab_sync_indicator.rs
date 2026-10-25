//! A generic, feature-agnostic place for a collaborative-sync status dot on
//! a tab, alongside the existing dirty/conflict indicator (see
//! `pane::render_item_indicator`). This crate has no reason to know that
//! `blueprint_panel` exists — it only exposes a path -> status map that any
//! feature could populate, the same way `has_conflict`/`is_dirty` are
//! generic concepts every `Item` already understands. `blueprint_panel`
//! writes into this; nothing in `workspace` or `editor` depends on it.

use gpui::{App, Global};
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
