use crate::focus_follows_mouse::FocusFollowsMouse as _;
use crate::persistence::model::DockData;
use crate::status_bar::HideStatusItem;
use crate::{DraggedDock, Event, FocusFollowsMouse, ModalLayer, Pane, WorkspaceSettings};
use crate::{Workspace, status_bar::StatusItemView};
use anyhow::Context as _;
use client::proto;
use db::kvp::KeyValueStore;

use gpui::{
    Action, Anchor, AnyView, App, Axis, Context, Entity, EntityId, EventEmitter, FocusHandle,
    Focusable, IntoElement, KeyContext, MouseButton, MouseDownEvent, MouseUpEvent, ParentElement,
    Render, SharedString, StyleRefinement, Styled, Subscription, WeakEntity, Window, deferred, div,
    px,
};
use serde::{Deserialize, Serialize};
use settings::{Settings, SettingsStore, TerminalDockPosition};
use std::sync::Arc;
use ui::{
    ContextMenu, CountBadge, Divider, DividerColor, IconButton, Tooltip, prelude::*,
    right_click_menu,
};
use util::ResultExt as _;

pub(crate) const RESIZE_HANDLE_SIZE: Pixels = px(6.);

pub enum PanelEvent {
    ZoomIn,
    ZoomOut,
    Activate,
    Close,
}

pub use proto::PanelId;

/// What a panel is to the side-by-side layout (`SideBySideLayout`), where
/// files, the team's activity, the terminal and the chat are all columns.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum PanelRole {
    /// Nothing special: the layout leaves it alone.
    #[default]
    Other,
    /// The file list, which leads the left side.
    Files,
    /// A second chat, which sits between the file list and the team's activity.
    SecondChat,
    /// What the team is doing. It shows instead of the code, never beside it.
    Overview,
    /// The terminal, which makes room when the left side takes three columns.
    Terminal,
}

pub trait Panel: Focusable + EventEmitter<PanelEvent> + Render + Sized {
    fn persistent_name() -> &'static str;
    fn panel_key() -> &'static str;
    /// The `Focusable::focus_handle` root identifies the panel's subtree for containment checks
    /// and must be tracked by the panel's root element. This method returns the handle that should
    /// receive focus when the panel is activated, such as a filter, commit, or message editor; it
    /// must be a focus-tree descendant of the root or containment checks such as Zen-mode auto-close
    /// and toggle-focus will misbehave.
    fn activation_focus_handle(&self, cx: &App) -> FocusHandle {
        self.focus_handle(cx)
    }
    fn position(&self, window: &Window, cx: &App) -> DockPosition;
    fn position_is_valid(&self, position: DockPosition) -> bool;
    fn set_position(&mut self, position: DockPosition, window: &mut Window, cx: &mut Context<Self>);
    fn default_size(&self, window: &Window, cx: &App) -> Pixels;
    fn min_size(&self, _window: &Window, _cx: &App) -> Option<Pixels> {
        None
    }
    fn initial_size_state(&self, _window: &Window, _cx: &App) -> PanelSizeState {
        PanelSizeState::default()
    }
    fn size_state_changed(&mut self, _window: &mut Window, _cx: &mut Context<Self>) {}
    fn supports_flexible_size(&self) -> bool {
        false
    }
    fn has_flexible_size(&self, _window: &Window, _cx: &App) -> bool {
        false
    }
    fn set_flexible_size(
        &mut self,
        _flexible: bool,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) {
    }
    fn icon(&self, window: &Window, cx: &App) -> Option<ui::IconName>;
    fn icon_tooltip(&self, window: &Window, cx: &App) -> Option<&'static str>;
    fn toggle_action(&self) -> Box<dyn Action>;
    fn icon_label(&self, _window: &Window, _: &App) -> Option<String> {
        None
    }
    fn is_zoomed(&self, _window: &Window, _cx: &App) -> bool {
        false
    }
    fn starts_open(&self, _window: &Window, _cx: &App) -> bool {
        false
    }
    fn set_zoomed(&mut self, _zoomed: bool, _window: &mut Window, _cx: &mut Context<Self>) {}
    fn set_active(&mut self, _active: bool, _window: &mut Window, _cx: &mut Context<Self>) {}
    fn pane(&self) -> Option<Entity<Pane>> {
        None
    }
    fn remote_id() -> Option<proto::PanelId> {
        None
    }
    fn activation_priority(&self) -> u32;
    fn enabled(&self, _cx: &App) -> bool {
        true
    }
    fn is_agent_panel(&self) -> bool {
        false
    }
    /// Whether this panel is its own full-height column when it shares a side
    /// dock with another panel, instead of being stacked above or below it.
    /// True for panels that need the height: a chat thread, a long list.
    fn wants_own_column(&self) -> bool {
        self.is_agent_panel()
    }
    /// What this panel is to the side-by-side layout.
    fn layout_role(&self) -> PanelRole {
        PanelRole::Other
    }
    /// Whether the side-by-side layout may bring this panel out by itself:
    /// the team's activity has nothing to show outside a session.
    fn layout_ready(&self, _cx: &App) -> bool {
        true
    }
    /// Returns metadata describing how to hide this panel's button from the
    /// status bar by writing to user settings. Implementors should return
    /// `None` if the panel button cannot be hidden through settings.
    fn hide_button_setting(&self, _: &App) -> Option<HideStatusItem> {
        None
    }
}

pub trait PanelHandle: Send + Sync {
    fn panel_id(&self) -> EntityId;
    fn persistent_name(&self) -> &'static str;
    fn panel_key(&self) -> &'static str;
    fn position(&self, window: &Window, cx: &App) -> DockPosition;
    fn position_is_valid(&self, position: DockPosition, cx: &App) -> bool;
    fn set_position(&self, position: DockPosition, window: &mut Window, cx: &mut App);
    fn is_zoomed(&self, window: &Window, cx: &App) -> bool;
    fn set_zoomed(&self, zoomed: bool, window: &mut Window, cx: &mut App);
    fn set_active(&self, active: bool, window: &mut Window, cx: &mut App);
    fn remote_id(&self) -> Option<proto::PanelId>;
    fn pane(&self, cx: &App) -> Option<Entity<Pane>>;
    fn default_size(&self, window: &Window, cx: &App) -> Pixels;
    fn min_size(&self, window: &Window, cx: &App) -> Option<Pixels>;
    fn initial_size_state(&self, window: &Window, cx: &App) -> PanelSizeState;
    fn size_state_changed(&self, window: &mut Window, cx: &mut App);
    fn supports_flexible_size(&self, cx: &App) -> bool;
    fn has_flexible_size(&self, window: &Window, cx: &App) -> bool;
    fn set_flexible_size(&self, flexible: bool, window: &mut Window, cx: &mut App);
    fn icon(&self, window: &Window, cx: &App) -> Option<ui::IconName>;
    fn icon_tooltip(&self, window: &Window, cx: &App) -> Option<&'static str>;
    fn toggle_action(&self, window: &Window, cx: &App) -> Box<dyn Action>;
    fn icon_label(&self, window: &Window, cx: &App) -> Option<String>;
    fn panel_focus_handle(&self, cx: &App) -> FocusHandle;
    /// See `Panel::activation_focus_handle`.
    fn activation_focus_handle(&self, cx: &App) -> FocusHandle;
    fn to_any(&self) -> AnyView;
    fn activation_priority(&self, cx: &App) -> u32;
    fn enabled(&self, cx: &App) -> bool;
    fn is_agent_panel(&self, cx: &App) -> bool;
    fn wants_own_column(&self, cx: &App) -> bool;
    fn layout_role(&self, cx: &App) -> PanelRole;
    fn layout_ready(&self, cx: &App) -> bool;
    fn hide_button_setting(&self, cx: &App) -> Option<HideStatusItem>;
    fn move_to_next_position(&self, window: &mut Window, cx: &mut App) {
        let current_position = self.position(window, cx);
        let next_position = [
            DockPosition::Left,
            DockPosition::Bottom,
            DockPosition::Right,
        ]
        .into_iter()
        .filter(|position| self.position_is_valid(*position, cx))
        .skip_while(|valid_position| *valid_position != current_position)
        .nth(1)
        .unwrap_or(DockPosition::Left);

        self.set_position(next_position, window, cx);
    }
}

impl<T> PanelHandle for Entity<T>
where
    T: Panel,
{
    fn panel_id(&self) -> EntityId {
        Entity::entity_id(self)
    }

    fn persistent_name(&self) -> &'static str {
        T::persistent_name()
    }

    fn panel_key(&self) -> &'static str {
        T::panel_key()
    }

    fn position(&self, window: &Window, cx: &App) -> DockPosition {
        self.read(cx).position(window, cx)
    }

    fn position_is_valid(&self, position: DockPosition, cx: &App) -> bool {
        self.read(cx).position_is_valid(position)
    }

    fn set_position(&self, position: DockPosition, window: &mut Window, cx: &mut App) {
        self.update(cx, |this, cx| this.set_position(position, window, cx))
    }

    fn is_zoomed(&self, window: &Window, cx: &App) -> bool {
        self.read(cx).is_zoomed(window, cx)
    }

    fn set_zoomed(&self, zoomed: bool, window: &mut Window, cx: &mut App) {
        self.update(cx, |this, cx| this.set_zoomed(zoomed, window, cx))
    }

    fn set_active(&self, active: bool, window: &mut Window, cx: &mut App) {
        self.update(cx, |this, cx| this.set_active(active, window, cx))
    }

    fn pane(&self, cx: &App) -> Option<Entity<Pane>> {
        self.read(cx).pane()
    }

    fn remote_id(&self) -> Option<PanelId> {
        T::remote_id()
    }

    fn default_size(&self, window: &Window, cx: &App) -> Pixels {
        self.read(cx).default_size(window, cx)
    }

    fn min_size(&self, window: &Window, cx: &App) -> Option<Pixels> {
        self.read(cx).min_size(window, cx)
    }

    fn initial_size_state(&self, window: &Window, cx: &App) -> PanelSizeState {
        self.read(cx).initial_size_state(window, cx)
    }

    fn size_state_changed(&self, window: &mut Window, cx: &mut App) {
        self.update(cx, |this, cx| this.size_state_changed(window, cx))
    }

    fn supports_flexible_size(&self, cx: &App) -> bool {
        self.read(cx).supports_flexible_size()
    }

    fn has_flexible_size(&self, window: &Window, cx: &App) -> bool {
        self.read(cx).has_flexible_size(window, cx)
    }

    fn set_flexible_size(&self, flexible: bool, window: &mut Window, cx: &mut App) {
        self.update(cx, |this, cx| this.set_flexible_size(flexible, window, cx))
    }

    fn icon(&self, window: &Window, cx: &App) -> Option<ui::IconName> {
        self.read(cx).icon(window, cx)
    }

    fn icon_tooltip(&self, window: &Window, cx: &App) -> Option<&'static str> {
        self.read(cx).icon_tooltip(window, cx)
    }

    fn toggle_action(&self, _: &Window, cx: &App) -> Box<dyn Action> {
        self.read(cx).toggle_action()
    }

    fn icon_label(&self, window: &Window, cx: &App) -> Option<String> {
        self.read(cx).icon_label(window, cx)
    }

    fn to_any(&self) -> AnyView {
        self.clone().into()
    }

    fn panel_focus_handle(&self, cx: &App) -> FocusHandle {
        self.read(cx).focus_handle(cx)
    }

    fn activation_focus_handle(&self, cx: &App) -> FocusHandle {
        self.read(cx).activation_focus_handle(cx)
    }

    fn activation_priority(&self, cx: &App) -> u32 {
        self.read(cx).activation_priority()
    }

    fn enabled(&self, cx: &App) -> bool {
        self.read(cx).enabled(cx)
    }

    fn is_agent_panel(&self, cx: &App) -> bool {
        self.read(cx).is_agent_panel()
    }

    fn wants_own_column(&self, cx: &App) -> bool {
        self.read(cx).wants_own_column()
    }

    fn layout_role(&self, cx: &App) -> PanelRole {
        self.read(cx).layout_role()
    }

    fn layout_ready(&self, cx: &App) -> bool {
        self.read(cx).layout_ready(cx)
    }

    fn hide_button_setting(&self, cx: &App) -> Option<HideStatusItem> {
        self.read(cx).hide_button_setting(cx)
    }
}

impl From<&dyn PanelHandle> for AnyView {
    fn from(val: &dyn PanelHandle) -> Self {
        val.to_any()
    }
}

/// A container with a fixed [`DockPosition`] adjacent to a certain widown edge.
/// Can contain multiple panels and show/hide itself with all contents.
/// Dragged to move the line between two stacked panels.
#[derive(Clone)]
struct DraggedDockStack;

impl Render for DraggedDockStack {
    fn render(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
        gpui::Empty
    }
}

/// Dragged to move the line between the file list and the two columns
/// beside it.
#[derive(Clone)]
struct DraggedDockEdge;

impl Render for DraggedDockEdge {
    fn render(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
        gpui::Empty
    }
}

/// Neither of two side-by-side panels gets narrower than this.
pub(crate) const BESIDE_MIN_WIDTH: f32 = 160.;

/// The outer panel's width for a drag `offset` pixels into a dock `width`
/// pixels wide, leaving both panels room; `None` when the dock is too
/// narrow to choose.
fn beside_outer_width_for(offset: f32, width: f32) -> Option<f32> {
    let max = width - BESIDE_MIN_WIDTH;
    (max >= BESIDE_MIN_WIDTH).then(|| offset.clamp(BESIDE_MIN_WIDTH, max))
}

/// Neither stacked panel gets shorter than this.
const STACK_MIN_HEIGHT: f32 = 120.;
/// The panel that was there first keeps most of the room.
const STACK_DEFAULT_SPLIT: f32 = 0.6;
/// The top panel's share once the lower one is expanded.
const STACK_EXPANDED_SPLIT: f32 = 0.25;

pub struct Dock {
    position: DockPosition,
    panel_entries: Vec<PanelEntry>,
    workspace: WeakEntity<Workspace>,
    is_open: bool,
    active_panel_index: Option<usize>,
    /// A second panel kept in view in a side dock, so opening one panel
    /// (e.g. Git) doesn't hide the one already there (e.g. I-mode).
    stacked_panel_index: Option<usize>,
    /// A third one, only in the side-by-side layout: the file list, the
    /// second chat and the team's activity are then three columns.
    third_panel_index: Option<usize>,
    /// Whether the stacked panel sits above the active one.
    stacked_on_top: bool,
    /// Share of the dock's height the top panel gets when two are stacked.
    stack_split: f32,
    focus_handle: FocusHandle,
    focus_follows_mouse: FocusFollowsMouse,
    restoration: DockRestoreState,
    /// Whether a saved layout was put back here. A window opened on a
    /// project for the first time has none.
    had_saved_layout: bool,
    zoom_layer_open: bool,
    modal_layer: Entity<ModalLayer>,
    _subscriptions: [Subscription; 2],
}

enum DockRestoreState {
    Restoring { pending: Option<DockData> },
    Finished,
}

impl DockRestoreState {
    fn pending(&self) -> Option<&DockData> {
        match self {
            Self::Restoring { pending } => pending.as_ref(),
            Self::Finished => None,
        }
    }

    fn discard_pending(&mut self) {
        if let Self::Restoring { pending } = self {
            *pending = None;
        }
    }
}

impl Focusable for Dock {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum DockPosition {
    Left,
    Bottom,
    Right,
}

impl From<settings::DockPosition> for DockPosition {
    fn from(value: settings::DockPosition) -> Self {
        match value {
            settings::DockPosition::Left => Self::Left,
            settings::DockPosition::Bottom => Self::Bottom,
            settings::DockPosition::Right => Self::Right,
        }
    }
}

impl Into<settings::DockPosition> for DockPosition {
    fn into(self) -> settings::DockPosition {
        match self {
            Self::Left => settings::DockPosition::Left,
            Self::Bottom => settings::DockPosition::Bottom,
            Self::Right => settings::DockPosition::Right,
        }
    }
}

impl From<TerminalDockPosition> for DockPosition {
    fn from(value: TerminalDockPosition) -> Self {
        match value {
            TerminalDockPosition::Left => DockPosition::Left,
            TerminalDockPosition::Bottom => DockPosition::Bottom,
            TerminalDockPosition::Right => DockPosition::Right,
        }
    }
}

impl DockPosition {
    fn label(&self) -> &'static str {
        match self {
            Self::Left => "Left",
            Self::Bottom => "Bottom",
            Self::Right => "Right",
        }
    }

    pub fn axis(&self) -> Axis {
        match self {
            Self::Left | Self::Right => Axis::Horizontal,
            Self::Bottom => Axis::Vertical,
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct PanelSizeState {
    pub size: Option<Pixels>,
    #[serde(default)]
    pub flex: Option<f32>,
}

struct PanelEntry {
    panel: Arc<dyn PanelHandle>,
    size_state: PanelSizeState,
    _subscriptions: [Subscription; 4],
}

pub struct PanelButtons {
    dock: Entity<Dock>,
    _settings_subscription: Subscription,
}

pub(crate) const PANEL_SIZE_STATE_KEY: &str = "dock_panel_size";

fn panel_uses_flexible_width(
    position: DockPosition,
    panel: &dyn PanelHandle,
    window: &Window,
    cx: &App,
) -> bool {
    position.axis() == Axis::Horizontal && panel.has_flexible_size(window, cx)
}

fn resize_panel_entry(
    position: DockPosition,
    entry: &mut PanelEntry,
    size: Option<Pixels>,
    flex: Option<f32>,
    window: &mut Window,
    cx: &mut App,
) -> (&'static str, PanelSizeState) {
    let size = size.map(|size| size.max(RESIZE_HANDLE_SIZE).round());
    let uses_flexible_width = panel_uses_flexible_width(position, entry.panel.as_ref(), window, cx);
    if uses_flexible_width {
        entry.size_state.flex = flex;
    } else {
        entry.size_state.size = size;
    }
    entry.panel.size_state_changed(window, cx);
    (entry.panel.panel_key(), entry.size_state)
}

impl Dock {
    pub fn new(
        position: DockPosition,
        modal_layer: Entity<ModalLayer>,
        window: &mut Window,
        cx: &mut Context<Workspace>,
    ) -> Entity<Self> {
        let focus_handle = cx.focus_handle();
        let workspace = cx.entity();
        let dock = cx.new(|cx| {
            let focus_subscription =
                cx.on_focus(&focus_handle, window, |dock: &mut Dock, window, cx| {
                    if let Some(active_entry) = dock.active_panel_entry() {
                        active_entry
                            .panel
                            .activation_focus_handle(cx)
                            .focus(window, cx)
                    }
                });
            let zoom_subscription = cx.subscribe(&workspace, |dock, workspace, e: &Event, cx| {
                if matches!(e, Event::ZoomChanged) {
                    let is_zoomed = workspace.read(cx).zoomed.is_some();
                    dock.zoom_layer_open = is_zoomed;
                }
            });
            Self {
                position,
                workspace: workspace.downgrade(),
                panel_entries: Default::default(),
                active_panel_index: None,
                stacked_panel_index: None,
                third_panel_index: None,
                stacked_on_top: true,
                stack_split: STACK_DEFAULT_SPLIT,
                is_open: false,
                focus_handle: focus_handle.clone(),
                focus_follows_mouse: WorkspaceSettings::get_global(cx).focus_follows_mouse,
                _subscriptions: [focus_subscription, zoom_subscription],
                restoration: DockRestoreState::Restoring { pending: None },
                had_saved_layout: false,
                zoom_layer_open: false,
                modal_layer,
            }
        });

        cx.on_focus_in(&focus_handle, window, {
            let dock = dock.downgrade();
            move |workspace, window, cx| {
                let Some(dock) = dock.upgrade() else {
                    return;
                };
                let Some(panel) = dock.read(cx).active_panel() else {
                    return;
                };
                if panel.is_zoomed(window, cx) {
                    workspace.zoomed = Some(panel.to_any().downgrade());
                    workspace.zoomed_position = Some(position);
                } else {
                    workspace.zoomed = None;
                    workspace.zoomed_position = None;
                }
                cx.emit(Event::ZoomChanged);
                workspace.dismiss_zoomed_items_to_reveal(Some(position), window, cx);
                workspace.update_active_view_for_followers(window, cx)
            }
        })
        .detach();

        cx.observe_in(&dock, window, move |workspace, dock, window, cx| {
            if dock.read(cx).is_open()
                && let Some(panel) = dock.read(cx).active_panel()
                && panel.is_zoomed(window, cx)
            {
                workspace.zoomed = Some(panel.to_any().downgrade());
                workspace.zoomed_position = Some(position);
                cx.emit(Event::ZoomChanged);
                return;
            }
            if workspace.zoomed_position == Some(position) {
                workspace.zoomed = None;
                workspace.zoomed_position = None;
                cx.emit(Event::ZoomChanged);
            }
        })
        .detach();

        dock
    }

    pub fn position(&self) -> DockPosition {
        self.position
    }

    pub fn is_open(&self) -> bool {
        self.is_open
    }

    fn resizable(&self, cx: &App) -> bool {
        !(self.zoom_layer_open || self.modal_layer.read(cx).has_active_modal())
    }

    pub fn panel<T: Panel>(&self) -> Option<Entity<T>> {
        self.panel_entries
            .iter()
            .find_map(|entry| entry.panel.to_any().downcast().ok())
    }

    pub fn panel_index_for_type<T: Panel>(&self) -> Option<usize> {
        self.panel_entries
            .iter()
            .position(|entry| entry.panel.to_any().downcast::<T>().is_ok())
    }

    pub fn panel_index_for_persistent_name(&self, ui_name: &str, _cx: &App) -> Option<usize> {
        self.panel_entries
            .iter()
            .position(|entry| entry.panel.persistent_name() == ui_name)
    }

    pub fn panel_index_for_proto_id(&self, panel_id: PanelId) -> Option<usize> {
        self.panel_entries
            .iter()
            .position(|entry| entry.panel.remote_id() == Some(panel_id))
    }

    pub fn panel_for_id(&self, panel_id: EntityId) -> Option<&Arc<dyn PanelHandle>> {
        self.panel_entries
            .iter()
            .find(|entry| entry.panel.panel_id() == panel_id)
            .map(|entry| &entry.panel)
    }

    pub fn first_enabled_panel_idx(&mut self, cx: &mut Context<Self>) -> anyhow::Result<usize> {
        self.panel_entries
            .iter()
            .position(|entry| entry.panel.enabled(cx))
            .with_context(|| {
                format!(
                    "Couldn't find any enabled panel for the {} dock.",
                    self.position.label()
                )
            })
    }

    fn active_panel_entry(&self) -> Option<&PanelEntry> {
        self.active_panel_index
            .and_then(|index| self.panel_entries.get(index))
    }

    pub fn active_panel_index(&self) -> Option<usize> {
        self.active_panel_index
    }

    pub fn set_open(&mut self, open: bool, window: &mut Window, cx: &mut Context<Self>) {
        if open != self.is_open {
            self.restoration.discard_pending();
        }
        self.set_open_internal(open, window, cx);
    }

    fn set_open_internal(&mut self, open: bool, window: &mut Window, cx: &mut Context<Self>) {
        if open != self.is_open {
            self.is_open = open;
            if let Some(active_panel) = self.active_panel_entry() {
                active_panel.panel.set_active(open, window, cx);
            }
            if let Some(stacked) = self.stacked_entry() {
                stacked.panel.set_active(open, window, cx);
            }
            if let Some(third) = self.third_panel_index.and_then(|third| self.panel_entries.get(third)) {
                third.panel.set_active(open, window, cx);
            }

            cx.notify();
        }
    }

    pub fn set_panel_zoomed(
        &mut self,
        panel: &AnyView,
        zoomed: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        for entry in &mut self.panel_entries {
            if entry.panel.panel_id() == panel.entity_id() {
                if zoomed != entry.panel.is_zoomed(window, cx) {
                    entry.panel.set_zoomed(zoomed, window, cx);
                }
            } else if entry.panel.is_zoomed(window, cx) {
                entry.panel.set_zoomed(false, window, cx);
            }
        }

        self.workspace
            .update(cx, |workspace, cx| {
                workspace.serialize_workspace(window, cx);
            })
            .ok();
        cx.notify();
    }

    pub fn zoom_out(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        for entry in &mut self.panel_entries {
            if entry.panel.is_zoomed(window, cx) {
                entry.panel.set_zoomed(false, window, cx);
            }
        }
    }

    pub(crate) fn add_panel<T: Panel>(
        &mut self,
        panel: Entity<T>,
        workspace: WeakEntity<Workspace>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> usize {
        let subscriptions = [
            cx.observe(&panel, |_, _, cx| cx.notify()),
            cx.observe_global_in::<SettingsStore>(window, {
                let workspace = workspace.clone();
                let panel = panel.clone();

                move |this, window, cx| {
                    let new_position = panel.read(cx).position(window, cx);
                    if new_position == this.position {
                        return;
                    }

                    let Ok(new_dock) = workspace.update(cx, |workspace, cx| {
                        if panel.is_zoomed(window, cx) {
                            workspace.zoomed_position = Some(new_position);
                        }
                        match new_position {
                            DockPosition::Left => &workspace.left_dock,
                            DockPosition::Bottom => &workspace.bottom_dock,
                            DockPosition::Right => &workspace.right_dock,
                        }
                        .clone()
                    }) else {
                        return;
                    };

                    let panel_id = Entity::entity_id(&panel);
                    let was_visible = this.is_open()
                        && this
                            .visible_panel()
                            .is_some_and(|active_panel| active_panel.panel_id() == panel_id);
                    let size_state = this
                        .panel_entries
                        .iter()
                        .find(|entry| entry.panel.panel_id() == panel_id)
                        .map(|entry| entry.size_state)
                        .unwrap_or_default();

                    let previous_axis = this.position.axis();
                    let next_axis = new_position.axis();
                    let size_state = if previous_axis == next_axis {
                        size_state
                    } else {
                        PanelSizeState::default()
                    };

                    if !this.remove_panel(&panel, window, cx) {
                        // Panel was already moved from this dock
                        return;
                    }

                    new_dock.update(cx, |new_dock, cx| {
                        let index =
                            new_dock.add_panel(panel.clone(), workspace.clone(), window, cx);
                        if let Some(added_panel) = new_dock.panel_for_id(panel_id).cloned() {
                            new_dock.set_panel_size_state(added_panel.as_ref(), size_state, cx);
                        }
                        if was_visible {
                            new_dock.set_open(true, window, cx);
                            new_dock.activate_panel(index, window, cx);
                        }
                    });

                    workspace
                        .update(cx, |workspace, cx| {
                            workspace.serialize_workspace(window, cx);
                        })
                        .ok();
                }
            }),
            {
                let panel = panel.clone();
                let mut last_default_size = panel.read(cx).default_size(window, cx);

                cx.observe_global_in::<SettingsStore>(window, move |this, window, cx| {
                    let default_size = panel.read(cx).default_size(window, cx);
                    if default_size == last_default_size {
                        return;
                    }
                    last_default_size = default_size;

                    let panel_id = Entity::entity_id(&panel);
                    if let Some(entry) = this
                        .panel_entries
                        .iter_mut()
                        .find(|entry| entry.panel.panel_id() == panel_id)
                    {
                        entry.size_state.size = None;
                        entry.panel.size_state_changed(window, cx);
                        cx.notify();
                    }
                })
            },
            cx.subscribe_in(
                &panel,
                window,
                move |this, panel, event, window, cx| match event {
                    PanelEvent::ZoomIn => {
                        this.set_panel_zoomed(&panel.to_any(), true, window, cx);
                        if !PanelHandle::panel_focus_handle(panel, cx).contains_focused(window, cx)
                        {
                            window.focus(&panel.read(cx).activation_focus_handle(cx), cx);
                        }
                        workspace
                            .update(cx, |workspace, cx| {
                                workspace.zoomed = Some(panel.downgrade().into());
                                workspace.zoomed_position =
                                    Some(panel.read(cx).position(window, cx));
                                cx.emit(Event::ZoomChanged);
                            })
                            .ok();
                    }
                    PanelEvent::ZoomOut => {
                        this.set_panel_zoomed(&panel.to_any(), false, window, cx);
                        workspace
                            .update(cx, |workspace, cx| {
                                if workspace.zoomed_position == Some(this.position) {
                                    workspace.zoomed = None;
                                    workspace.zoomed_position = None;
                                    cx.emit(Event::ZoomChanged);
                                }
                                cx.notify();
                            })
                            .ok();
                    }
                    PanelEvent::Activate => {
                        if let Some(ix) = this
                            .panel_entries
                            .iter()
                            .position(|entry| entry.panel.panel_id() == Entity::entity_id(panel))
                        {
                            this.set_open(true, window, cx);
                            this.activate_panel(ix, window, cx);
                            window.focus(&panel.read(cx).activation_focus_handle(cx), cx);
                        }
                    }
                    PanelEvent::Close => {
                        if this
                            .visible_panel()
                            .is_some_and(|p| p.panel_id() == Entity::entity_id(panel))
                        {
                            this.set_open(false, window, cx);
                        }
                    }
                },
            ),
        ];

        let index = match self
            .panel_entries
            .binary_search_by_key(&panel.read(cx).activation_priority(), |entry| {
                entry.panel.activation_priority(cx)
            }) {
            Ok(ix) => {
                if cfg!(debug_assertions) {
                    panic!(
                        "Panels `{}` and `{}` have the same activation priority. Each panel must have a unique priority so the status bar order is deterministic.",
                        T::panel_key(),
                        self.panel_entries[ix].panel.panel_key()
                    );
                }
                ix
            }
            Err(ix) => ix,
        };
        if let Some(active_index) = self.active_panel_index.as_mut()
            && *active_index >= index
        {
            *active_index += 1;
        }
        if let Some(stacked_index) = self.stacked_panel_index.as_mut()
            && *stacked_index >= index
        {
            *stacked_index += 1;
        }
        if let Some(third_index) = self.third_panel_index.as_mut()
            && *third_index >= index
        {
            *third_index += 1;
        }
        let size_state = panel.read(cx).initial_size_state(window, cx);

        self.panel_entries.insert(
            index,
            PanelEntry {
                panel: Arc::new(panel.clone()),
                size_state,
                _subscriptions: subscriptions,
            },
        );

        self.replay_pending_serialized_state(window, cx);

        if panel.read(cx).starts_open(window, cx) {
            self.activate_panel_internal(index, window, cx);
            self.set_open_internal(true, window, cx);
        }

        cx.notify();
        index
    }

    pub(crate) fn restore_serialized_state(
        &mut self,
        serialized: DockData,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.had_saved_layout = true;
        match &mut self.restoration {
            DockRestoreState::Restoring { pending } => {
                *pending = Some(serialized);
                self.replay_pending_serialized_state(window, cx);
            }
            DockRestoreState::Finished => {
                let active_panel_missing = serialized
                    .active_panel
                    .as_deref()
                    .filter(|_| serialized.visible)
                    .is_some_and(|name| self.panel_index_for_persistent_name(name, cx).is_none());
                if !active_panel_missing {
                    self.apply_serialized_state(&serialized, window, cx);
                }
            }
        }
    }

    fn replay_pending_serialized_state(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(serialized) = self.restoration.pending().cloned() else {
            return;
        };
        let waiting_for_active_panel = serialized
            .active_panel
            .as_deref()
            .filter(|_| serialized.visible)
            .is_some_and(|name| self.panel_index_for_persistent_name(name, cx).is_none());
        if waiting_for_active_panel {
            self.set_open_internal(serialized.visible, window, cx);
        } else {
            self.apply_serialized_state(&serialized, window, cx);
            self.restoration.discard_pending();
        }
    }

    fn apply_serialized_state(
        &mut self,
        serialized: &DockData,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(active_panel) = serialized
            .active_panel
            .as_deref()
            .filter(|_| serialized.visible)
            && let Some(idx) = self.panel_index_for_persistent_name(active_panel, cx)
        {
            self.activate_panel_internal(idx, window, cx);
        }
        if serialized.zoom
            && let Some(panel) = self.active_panel()
        {
            panel.set_zoomed(true, window, cx)
        }
        self.set_open_internal(serialized.visible, window, cx);
    }

    pub(crate) fn finish_restoration(&mut self) {
        self.restoration = DockRestoreState::Finished;
    }

    /// Whether this dock's layout came from a save rather than starting new.
    pub fn had_saved_layout(&self) -> bool {
        self.had_saved_layout
    }

    pub fn remove_panel<T: Panel>(
        &mut self,
        panel: &Entity<T>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if let Some(panel_ix) = self
            .panel_entries
            .iter()
            .position(|entry| entry.panel.panel_id() == Entity::entity_id(panel))
        {
            // A third column takes the place of one that leaves.
            if Some(panel_ix) == self.third_panel_index {
                self.third_panel_index = None;
            } else if Some(panel_ix) == self.stacked_panel_index {
                self.stacked_panel_index = self.third_panel_index.take().or(self.stacked_panel_index);
            }
            if let Some(third_index) = self.third_panel_index.as_mut()
                && *third_index > panel_ix
            {
                *third_index -= 1;
            }
            if let Some(stacked_index) = self.stacked_panel_index {
                match panel_ix.cmp(&stacked_index) {
                    std::cmp::Ordering::Less => self.stacked_panel_index = Some(stacked_index - 1),
                    std::cmp::Ordering::Equal => self.stacked_panel_index = None,
                    std::cmp::Ordering::Greater => {}
                }
            }
            if let Some(active_panel_index) = self.active_panel_index.as_mut() {
                match panel_ix.cmp(active_panel_index) {
                    std::cmp::Ordering::Less => {
                        *active_panel_index -= 1;
                    }
                    std::cmp::Ordering::Equal => {
                        // The stacked panel, if any, takes over the dock.
                        // Its index was already moved up above when it sat
                        // after the one leaving; moving it again here showed
                        // a third panel in its place.
                        match self.stacked_panel_index.take() {
                            Some(stacked) => {
                                self.active_panel_index = Some(stacked);
                                self.stacked_panel_index = self.third_panel_index.take();
                            }
                            None => {
                                self.active_panel_index = None;
                                self.set_open(false, window, cx);
                            }
                        }
                    }
                    std::cmp::Ordering::Greater => {}
                }
            }

            self.panel_entries.remove(panel_ix);
            cx.notify();

            true
        } else {
            false
        }
    }

    pub fn panels_len(&self) -> usize {
        self.panel_entries.len()
    }

    pub fn has_agent_panel(&self, cx: &App) -> bool {
        self.panel_entries
            .iter()
            .any(|entry| entry.panel.is_agent_panel(cx))
    }

    pub fn activate_panel(&mut self, panel_ix: usize, window: &mut Window, cx: &mut Context<Self>) {
        if Some(panel_ix) != self.active_panel_index {
            self.restoration.discard_pending();
        }
        self.activate_panel_internal(panel_ix, window, cx);
    }

    fn activate_panel_internal(
        &mut self,
        panel_ix: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if Some(panel_ix) != self.active_panel_index {
            // The stacked panel becomes the active one: both stay in view,
            // in the same places.
            if Some(panel_ix) == self.stacked_panel_index {
                self.stacked_panel_index = self.active_panel_index;
                self.active_panel_index = Some(panel_ix);
                self.stacked_on_top = !self.stacked_on_top;
                cx.notify();
                return;
            }
            if Some(panel_ix) == self.third_panel_index {
                self.third_panel_index = self.active_panel_index;
                self.active_panel_index = Some(panel_ix);
                cx.notify();
                return;
            }
            if self.makes_a_third_column(panel_ix, cx) {
                self.third_panel_index = self.stacked_panel_index;
                self.stacked_panel_index = self.active_panel_index;
                self.active_panel_index = Some(panel_ix);
                if let Some(entry) = self.panel_entries.get(panel_ix) {
                    entry.panel.set_active(true, window, cx);
                }
                cx.notify();
                return;
            }
            // Anything else opened over three columns goes beside the files.
            if let Some(files) = self.edge_index(cx) {
                self.show_panels(files, None, window, cx);
            }

            let stacks = self.stacks_panels(cx)
                && self.is_open
                && self.stacked_panel_index.is_none()
                && self.active_panel_index.is_some();
            if stacks {
                // Keep the open panel where it is and put the new one below,
                // at the same width.
                self.stacked_panel_index = self.active_panel_index;
                self.stacked_on_top = true;
                // Stacked panels share one width; side-by-side ones (an agent
                // thread and another panel) each keep their own.
                let beside = self.active_panel_entry().is_some_and(|entry| entry.panel.wants_own_column(cx))
                    || self.panel_entries.get(panel_ix).is_some_and(|entry| entry.panel.wants_own_column(cx));
                if !beside
                    && let Some(width) = self.active_panel_entry().map(|entry| entry.size_state)
                    && let Some(entry) = self.panel_entries.get_mut(panel_ix)
                {
                    entry.size_state = width;
                }
            } else if self.is_open
                && self.stacks_panels(cx)
                && let Some(active) = self.active_panel_index
                && let Some(stacked) = self.stacked_panel_index()
                && let Some(gives_way) = self.gives_way_to_a_third(active, stacked, cx)
            {
                if let Some(entry) = self.panel_entries.get(gives_way) {
                    entry.panel.set_active(false, window, cx);
                }
                self.stacked_panel_index = Some(if gives_way == active { stacked } else { active });
            } else if let Some(active_panel) = self.active_panel_entry() {
                active_panel.panel.set_active(false, window, cx);
            }

            self.active_panel_index = Some(panel_ix);
            if let Some(active_panel) = self.active_panel_entry() {
                active_panel.panel.set_active(true, window, cx);
            }

            cx.notify();
        }
    }

    /// Two panels show and a third opens: which of the two makes room for
    /// it, when that isn't simply the one in front. The file list stays
    /// (the owner of I, 2026-12-13: "files always stay"): your own AI chat
    /// and the team's activity take turns beside it. The side-by-side
    /// layout has room for all three (`makes_a_third_column`); for any other
    /// panel the narrow one gives way there and the full-height one keeps
    /// its column.
    fn gives_way_to_a_third(&self, active: usize, stacked: usize, cx: &App) -> Option<usize> {
        let tall = |index: usize| self.panel_entries.get(index).is_some_and(|entry| entry.panel.wants_own_column(cx));
        if !crate::SideBySideLayout::is_on(cx) {
            let files = |index: usize| self.panel_role(index, cx) == PanelRole::Files;
            if files(stacked) {
                return Some(active);
            }
            if files(active) {
                return Some(stacked);
            }
        }
        (tall(active) && !tall(stacked)).then_some(stacked)
    }

    /// In the side-by-side layout the file list, the second chat and the
    /// team's activity all show: opening the one that is missing adds a
    /// column (the owner of I, 2026-12-15: the chat must not hide the files).
    fn makes_a_third_column(&self, panel_ix: usize, cx: &App) -> bool {
        if !crate::SideBySideLayout::is_on(cx) || !self.is_open || self.third_panel_index.is_some() {
            return false;
        }
        let (Some(active), Some(stacked)) = (self.active_panel_index, self.stacked_panel_index()) else {
            return false;
        };
        let opened = [panel_ix, active, stacked].map(|index| self.panel_role(index, cx));
        [PanelRole::Files, PanelRole::SecondChat, PanelRole::Overview].iter().all(|role| opened.contains(role))
    }

    pub fn panel_is_layout_ready(&self, panel_ix: usize, cx: &App) -> bool {
        self.panel_entries.get(panel_ix).is_some_and(|entry| entry.panel.layout_ready(cx))
    }

    /// The panels on screen here, the one in front first.
    pub fn visible_panel_indices(&self) -> Vec<usize> {
        if !self.is_open {
            return Vec::new();
        }
        [self.active_panel_index, self.stacked_panel_index(), self.third_panel_index].into_iter().flatten().collect()
    }

    /// Back to two columns, when the side-by-side layout is switched off.
    pub fn drop_third_panel(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.third_panel_index.is_none() {
            return;
        }
        let files = self.visible_panel_indices().into_iter().find(|index| self.panel_role(*index, cx) == PanelRole::Files);
        if let Some(active) = self.active_panel_index {
            let other = files.filter(|files| *files != active).or(self.stacked_panel_index);
            self.show_panels(active, other, window, cx);
        }
    }

    /// Side docks show up to two panels, one above the other; the bottom dock
    /// shows one.
    fn stacks_panels(&self, cx: &App) -> bool {
        self.position != DockPosition::Bottom && WorkspaceSettings::get_global(cx).stack_side_panels
    }

    fn stacked_entry(&self) -> Option<&PanelEntry> {
        let index = self.stacked_panel_index?;
        (Some(index) != self.active_panel_index)
            .then(|| self.panel_entries.get(index))
            .flatten()
    }

    /// Some panels need the dock's full height (an agent thread, the team's
    /// activity). When one shares a side dock with another panel the two are
    /// separate columns side by side instead of one above the other: the
    /// other panel at the window's edge, the tall one next to the editor.
    /// Returns their indices as (outer, inner).
    fn beside_indices(&self, cx: &App) -> Option<(usize, usize)> {
        if !self.is_open {
            return None;
        }
        // Three columns: the file list is the first (`edge_index`), these
        // are the other two.
        if self.edge_index(cx).is_some() {
            let find = |role| self.visible_panel_indices().into_iter().find(|index| self.panel_role(*index, cx) == role);
            return Some((find(PanelRole::SecondChat)?, find(PanelRole::Overview)?));
        }
        let active = self.active_panel_index?;
        let stacked = self.stacked_panel_index.filter(|stacked| *stacked != active)?;
        // The team's activity sits next to the code, with the file list or
        // the second chat at the window's edge, whichever was opened last.
        let role = |index: usize| self.panel_role(index, cx);
        let leads = |index: usize| matches!(role(index), PanelRole::Files | PanelRole::SecondChat);
        if role(active) == PanelRole::Overview && leads(stacked) {
            return Some((stacked, active));
        }
        if role(stacked) == PanelRole::Overview && leads(active) {
            return Some((active, stacked));
        }
        let tall = |index: usize| self.panel_entries.get(index).is_some_and(|entry| entry.panel.wants_own_column(cx));
        match (tall(active), tall(stacked)) {
            (false, true) => Some((active, stacked)),
            // Two tall panels: the one opened last sits next to the editor.
            (true, _) => Some((stacked, active)),
            (false, false) => None,
        }
    }

    /// The file list at the window's edge, when it has two columns beside it.
    fn edge_index(&self, cx: &App) -> Option<usize> {
        self.third_panel_index?;
        self.visible_panel_indices().into_iter().find(|index| self.panel_role(*index, cx) == PanelRole::Files)
    }

    fn column_width(&self, index: usize, window: &Window, cx: &App) -> Option<Pixels> {
        let entry = self.panel_entries.get(index)?;
        Some(entry.size_state.size.unwrap_or_else(|| entry.panel.default_size(window, cx)))
    }

    /// The width of everything but the panel next to the editor, when two
    /// or three sit side by side.
    pub fn beside_outer_width(&self, window: &Window, cx: &App) -> Option<Pixels> {
        let (outer, _) = self.beside_indices(cx)?;
        let edge = self.edge_index(cx).and_then(|edge| self.column_width(edge, window, cx));
        Some(self.column_width(outer, window, cx)? + edge.unwrap_or_default())
    }

    /// How many full-height columns show here.
    pub fn column_count(&self, cx: &App) -> usize {
        if self.beside_indices(cx).is_none() { 1 } else { self.visible_panel_indices().len() }
    }

    /// The panel the dock's own edge resizes: the one next to the editor.
    fn sizing_panel_index(&self, cx: &App) -> Option<usize> {
        self.beside_indices(cx).map(|(_, inner)| inner).or(self.active_panel_index)
    }

    pub fn sizing_panel(&self, cx: &App) -> Option<&Arc<dyn PanelHandle>> {
        let index = self.sizing_panel_index(cx)?;
        self.panel_entries.get(index).map(|entry| &entry.panel)
    }

    /// Whether the panel is on screen in this dock, alone or stacked.
    pub fn is_panel_visible(&self, panel_id: EntityId) -> bool {
        self.visible_panel_indices()
            .into_iter()
            .any(|index| self.panel_entries.get(index).is_some_and(|entry| entry.panel.panel_id() == panel_id))
    }

    /// The second panel on screen, when the dock shows two.
    pub fn stacked_panel_index(&self) -> Option<usize> {
        self.stacked_panel_index.filter(|stacked| Some(*stacked) != self.active_panel_index)
    }

    pub fn panel_role(&self, panel_ix: usize, cx: &App) -> PanelRole {
        self.panel_entries.get(panel_ix).map(|entry| entry.panel.layout_role(cx)).unwrap_or_default()
    }

    pub fn panel_index_for_role(&self, role: PanelRole, cx: &App) -> Option<usize> {
        self.panel_entries.iter().position(|entry| entry.panel.layout_role(cx) == role)
    }

    /// Whether a panel of this kind is on screen here.
    pub fn role_is_visible(&self, role: PanelRole, cx: &App) -> bool {
        self.visible_panel_indices().into_iter().any(|index| self.panel_role(index, cx) == role)
    }

    /// Puts exactly these panels on screen: `active` alone, or with `other`
    /// beside it. Nothing happens when that is what shows already.
    pub fn show_panels(&mut self, active: usize, other: Option<usize>, window: &mut Window, cx: &mut Context<Self>) {
        let other = other.filter(|other| *other != active);
        let before = [self.active_panel_index, self.stacked_panel_index(), self.third_panel_index.take()];
        if before == [Some(active), other, None] {
            return;
        }
        for index in before.into_iter().flatten() {
            if index != active
                && Some(index) != other
                && let Some(entry) = self.panel_entries.get(index)
            {
                entry.panel.set_active(false, window, cx);
            }
        }
        self.active_panel_index = Some(active);
        self.stacked_panel_index = other;
        if before[0] != Some(active)
            && let Some(entry) = self.panel_entries.get(active)
        {
            entry.panel.set_active(true, window, cx);
        }
        if let Some(other) = other
            && !before.contains(&Some(other))
            && let Some(entry) = self.panel_entries.get(other)
        {
            entry.panel.set_active(true, window, cx);
        }
        cx.notify();
    }

    /// Takes one of two stacked panels out of view; the other fills the dock.
    /// Returns false when the panel isn't part of a stack.
    pub fn hide_stacked_panel(
        &mut self,
        panel_ix: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some(stacked) = self.stacked_panel_index else {
            return false;
        };
        if Some(panel_ix) == self.third_panel_index {
            self.third_panel_index = None;
        } else if panel_ix == stacked {
            self.stacked_panel_index = self.third_panel_index.take();
        } else if Some(panel_ix) == self.active_panel_index {
            self.active_panel_index = Some(stacked);
            self.stacked_panel_index = self.third_panel_index.take();
        } else {
            return false;
        }
        if let Some(entry) = self.panel_entries.get(panel_ix) {
            entry.panel.set_active(false, window, cx);
        }
        if let Some(active) = self.active_panel_entry() {
            active.panel.activation_focus_handle(cx).focus(window, cx);
        }
        cx.notify();
        true
    }

    pub fn visible_panel(&self) -> Option<&Arc<dyn PanelHandle>> {
        let entry = self.visible_entry()?;
        Some(&entry.panel)
    }

    pub fn active_panel(&self) -> Option<&Arc<dyn PanelHandle>> {
        let panel_entry = self.active_panel_entry()?;
        Some(&panel_entry.panel)
    }

    fn visible_entry(&self) -> Option<&PanelEntry> {
        if self.is_open {
            self.active_panel_entry()
        } else {
            None
        }
    }

    pub fn zoomed_panel(&self, window: &Window, cx: &App) -> Option<Arc<dyn PanelHandle>> {
        let entry = self.visible_entry()?;
        if entry.panel.is_zoomed(window, cx) {
            Some(entry.panel.clone())
        } else {
            None
        }
    }

    pub fn active_panel_size(&self) -> Option<PanelSizeState> {
        if self.is_open {
            self.active_panel_entry().map(|entry| entry.size_state)
        } else {
            None
        }
    }

    pub fn stored_panel_size(
        &self,
        panel: &dyn PanelHandle,
        window: &Window,
        cx: &App,
    ) -> Option<Pixels> {
        self.panel_entries
            .iter()
            .find(|entry| entry.panel.panel_id() == panel.panel_id())
            .map(|entry| {
                entry
                    .size_state
                    .size
                    .unwrap_or_else(|| entry.panel.default_size(window, cx))
            })
    }

    pub fn stored_panel_size_state(&self, panel: &dyn PanelHandle) -> Option<PanelSizeState> {
        self.panel_entries
            .iter()
            .find(|entry| entry.panel.panel_id() == panel.panel_id())
            .map(|entry| entry.size_state)
    }

    pub fn stored_active_panel_size(&self, window: &Window, cx: &App) -> Option<Pixels> {
        if self.is_open {
            self.active_panel_entry().map(|entry| {
                entry
                    .size_state
                    .size
                    .unwrap_or_else(|| entry.panel.default_size(window, cx))
            })
        } else {
            None
        }
    }

    pub fn set_panel_size_state(
        &mut self,
        panel: &dyn PanelHandle,
        size_state: PanelSizeState,
        cx: &mut Context<Self>,
    ) -> bool {
        if let Some(entry) = self
            .panel_entries
            .iter_mut()
            .find(|entry| entry.panel.panel_id() == panel.panel_id())
        {
            entry.size_state = size_state;
            cx.notify();
            true
        } else {
            false
        }
    }

    pub fn toggle_panel_flexible_size(
        &mut self,
        panel: &dyn PanelHandle,
        current_size: Option<Pixels>,
        current_flex: Option<f32>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(entry) = self
            .panel_entries
            .iter_mut()
            .find(|entry| entry.panel.panel_id() == panel.panel_id())
        else {
            return;
        };
        let currently_flexible = entry.panel.has_flexible_size(window, cx);
        if currently_flexible {
            entry.size_state.size = current_size;
        } else {
            entry.size_state.flex = current_flex;
        }
        let panel_key = entry.panel.panel_key();
        let size_state = entry.size_state;
        let workspace = self.workspace.clone();
        entry
            .panel
            .set_flexible_size(!currently_flexible, window, cx);
        entry.panel.size_state_changed(window, cx);
        cx.defer(move |cx| {
            if let Some(workspace) = workspace.upgrade() {
                workspace.update(cx, |workspace, cx| {
                    workspace.persist_panel_size_state(panel_key, size_state, cx);
                });
            }
        });
        cx.notify();
    }

    fn resize_active_panel(
        &mut self,
        size: Option<Pixels>,
        flex: Option<f32>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let position = self.position;
        let sizing = self.sizing_panel_index(cx);
        if let Some(entry) = sizing.and_then(|index| self.panel_entries.get_mut(index)) {
            let (panel_key, size_state) =
                resize_panel_entry(position, entry, size, flex, window, cx);

            let workspace = self.workspace.clone();
            cx.defer(move |cx| {
                if let Some(workspace) = workspace.upgrade() {
                    workspace.update(cx, |workspace, cx| {
                        workspace.persist_panel_size_state(panel_key, size_state, cx);
                    });
                }
            });
            cx.notify();
        }
    }

    /// Resizes the active panel and, when this dock is included in
    /// `resize_all_panels_in_dock`, all panels using the same sizing mode.
    pub fn resize_panel_sizes(
        &mut self,
        size: Option<Pixels>,
        flex: Option<f32>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        // Side by side, each panel keeps its own width: the edge moves only
        // the one next to the editor.
        if self.should_resize_all_panels(cx) && self.beside_indices(cx).is_none() {
            self.resize_all_panels(size, flex, window, cx);
        } else {
            self.resize_active_panel(size, flex, window, cx);
        }
    }

    /// Resets the active panel and, when this dock is included in
    /// `resize_all_panels_in_dock`, all panels using the same sizing mode.
    pub fn reset_panel_sizes(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.should_resize_all_panels(cx) {
            self.reset_all_panel_sizes(window, cx);
        } else {
            self.reset_active_panel_size(window, cx);
        }
    }

    fn reset_active_panel_size(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let state = PanelSizeState::default();
        self.resize_active_panel(state.size, state.flex, window, cx);
    }

    fn reset_all_panel_sizes(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(active_entry) = self.active_panel_entry() else {
            return;
        };
        let size =
            (!panel_uses_flexible_width(self.position, active_entry.panel.as_ref(), window, cx))
                .then(|| active_entry.panel.default_size(window, cx));
        self.resize_all_panels(size, None, window, cx);
    }

    fn should_resize_all_panels(&self, cx: &App) -> bool {
        WorkspaceSettings::get_global(cx)
            .resize_all_panels_in_dock
            .contains(&self.position)
    }

    fn resize_all_panels(
        &mut self,
        size: Option<Pixels>,
        flex: Option<f32>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(active_panel_index) = self.active_panel_index else {
            return;
        };

        let active_panel_uses_flexible_width = {
            let Some(active_entry) = self.panel_entries.get(active_panel_index) else {
                return;
            };
            panel_uses_flexible_width(self.position, active_entry.panel.as_ref(), window, cx)
        };
        let mut size_states_to_persist = Vec::new();
        for entry in &mut self.panel_entries {
            if panel_uses_flexible_width(self.position, entry.panel.as_ref(), window, cx)
                == active_panel_uses_flexible_width
            {
                size_states_to_persist.push(resize_panel_entry(
                    self.position,
                    entry,
                    size,
                    flex,
                    window,
                    cx,
                ));
            }
        }

        let workspace = self.workspace.clone();
        cx.defer(move |cx| {
            if let Some(workspace) = workspace.upgrade() {
                workspace.update(cx, |workspace, cx| {
                    for (panel_key, size_state) in size_states_to_persist {
                        workspace.persist_panel_size_state(panel_key, size_state, cx);
                    }
                });
            }
        });

        cx.notify();
    }

    /// Two panels, one above the other. The lower one has a slim header with
    /// its name and a button to hide it; drag the header to share the
    /// height, double-click it to go back to the usual split.
    /// Two panels as full-height columns, with a divider that resizes the
    /// one at the window's edge.
    fn render_beside(&self, window: &Window, cx: &Context<Self>) -> Option<impl IntoElement> {
        let (outer_ix, inner_ix) = self.beside_indices(cx)?;
        let (outer, inner) = (self.panel_entries.get(outer_ix)?, self.panel_entries.get(inner_ix)?);
        let outer_width = self.column_width(outer_ix, window, cx)?;
        let colors = cx.theme().colors();
        let position = self.position;
        let column = |entry: &PanelEntry| entry.panel.to_any().cached(StyleRefinement::default().v_flex().size_full());
        let outer_column = div()
            .h_full()
            .w(outer_width)
            .min_w(px(BESIDE_MIN_WIDTH))
            // In a dock wider than the two together (the side-by-side layout
            // with no code showing), both columns take their share.
            .flex_grow(f32::from(outer_width))
            .flex_shrink(1.)
            .overflow_hidden()
            .child(column(outer));
        // Starts from its own width, like the outer one, so a dock too
        // narrow for both shrinks the two in proportion. Starting from
        // nothing left it at its minimum while the outer kept everything.
        let inner_width = inner.size_state.size.unwrap_or_else(|| inner.panel.default_size(window, cx));
        let inner_column = div()
            .h_full()
            .flex_grow(f32::from(inner_width))
            .flex_shrink(1.)
            .flex_basis(inner_width)
            .min_w(px(BESIDE_MIN_WIDTH))
            .overflow_hidden()
            .child(column(inner));
        let divider = div()
            .id("dock-beside-divider")
            .h_full()
            .w(px(5.))
            .flex_shrink_0()
            .cursor_col_resize()
            .border_color(colors.border)
            .map(|this| match position {
                DockPosition::Right => this.border_r_1(),
                _ => this.border_l_1(),
            })
            .hover(|style| style.bg(colors.ghost_element_hover))
            .on_drag(DraggedDockStack, |dragged, _, _, cx| {
                cx.stop_propagation();
                cx.new(|_| dragged.clone())
            })
            .on_click(cx.listener(move |dock, event: &gpui::ClickEvent, window, cx| {
                if event.click_count() == 2 {
                    dock.set_beside_outer_width(None, window, cx);
                }
            }));
        let row = h_flex().id("dock-beside").size_full();
        let row = match position {
            DockPosition::Right => row.child(inner_column).child(divider).child(outer_column),
            _ => row.child(outer_column).child(divider).child(inner_column),
        };
        let row = row.on_drag_move(cx.listener(
            move |dock, event: &gpui::DragMoveEvent<DraggedDockStack>, window, cx| {
                let width = f32::from(event.bounds.size.width);
                let offset = match position {
                    DockPosition::Right => f32::from(event.bounds.right() - event.event.position.x),
                    _ => f32::from(event.event.position.x - event.bounds.left()),
                };
                if let Some(outer) = beside_outer_width_for(offset, width) {
                    dock.set_beside_outer_width(Some(px(outer)), window, cx);
                }
            },
        ));
        let Some(edge_ix) = self.edge_index(cx) else {
            return Some(row);
        };
        // The file list first, then those two.
        let edge = self.panel_entries.get(edge_ix)?;
        let edge_width = self.column_width(edge_ix, window, cx)?;
        let rest_width = outer_width + inner_width;
        Some(
            h_flex()
                .id("dock-three-columns")
                .size_full()
                .child(
                    div()
                        .h_full()
                        .w(edge_width)
                        .min_w(px(BESIDE_MIN_WIDTH))
                        .flex_grow(f32::from(edge_width))
                        .flex_shrink(1.)
                        .overflow_hidden()
                        .child(column(edge)),
                )
                .child(
                    div()
                        .id("dock-edge-divider")
                        .h_full()
                        .w(px(5.))
                        .flex_shrink_0()
                        .cursor_col_resize()
                        .border_color(colors.border)
                        .border_l_1()
                        .hover(|style| style.bg(colors.ghost_element_hover))
                        .on_drag(DraggedDockEdge, |dragged, _, _, cx| {
                            cx.stop_propagation();
                            cx.new(|_| dragged.clone())
                        })
                        .on_click(cx.listener(move |dock, event: &gpui::ClickEvent, window, cx| {
                            if event.click_count() == 2 {
                                dock.set_column_width(edge_ix, None, window, cx);
                            }
                        })),
                )
                .child(
                    div()
                        .h_full()
                        .flex_grow(f32::from(rest_width))
                        .flex_shrink(1.)
                        .flex_basis(rest_width)
                        .min_w(px(2. * BESIDE_MIN_WIDTH))
                        .overflow_hidden()
                        .child(row),
                )
                .on_drag_move(cx.listener(
                    move |dock, event: &gpui::DragMoveEvent<DraggedDockEdge>, window, cx| {
                        let max = f32::from(event.bounds.size.width) - 2. * BESIDE_MIN_WIDTH;
                        if max >= BESIDE_MIN_WIDTH {
                            let offset = f32::from(event.event.position.x - event.bounds.left());
                            let width = px(offset.clamp(BESIDE_MIN_WIDTH, max));
                            dock.set_column_width(edge_ix, Some(width), window, cx);
                        }
                    },
                )),
        )
    }

    /// Sets (or with `None`, resets) the width of the panel at the window's
    /// edge. The dock keeps its overall width, so the other panel takes up
    /// the difference.
    fn set_beside_outer_width(&mut self, width: Option<Pixels>, window: &mut Window, cx: &mut Context<Self>) {
        if let Some((outer_ix, _)) = self.beside_indices(cx) {
            self.set_column_width(outer_ix, width, window, cx);
        }
    }

    fn set_column_width(&mut self, index: usize, width: Option<Pixels>, window: &mut Window, cx: &mut Context<Self>) {
        let Some(entry) = self.panel_entries.get_mut(index) else {
            return;
        };
        entry.size_state.size = width.map(|width| width.round());
        entry.panel.size_state_changed(window, cx);
        let (panel_key, size_state) = (entry.panel.panel_key(), entry.size_state);
        let workspace = self.workspace.clone();
        cx.defer(move |cx| {
            if let Some(workspace) = workspace.upgrade() {
                workspace.update(cx, |workspace, cx| {
                    workspace.persist_panel_size_state(panel_key, size_state, cx);
                });
            }
        });
        cx.notify();
    }

    fn render_stack(
        &self,
        top: &PanelEntry,
        bottom: &PanelEntry,
        window: &Window,
        cx: &Context<Self>,
    ) -> impl IntoElement {
        let colors = cx.theme().colors();
        let expanded = self.stack_split < STACK_DEFAULT_SPLIT;
        let bottom_id = bottom.panel.panel_id();
        let name = bottom.panel.icon_tooltip(window, cx).unwrap_or("Panel");
        let icon = bottom.panel.icon(window, cx);
        v_flex()
            .id("dock-stack")
            .size_full()
            .child(
                div()
                    .w_full()
                    .h(gpui::relative(self.stack_split))
                    .min_h(px(STACK_MIN_HEIGHT))
                    .overflow_hidden()
                    .child(
                        top.panel
                            .to_any()
                            .cached(StyleRefinement::default().v_flex().size_full()),
                    ),
            )
            .child(
                div()
                    .id("dock-stack-divider")
                    .w_full()
                    .h(px(5.))
                    .flex_shrink_0()
                    .cursor_row_resize()
                    .hover(|style| style.bg(colors.ghost_element_hover))
                    .on_drag(DraggedDockStack, |dragged, _, _, cx| {
                        cx.stop_propagation();
                        cx.new(|_| dragged.clone())
                    })
                    .on_click(cx.listener(|dock, event: &gpui::ClickEvent, _, cx| {
                        if event.click_count() == 2 {
                            dock.stack_split = STACK_DEFAULT_SPLIT;
                            cx.notify();
                        }
                    })),
            )
            .child(
                h_flex()
                    .id("dock-stack-split")
                    .w_full()
                    .h(px(24.))
                    .flex_shrink_0()
                    .px_2()
                    .gap_1p5()
                    .border_t_1()
                    .border_b_1()
                    .border_color(colors.border)
                    .bg(colors.title_bar_background)
                    .when_some(icon, |this, icon| {
                        this.child(Icon::new(icon).size(IconSize::XSmall).color(Color::Muted))
                    })
                    .child(Label::new(name).size(LabelSize::XSmall).color(Color::Muted))
                    .child(div().flex_1())
                    // No dragging: one button switches the lower panel between
                    // its usual share of the height and most of it.
                    .child(
                        IconButton::new(
                            "dock-stack-expand",
                            if expanded { IconName::Minimize } else { IconName::Maximize },
                        )
                        .icon_size(IconSize::XSmall)
                        .icon_color(Color::Muted)
                        .tooltip(Tooltip::text(if expanded {
                            format!("Make {name} smaller")
                        } else {
                            format!("Make {name} bigger")
                        }))
                        .on_click(cx.listener(move |dock, _, _, cx| {
                            cx.stop_propagation();
                            dock.stack_split = if expanded { STACK_DEFAULT_SPLIT } else { STACK_EXPANDED_SPLIT };
                            cx.notify();
                        })),
                    )
                    .child(
                        IconButton::new("dock-stack-hide", IconName::Close)
                            .icon_size(IconSize::XSmall)
                            .tooltip(Tooltip::text(format!("Hide {name}")))
                            .on_click(cx.listener(move |dock, _, window, cx| {
                                cx.stop_propagation();
                                if let Some(ix) = dock
                                    .panel_entries
                                    .iter()
                                    .position(|entry| entry.panel.panel_id() == bottom_id)
                                {
                                    dock.hide_stacked_panel(ix, window, cx);
                                }
                            })),
                    )
            )
            .child(
                div()
                    .w_full()
                    .flex_1()
                    .min_h(px(STACK_MIN_HEIGHT))
                    .overflow_hidden()
                    .child(
                        bottom
                            .panel
                            .to_any()
                            .cached(StyleRefinement::default().v_flex().size_full()),
                    ),
            )
            .on_drag_move(cx.listener(|dock, event: &gpui::DragMoveEvent<DraggedDockStack>, _, cx| {
                let height = f32::from(event.bounds.size.height);
                if height <= 0. {
                    return;
                }
                let offset = f32::from(event.event.position.y - event.bounds.top());
                let min = (STACK_MIN_HEIGHT / height).min(0.5);
                dock.stack_split = (offset / height).clamp(min, 1. - min);
                cx.notify();
            }))
    }

    pub fn toggle_action(&self) -> Box<dyn Action> {
        match self.position {
            DockPosition::Left => crate::ToggleLeftDock.boxed_clone(),
            DockPosition::Bottom => crate::ToggleBottomDock.boxed_clone(),
            DockPosition::Right => crate::ToggleRightDock.boxed_clone(),
        }
    }

    fn dispatch_context() -> KeyContext {
        let mut dispatch_context = KeyContext::new_with_defaults();
        dispatch_context.add("Dock");

        dispatch_context
    }

    pub fn clamp_panel_size(&mut self, max_size: Pixels, window: &Window, cx: &mut Context<Self>) {
        let max_size = (max_size - RESIZE_HANDLE_SIZE).abs();
        let mut clamped = false;
        for entry in &mut self.panel_entries {
            let uses_flexible_width =
                panel_uses_flexible_width(self.position, entry.panel.as_ref(), window, cx);
            if uses_flexible_width {
                continue;
            }

            let size = entry
                .size_state
                .size
                .unwrap_or_else(|| entry.panel.default_size(window, cx));
            if size > max_size {
                entry.size_state.size = Some(max_size.max(RESIZE_HANDLE_SIZE));
                clamped = true;
            }
        }
        if clamped {
            cx.notify();
        }
    }

    pub(crate) fn load_persisted_size_state(
        workspace: &Workspace,
        panel_key: &'static str,
        cx: &App,
    ) -> Option<PanelSizeState> {
        let workspace_id = workspace
            .database_id()
            .map(|id| i64::from(id).to_string())
            .or(workspace.session_id())?;
        let kvp = KeyValueStore::global(cx);
        let scope = kvp.scoped(PANEL_SIZE_STATE_KEY);
        scope
            .read(&format!("{workspace_id}:{panel_key}"))
            .log_err()
            .flatten()
            .and_then(|json| serde_json::from_str::<PanelSizeState>(&json).log_err())
    }
}

impl Render for Dock {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let dispatch_context = Self::dispatch_context();
        if let Some(entry) = self.visible_entry() {
            let position = self.position;
            let create_resize_handle = || {
                let handle = div()
                    .id("resize-handle")
                    .on_drag(DraggedDock(position), |dock, _, _, cx| {
                        cx.stop_propagation();
                        cx.new(|_| dock.clone())
                    })
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(|_, _: &MouseDownEvent, _, cx| {
                            cx.stop_propagation();
                        }),
                    )
                    .on_mouse_up(
                        MouseButton::Left,
                        cx.listener(|dock, e: &MouseUpEvent, window, cx| {
                            if e.click_count == 2 {
                                dock.reset_panel_sizes(window, cx);
                                dock.workspace
                                    .update(cx, |workspace, cx| {
                                        workspace.serialize_workspace(window, cx);
                                    })
                                    .ok();
                                cx.stop_propagation();
                            }
                        }),
                    )
                    .occlude();
                match self.position() {
                    DockPosition::Left => deferred(
                        handle
                            .absolute()
                            .right(-RESIZE_HANDLE_SIZE / 2.)
                            .top(px(0.))
                            .h_full()
                            .w(RESIZE_HANDLE_SIZE)
                            .cursor_col_resize(),
                    ),
                    DockPosition::Bottom => deferred(
                        handle
                            .absolute()
                            .top(-RESIZE_HANDLE_SIZE / 2.)
                            .left(px(0.))
                            .w_full()
                            .h(RESIZE_HANDLE_SIZE)
                            .cursor_row_resize(),
                    ),
                    DockPosition::Right => deferred(
                        handle
                            .absolute()
                            .top(px(0.))
                            .left(-RESIZE_HANDLE_SIZE / 2.)
                            .h_full()
                            .w(RESIZE_HANDLE_SIZE)
                            .cursor_col_resize(),
                    ),
                }
            };

            div()
                .id("dock-panel")
                .key_context(dispatch_context)
                .track_focus(&self.focus_handle(cx))
                .focus_follows_mouse(self.focus_follows_mouse, cx)
                .flex()
                .bg(cx.theme().colors().panel_background)
                .border_color(cx.theme().colors().border)
                .overflow_hidden()
                .map(|this| match self.position().axis() {
                    // Width and height are always set on the workspace wrapper in
                    // render_dock, so fill whatever space the wrapper provides.
                    Axis::Horizontal => this.w_full().h_full().flex_row(),
                    Axis::Vertical => this.h_full().w_full().flex_col(),
                })
                .map(|this| match self.position() {
                    DockPosition::Left => this.border_r_1(),
                    DockPosition::Right => this.border_l_1(),
                    DockPosition::Bottom => this.border_t_1(),
                })
                .child(
                    div()
                        .map(|this| match self.position().axis() {
                            Axis::Horizontal => this.w_full().h_full(),
                            Axis::Vertical => this.h_full().w_full(),
                        })
                        .map(|this| match self.stacked_entry() {
                            Some(_) if !entry.panel.is_zoomed(window, cx) && self.beside_indices(cx).is_some() => {
                                this.children(self.render_beside(window, cx))
                            }
                            Some(stacked) if !entry.panel.is_zoomed(window, cx) => {
                                let (top, bottom) = if self.stacked_on_top {
                                    (stacked, entry)
                                } else {
                                    (entry, stacked)
                                };
                                this.child(self.render_stack(top, bottom, window, cx))
                            }
                            _ => this.child(
                                entry
                                    .panel
                                    .to_any()
                                    .cached(StyleRefinement::default().v_flex().size_full()),
                            ),
                        }),
                )
                .when(self.resizable(cx), |this| {
                    this.child(create_resize_handle())
                })
        } else {
            div()
                .id("dock-panel")
                .key_context(dispatch_context)
                .track_focus(&self.focus_handle(cx))
        }
    }
}

impl PanelButtons {
    pub fn new(dock: Entity<Dock>, cx: &mut Context<Self>) -> Self {
        cx.observe(&dock, |_, _, cx| cx.notify()).detach();
        let settings_subscription = cx.observe_global::<SettingsStore>(|_, cx| cx.notify());
        Self {
            dock,
            _settings_subscription: settings_subscription,
        }
    }
}

impl Render for PanelButtons {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let dock = self.dock.read(cx);
        let active_index = dock.active_panel_index;
        let stacked_index = dock.stacked_entry().and(dock.stacked_panel_index);
        let is_open = dock.is_open;
        let dock_position = dock.position;
        let third_index = dock.third_panel_index;

        let (menu_anchor, menu_attach) = match dock.position {
            DockPosition::Left => (Anchor::BottomLeft, Anchor::TopLeft),
            DockPosition::Bottom | DockPosition::Right => (Anchor::BottomRight, Anchor::TopRight),
        };

        let dock_entity = self.dock.clone();
        let workspace = dock.workspace.clone();
        let mut buttons: Vec<_> = dock
            .panel_entries
            .iter()
            .enumerate()
            .filter_map(|(i, entry)| {
                let icon = entry.panel.icon(window, cx)?;
                let icon_tooltip = entry
                    .panel
                    .icon_tooltip(window, cx)
                    .ok_or_else(|| {
                        anyhow::anyhow!("can't render a panel button without an icon tooltip")
                    })
                    .log_err()?;
                let name = entry.panel.persistent_name();
                let panel = entry.panel.clone();
                let supports_flexible = panel.supports_flexible_size(cx);
                let currently_flexible = panel.has_flexible_size(window, cx);
                let dock_for_menu = dock_entity.clone();
                let dock_for_button = dock_entity.clone();
                let workspace_for_menu = workspace.clone();

                let in_stack = is_open
                    && stacked_index.is_some()
                    && (Some(i) == active_index || Some(i) == stacked_index || Some(i) == third_index);
                let is_active_button = (Some(i) == active_index && is_open) || in_stack;
                let (action, tooltip) = if in_stack {
                    let action = dock.toggle_action();
                    let tooltip: SharedString = format!("Hide {}", icon_tooltip).into();
                    (action, tooltip)
                } else if is_active_button {
                    let action = dock.toggle_action();

                    let tooltip: SharedString =
                        format!("Close {} Dock", dock.position.label()).into();

                    (action, tooltip)
                } else {
                    let action = entry.panel.toggle_action(window, cx);

                    (action, icon_tooltip.into())
                };

                let focus_handle = dock.focus_handle(cx);
                let icon_label = entry.panel.icon_label(window, cx);

                Some(
                    right_click_menu(name)
                        .menu(move |window, cx| {
                            const POSITIONS: [DockPosition; 3] = [
                                DockPosition::Left,
                                DockPosition::Right,
                                DockPosition::Bottom,
                            ];

                            let panel_hide = panel.hide_button_setting(cx);
                            ContextMenu::build(window, cx, |mut menu, _, cx| {
                                let mut has_position_entries = false;
                                for position in POSITIONS {
                                    if panel.position_is_valid(position, cx) {
                                        let is_current = position == dock_position;
                                        let panel = panel.clone();
                                        menu = menu.toggleable_entry(
                                            format!("Dock {}", position.label()),
                                            is_current,
                                            IconPosition::Start,
                                            None,
                                            move |window, cx| {
                                                if !is_current {
                                                    panel.set_position(position, window, cx);
                                                }
                                            },
                                        );
                                        has_position_entries = true;
                                    }
                                }
                                if supports_flexible {
                                    if has_position_entries {
                                        menu = menu.separator();
                                    }
                                    let panel_for_flex = panel.clone();
                                    let dock_for_flex = dock_for_menu.clone();
                                    let workspace_for_flex = workspace_for_menu.clone();
                                    menu = menu.toggleable_entry(
                                        "Flex Width",
                                        currently_flexible,
                                        IconPosition::Start,
                                        None,
                                        move |window, cx| {
                                            if !currently_flexible {
                                                if let Some(ws) = workspace_for_flex.upgrade() {
                                                    ws.update(cx, |workspace, cx| {
                                                        workspace.toggle_dock_panel_flexible_size(
                                                            &dock_for_flex,
                                                            panel_for_flex.as_ref(),
                                                            window,
                                                            cx,
                                                        );
                                                    });
                                                }
                                            }
                                        },
                                    );
                                    let panel_for_fixed = panel.clone();
                                    let dock_for_fixed = dock_for_menu.clone();
                                    let workspace_for_fixed = workspace_for_menu.clone();
                                    menu = menu.toggleable_entry(
                                        "Fixed Width",
                                        !currently_flexible,
                                        IconPosition::Start,
                                        None,
                                        move |window, cx| {
                                            if currently_flexible {
                                                if let Some(ws) = workspace_for_fixed.upgrade() {
                                                    ws.update(cx, |workspace, cx| {
                                                        workspace.toggle_dock_panel_flexible_size(
                                                            &dock_for_fixed,
                                                            panel_for_fixed.as_ref(),
                                                            window,
                                                            cx,
                                                        );
                                                    });
                                                }
                                            }
                                        },
                                    );
                                }
                                if let Some(hide) = panel_hide {
                                    menu = crate::status_bar::add_hide_button_entry(
                                        menu.separator(),
                                        hide,
                                    );
                                }
                                menu
                            })
                        })
                        .anchor(menu_anchor)
                        .attach(menu_attach)
                        .trigger(move |is_active, _window, _cx| {
                            // Include active state in element ID to invalidate the cached
                            // tooltip when panel state changes (e.g., via keyboard shortcut)
                            let button = IconButton::new((name, is_active_button as u64), icon)
                                .icon_size(IconSize::Small)
                                .toggle_state(is_active_button)
                                .tab_index(0isize)
                                .aria_label(icon_tooltip)
                                .on_click({
                                    let action = action.boxed_clone();
                                    let dock = dock_for_button.clone();
                                    move |_, window, cx| {
                                        // One of two stacked panels: hide just that one.
                                        if in_stack
                                            && dock.update(cx, |dock, cx| {
                                                dock.hide_stacked_panel(i, window, cx)
                                            })
                                        {
                                            return;
                                        }
                                        window.focus(&focus_handle, cx);
                                        window.dispatch_action(action.boxed_clone(), cx)
                                    }
                                })
                                .when(!is_active, |this| {
                                    this.tooltip(move |_window, cx| {
                                        Tooltip::for_action(tooltip.clone(), &*action, cx)
                                    })
                                });

                            div().relative().child(button).when_some(
                                icon_label
                                    .clone()
                                    .filter(|_| !is_active_button)
                                    .and_then(|label| label.parse::<usize>().ok()),
                                |this, count| this.child(CountBadge::new(count)),
                            )
                        }),
                )
            })
            .collect();

        if dock_position == DockPosition::Right {
            buttons.reverse();
        }

        let has_buttons = !buttons.is_empty();

        h_flex()
            .gap_1()
            .when(
                has_buttons
                    && (dock.position == DockPosition::Bottom
                        || dock.position == DockPosition::Right),
                |this| this.child(Divider::vertical().color(DividerColor::Border)),
            )
            .children(buttons)
            .when(has_buttons && dock.position == DockPosition::Left, |this| {
                this.child(Divider::vertical().color(DividerColor::Border))
            })
    }
}

impl StatusItemView for PanelButtons {
    fn set_active_pane_item(
        &mut self,
        _active_pane_item: Option<&dyn crate::ItemHandle>,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) {
        // Nothing to do, panel buttons don't depend on the active center item
    }

    fn hide_setting(&self, _: &App) -> Option<HideStatusItem> {
        // Panel buttons are hidden on a per-panel basis through each panel
        // button's own context menu.
        None
    }
}

#[cfg(any(test, feature = "test-support"))]
pub mod test {
    use super::*;
    use gpui::{App, Context, Window, actions, div};

    pub struct TestPanel {
        pub position: DockPosition,
        pub zoomed: bool,
        pub active: bool,
        pub focus_handle: FocusHandle,
        pub activation_focus_handle: Option<FocusHandle>,
        pub default_size: Pixels,
        pub flexible: bool,
        pub activation_priority: u32,
        pub agent: bool,
        pub role: PanelRole,
        pub layout_ready: bool,
    }
    actions!(test_only, [ToggleTestPanel]);

    impl EventEmitter<PanelEvent> for TestPanel {}

    impl TestPanel {
        pub fn new(position: DockPosition, activation_priority: u32, cx: &mut App) -> Self {
            Self {
                position,
                zoomed: false,
                active: false,
                focus_handle: cx.focus_handle(),
                activation_focus_handle: None,
                default_size: px(300.),
                flexible: false,
                activation_priority,
                agent: false,
                role: PanelRole::Other,
                layout_ready: true,
            }
        }

        pub fn new_flexible(
            position: DockPosition,
            activation_priority: u32,
            cx: &mut App,
        ) -> Self {
            Self {
                flexible: true,
                ..Self::new(position, activation_priority, cx)
            }
        }

        pub fn new_with_activation_child(
            position: DockPosition,
            activation_priority: u32,
            cx: &mut App,
        ) -> Self {
            Self {
                activation_focus_handle: Some(cx.focus_handle()),
                ..Self::new(position, activation_priority, cx)
            }
        }
    }

    impl Render for TestPanel {
        fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
            div()
                .id("test")
                .track_focus(&self.focus_handle(cx))
                .children(self.activation_focus_handle.iter().map(|focus_handle| {
                    div().id("test-activation-child").track_focus(focus_handle)
                }))
        }
    }

    impl Panel for TestPanel {
        fn is_agent_panel(&self) -> bool {
            self.agent
        }

        fn layout_role(&self) -> PanelRole {
            self.role
        }

        fn layout_ready(&self, _cx: &App) -> bool {
            self.layout_ready
        }

        fn activation_focus_handle(&self, cx: &App) -> FocusHandle {
            self.activation_focus_handle
                .clone()
                .unwrap_or_else(|| self.focus_handle(cx))
        }

        fn persistent_name() -> &'static str {
            "TestPanel"
        }

        fn panel_key() -> &'static str {
            "TestPanel"
        }

        fn position(&self, _window: &Window, _: &App) -> super::DockPosition {
            self.position
        }

        fn position_is_valid(&self, _: super::DockPosition) -> bool {
            true
        }

        fn set_position(&mut self, position: DockPosition, _: &mut Window, cx: &mut Context<Self>) {
            self.position = position;
            cx.update_global::<SettingsStore, _>(|_, _| {});
        }

        fn default_size(&self, _window: &Window, _: &App) -> Pixels {
            self.default_size
        }

        fn initial_size_state(&self, _window: &Window, _: &App) -> PanelSizeState {
            PanelSizeState {
                size: None,
                flex: None,
            }
        }

        fn supports_flexible_size(&self) -> bool {
            self.flexible
        }

        fn has_flexible_size(&self, _window: &Window, _: &App) -> bool {
            self.flexible
        }

        fn set_flexible_size(
            &mut self,
            flexible: bool,
            _window: &mut Window,
            _cx: &mut Context<Self>,
        ) {
            self.flexible = flexible;
        }

        fn icon(&self, _window: &Window, _: &App) -> Option<ui::IconName> {
            None
        }

        fn icon_tooltip(&self, _window: &Window, _cx: &App) -> Option<&'static str> {
            None
        }

        fn toggle_action(&self) -> Box<dyn Action> {
            ToggleTestPanel.boxed_clone()
        }

        fn is_zoomed(&self, _window: &Window, _: &App) -> bool {
            self.zoomed
        }

        fn set_zoomed(&mut self, zoomed: bool, _window: &mut Window, _cx: &mut Context<Self>) {
            self.zoomed = zoomed;
        }

        fn set_active(&mut self, active: bool, _window: &mut Window, _cx: &mut Context<Self>) {
            self.active = active;
        }

        fn activation_priority(&self) -> u32 {
            self.activation_priority
        }
    }

    impl Focusable for TestPanel {
        fn focus_handle(&self, _cx: &App) -> FocusHandle {
            self.focus_handle.clone()
        }
    }
}

/// An ✕ for a panel's own header that closes the dock holding panel `T`.
pub fn close_panel_button<T: Panel>(workspace: gpui::WeakEntity<crate::Workspace>) -> ui::IconButton {
    use ui::{ButtonCommon, Clickable, IconButtonShape};
    ui::IconButton::new(gpui::SharedString::from(format!("close-panel-{}", T::persistent_name())), ui::IconName::Close)
        .icon_size(ui::IconSize::Small)
        .shape(IconButtonShape::Square)
        .tooltip(ui::Tooltip::text("Close Panel"))
        .on_click(move |_, window, cx| {
            workspace
                .update(cx, |workspace, cx| workspace.close_panel::<T>(window, cx))
                .ok();
        })
}
