//! A small menu that gathers the layout controls in one place: which areas
//! show, where the bottom panel and the terminal sit, and the full screen
//! and focus modes.

use gpui::{
    Action, App, DismissEvent, EventEmitter, FocusHandle, Focusable, WeakEntity, Window,
    prelude::*,
};
use settings::{BottomDockLayout, Settings as _, TerminalDockPosition, update_settings_file};
use terminal::terminal_settings::TerminalSettings;
use ui::{
    Color, Context, Icon, IconName, IconSize, KeyBinding, Label, LabelSize, ListItem,
    ListItemSpacing, ListSubHeader, prelude::*, v_flex,
};
use util::ResultExt as _;
use workspace::{
    ModalView, SideBySideLayout, StatusBarSettings, ToggleBottomDock, ToggleCenteredLayout,
    ToggleLeftDock, ToggleRightDock, ToggleZoom, Workspace, WorkspaceSettings,
};

/// Where the side-by-side layout is remembered between launches.
const SIDE_BY_SIDE_KEY: &str = "layout_side_by_side";

/// Puts the window back in the layout it was left in.
pub fn restore_side_by_side(cx: &mut App) {
    let on = db::kvp::KeyValueStore::global(cx)
        .read_kvp(SIDE_BY_SIDE_KEY)
        .log_err()
        .flatten()
        .is_some_and(|value| value == "true");
    cx.set_global(SideBySideLayout(on));
}

fn set_side_by_side(on: bool, cx: &mut App) {
    cx.set_global(SideBySideLayout(on));
    let kvp = db::kvp::KeyValueStore::global(cx);
    db::write_and_log(cx, move || async move { kvp.write_kvp(SIDE_BY_SIDE_KEY.to_string(), on.to_string()).await });
}

use super::ToggleFullScreen;

#[derive(Clone, Copy, PartialEq)]
enum Choice {
    LeftDock,
    RightDock,
    BottomDock,
    StatusBar,
    Align(BottomDockLayout),
    Terminal(TerminalDockPosition),
    SideBySide,
    FullScreen,
    ZoomPane,
    Centered,
}

const GROUPS: &[(&str, &[Choice])] = &[
    (
        "Show",
        &[
            Choice::LeftDock,
            Choice::RightDock,
            Choice::BottomDock,
            Choice::StatusBar,
        ],
    ),
    (
        "Bottom panel alignment",
        &[
            Choice::Align(BottomDockLayout::LeftAligned),
            Choice::Align(BottomDockLayout::RightAligned),
            Choice::Align(BottomDockLayout::Contained),
            Choice::Align(BottomDockLayout::Full),
        ],
    ),
    ("Layout", &[Choice::SideBySide]),
    (
        "Terminal",
        &[
            Choice::Terminal(TerminalDockPosition::Bottom),
            Choice::Terminal(TerminalDockPosition::Right),
        ],
    ),
    (
        "Modes",
        &[Choice::FullScreen, Choice::ZoomPane, Choice::Centered],
    ),
];

fn all_choices() -> impl Iterator<Item = Choice> {
    GROUPS.iter().flat_map(|(_, choices)| choices.iter().copied())
}

impl Choice {
    fn label(self) -> &'static str {
        match self {
            Choice::LeftDock => "Left side bar",
            Choice::RightDock => "Right side bar",
            Choice::BottomDock => "Bottom panel",
            Choice::StatusBar => "Status bar",
            Choice::Align(BottomDockLayout::LeftAligned) => "Left",
            Choice::Align(BottomDockLayout::RightAligned) => "Right",
            Choice::Align(BottomDockLayout::Contained) => "Center",
            Choice::Align(BottomDockLayout::Full) => "Full width",
            Choice::Terminal(TerminalDockPosition::Bottom) => "Under the code",
            Choice::Terminal(TerminalDockPosition::Right) => "Right of the code",
            // Not offered: the left side is the files and the team's activity.
            Choice::Terminal(TerminalDockPosition::Left) => "Left of the code",
            Choice::SideBySide => "Everything side by side",
            Choice::FullScreen => "Full screen",
            Choice::ZoomPane => "Zoom the current pane",
            Choice::Centered => "Centered layout",
        }
    }

    fn action(self) -> Option<Box<dyn Action>> {
        Some(match self {
            Choice::LeftDock => Box::new(ToggleLeftDock),
            Choice::RightDock => Box::new(ToggleRightDock),
            Choice::BottomDock => Box::new(ToggleBottomDock),
            Choice::FullScreen => Box::new(ToggleFullScreen),
            // Shown for its shortcut; the pane itself does the zooming.
            Choice::ZoomPane => Box::new(ToggleZoom),
            Choice::Centered => Box::new(ToggleCenteredLayout),
            Choice::StatusBar | Choice::Align(_) | Choice::Terminal(_) | Choice::SideBySide => {
                return None;
            }
        })
    }
}

pub struct CustomizeLayout {
    workspace: WeakEntity<Workspace>,
    focus_handle: FocusHandle,
    selected: usize,
}

impl EventEmitter<DismissEvent> for CustomizeLayout {}
impl ModalView for CustomizeLayout {}

impl Focusable for CustomizeLayout {
    fn focus_handle(&self, _cx: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl CustomizeLayout {
    pub fn new(workspace: WeakEntity<Workspace>, cx: &mut Context<Self>) -> Self {
        Self {
            workspace,
            focus_handle: cx.focus_handle(),
            selected: 0,
        }
    }

    /// Why a choice can't be used right now, if it can't.
    fn unavailable(&self, choice: Choice, cx: &App) -> Option<&'static str> {
        let workspace = self.workspace.upgrade()?;
        match choice {
            Choice::ZoomPane if workspace.read(cx).active_pane().read(cx).items_len() == 0 => {
                Some("Open a file first")
            }
            _ => None,
        }
    }

    fn is_on(&self, choice: Choice, window: &Window, cx: &App) -> bool {
        let Some(workspace) = self.workspace.upgrade() else {
            return false;
        };
        let workspace = workspace.read(cx);
        match choice {
            Choice::LeftDock => workspace.left_dock().read(cx).is_open(),
            Choice::RightDock => workspace.right_dock().read(cx).is_open(),
            Choice::BottomDock => workspace.bottom_dock().read(cx).is_open(),
            Choice::StatusBar => StatusBarSettings::get_global(cx).show,
            Choice::Align(layout) => WorkspaceSettings::get_global(cx).bottom_dock_layout == layout,
            Choice::Terminal(TerminalDockPosition::Right) => TerminalSettings::get_global(cx).dock == TerminalDockPosition::Right,
            Choice::Terminal(_) => TerminalSettings::get_global(cx).dock != TerminalDockPosition::Right,
            Choice::SideBySide => SideBySideLayout::is_on(cx),
            Choice::FullScreen => window.is_fullscreen() || window.is_simple_fullscreen(),
            Choice::ZoomPane => workspace.active_pane().read(cx).is_zoomed(),
            Choice::Centered => workspace.centered_layout,
        }
    }

    fn choose(&mut self, choice: Choice, window: &mut Window, cx: &mut Context<Self>) {
        let Some(workspace) = self.workspace.upgrade() else {
            return;
        };
        match choice {
            Choice::StatusBar => {
                let show = !StatusBarSettings::get_global(cx).show;
                let fs = workspace.read(cx).project().read(cx).fs().clone();
                update_settings_file(fs, cx, move |content, _| {
                    content.status_bar.get_or_insert_default().show = Some(show);
                });
            }
            Choice::Align(layout) => {
                workspace.update(cx, |workspace, cx| {
                    workspace.set_bottom_dock_layout(layout, window, cx)
                });
            }
            Choice::Terminal(side) => {
                // The terminal moves there with what is running in it.
                let fs = workspace.read(cx).project().read(cx).fs().clone();
                update_settings_file(fs, cx, move |content, _| {
                    content.terminal.get_or_insert_default().dock = Some(side);
                });
            }
            Choice::SideBySide => {
                // In a session: files, your AI chat, team activity, Track
                // and the team chat as columns. A file opens where the
                // activity was; showing the activity again takes the code's
                // place. Alone, the team's columns stay away.
                let on = !SideBySideLayout::is_on(cx);
                set_side_by_side(on, cx);
                let fs = workspace.read(cx).project().read(cx).fs().clone();
                update_settings_file(fs, cx, move |content, _| {
                    content.terminal.get_or_insert_default().dock =
                        Some(if on { TerminalDockPosition::Right } else { TerminalDockPosition::Bottom });
                });
                if on {
                    let chat = workspace.update(cx, |workspace, cx| {
                        let chat = workspace.panel::<blueprint_panel::BlueprintPanel>(cx);
                        let team = chat.filter(|chat| chat.read(cx).in_session());
                        let own_chat = workspace.left_dock().read(cx).role_is_visible(workspace::dock::PanelRole::SecondChat, cx);
                        workspace.open_panel::<project_panel::ProjectPanel>(window, cx);
                        if team.is_some() {
                            workspace.open_panel::<blueprint_panel::TeamActivityPanel>(window, cx);
                            workspace.open_panel::<blueprint_panel::BlueprintPanel>(window, cx);
                        }
                        // Five columns at most: with your AI chat open there
                        // is no room for the terminal.
                        if !own_chat {
                            workspace.open_panel::<terminal_view::terminal_panel::TerminalPanel>(window, cx);
                        }
                        team
                    });
                    if let Some(chat) = chat {
                        chat.update(cx, |chat, cx| chat.show_track(window, cx));
                    }
                }
            }
            Choice::ZoomPane => {
                let pane = workspace.read(cx).active_pane().clone();
                if pane.read(cx).items_len() > 0 {
                    pane.update(cx, |pane, cx| pane.toggle_zoom(&ToggleZoom, window, cx));
                }
            }
            other => {
                if let Some(action) = other.action() {
                    // Act on the workspace rather than on this menu, so panels
                    // open where they would from the keyboard.
                    let workspace_focus = workspace.read(cx).focus_handle(cx);
                    workspace_focus.dispatch_action(action.as_ref(), window, cx);
                }
            }
        }
        // The menu stays open so several changes can be made in a row.
        window.focus(&self.focus_handle, cx);
        cx.notify();
    }

    fn select_next(&mut self, _: &menu::SelectNext, _: &mut Window, cx: &mut Context<Self>) {
        self.selected = (self.selected + 1) % all_choices().count();
        cx.notify();
    }

    fn select_previous(
        &mut self,
        _: &menu::SelectPrevious,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let count = all_choices().count();
        self.selected = (self.selected + count - 1) % count;
        cx.notify();
    }

    fn confirm(&mut self, _: &menu::Confirm, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(choice) = all_choices().nth(self.selected) {
            self.choose(choice, window, cx);
        }
    }

    fn cancel(&mut self, _: &menu::Cancel, _: &mut Window, cx: &mut Context<Self>) {
        cx.emit(DismissEvent);
    }
}

impl Render for CustomizeLayout {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let mut index = 0;
        let mut list = v_flex().py_1();
        for (title, choices) in GROUPS {
            list = list.child(ListSubHeader::new(*title));
            for choice in choices.iter().copied() {
                let on = self.is_on(choice, window, cx);
                let unavailable = self.unavailable(choice, cx);
                let row = index;
                index += 1;
                let shortcut = choice
                    .action()
                    .and_then(|action| {
                        self.workspace.upgrade().map(|workspace| {
                            let focus = workspace.read(cx).focus_handle(cx);
                            KeyBinding::for_action_in(action.as_ref(), &focus, cx)
                        })
                    });
                list = list.child(
                    ListItem::new(("layout-choice", row))
                        .spacing(ListItemSpacing::Sparse)
                        .toggle_state(row == self.selected)
                        // Only what's on gets a check; the rest keep its space so labels line up.
                        .start_slot(if on {
                            Icon::new(IconName::Check)
                                .size(IconSize::Small)
                                .color(Color::Accent)
                                .into_any_element()
                        } else {
                            div().size(IconSize::Small.rems()).into_any_element()
                        })
                        .child(
                            h_flex()
                                .gap_2()
                                .child(Label::new(choice.label()).when(unavailable.is_some(), |label| label.color(Color::Disabled)))
                                .when_some(unavailable, |this, why| {
                                    this.child(Label::new(why).size(LabelSize::Small).color(Color::Muted))
                                }),
                        )
                        .end_slot::<KeyBinding>(shortcut)
                        .on_click(cx.listener(move |this, _, window, cx| {
                            this.selected = row;
                            this.choose(choice, window, cx);
                        })),
                );
            }
        }

        v_flex()
            .key_context("CustomizeLayout")
            .track_focus(&self.focus_handle)
            .on_action(cx.listener(Self::select_next))
            .on_action(cx.listener(Self::select_previous))
            .on_action(cx.listener(Self::confirm))
            .on_action(cx.listener(Self::cancel))
            .elevation_3(cx)
            .w(rems(24.))
            .overflow_hidden()
            .child(
                h_flex()
                    .px_3()
                    .pt_2()
                    .pb_1()
                    .border_b_1()
                    .border_color(cx.theme().colors().border_variant)
                    .child(Label::new("Customize layout").size(LabelSize::Small).color(Color::Muted)),
            )
            .child(list)
    }
}
