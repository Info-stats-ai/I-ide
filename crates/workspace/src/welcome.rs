use crate::{
    NewFile, Open, OpenMode, PathList, RecentWorkspace, SerializedWorkspaceLocation,
    Workspace, WorkspaceSettings,
    item::{Item, ItemEvent},
    persistence::WorkspaceDb,
};
use git::Clone as GitClone;
use gpui::{
    Action, App, Context, Entity, EventEmitter, FocusHandle, Focusable, InteractiveElement,
    ParentElement, Render, Styled, Task, TaskExt, Window, actions,
};
use gpui::WeakEntity;
use menu::{SelectNext, SelectPrevious};

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use settings::{DefaultOpenBehavior, Settings};
use ui::{ButtonLike, Divider, DividerColor, KeyBinding, Vector, VectorName, prelude::*};
use util::ResultExt;
use zed_actions::{
    Extensions, OpenKeymap, OpenOnboarding, OpenSettings,
};

#[derive(PartialEq, Clone, Debug, Deserialize, Serialize, JsonSchema, Action)]
#[action(namespace = welcome)]
#[serde(transparent)]
pub struct OpenRecentProject {
    pub index: usize,
}

actions!(
    zed,
    [
        /// Show the Zed welcome screen
        ShowWelcome
    ]
);

/// Set when a project is being opened from the home screen, so the window
/// that opens it asks how the person wants to work there: Solo or I-mode.
/// It's one-shot and goes stale after a few minutes, so a cancelled folder
/// picker doesn't make some later, unrelated project ask.
struct HowToWorkRequest(std::time::Instant);

impl gpui::Global for HowToWorkRequest {}

const HOW_TO_WORK_REQUEST_LIFETIME: std::time::Duration = std::time::Duration::from_secs(5 * 60);

pub fn ask_how_to_work_on_next_project(cx: &mut App) {
    cx.set_global(HowToWorkRequest(std::time::Instant::now()));
}

/// Whether the project that just opened should ask Solo or I-mode. Asking
/// uses the request up.
pub fn take_how_to_work_request(cx: &mut App) -> bool {
    if !cx.has_global::<HowToWorkRequest>() {
        return false;
    }
    let asked_at = cx.remove_global::<HowToWorkRequest>().0;
    asked_at.elapsed() < HOW_TO_WORK_REQUEST_LIFETIME
}

#[derive(IntoElement)]
struct SectionHeader {
    title: SharedString,
}

impl SectionHeader {
    fn new(title: impl Into<SharedString>) -> Self {
        Self {
            title: title.into(),
        }
    }
}

impl RenderOnce for SectionHeader {
    fn render(self, _window: &mut Window, cx: &mut App) -> impl IntoElement {
        h_flex()
            .px_1()
            .mb_2()
            .gap_2()
            .child(
                Label::new(self.title.to_ascii_uppercase())
                    .buffer_font(cx)
                    .color(Color::Muted)
                    .size(LabelSize::XSmall),
            )
            .child(Divider::horizontal().color(DividerColor::BorderVariant))
    }
}

#[derive(IntoElement)]
struct SectionButton {
    label: SharedString,
    icon: IconName,
    action: Box<dyn Action>,
    tab_index: usize,
    focus_handle: FocusHandle,
}

impl SectionButton {
    fn new(
        label: impl Into<SharedString>,
        icon: IconName,
        action: &dyn Action,
        tab_index: usize,
        focus_handle: FocusHandle,
    ) -> Self {
        Self {
            label: label.into(),
            icon,
            action: action.boxed_clone(),
            tab_index,
            focus_handle,
        }
    }
}

impl RenderOnce for SectionButton {
    fn render(self, _window: &mut Window, cx: &mut App) -> impl IntoElement {
        let id = format!("onb-button-{}-{}", self.label, self.tab_index);
        let action_ref: &dyn Action = &*self.action;

        ButtonLike::new(id)
            .tab_index(self.tab_index as isize)
            .full_width()
            .size(ButtonSize::Medium)
            .child(
                h_flex()
                    .w_full()
                    .justify_between()
                    .child(
                        h_flex()
                            .gap_2()
                            .child(
                                Icon::new(self.icon)
                                    .color(Color::Muted)
                                    .size(IconSize::Small),
                            )
                            .child(Label::new(self.label)),
                    )
                    .child(
                        KeyBinding::for_action_in(action_ref, &self.focus_handle, cx)
                            .size(rems_from_px(12_f32)),
                    ),
            )
            .on_click(move |_, window, cx| {
                self.focus_handle.dispatch_action(&*self.action, window, cx)
            })
    }
}

/// How many links [`WelcomePage::render_quiet_links`] shows.
const QUIET_LINKS: usize = 5;

pub struct WelcomePage {
    workspace: WeakEntity<Workspace>,
    focus_handle: FocusHandle,
    fallback_to_recent_projects: bool,
    recent_workspaces: Option<Vec<RecentWorkspace>>,
}

impl WelcomePage {
    pub fn new(
        workspace: WeakEntity<Workspace>,
        fallback_to_recent_projects: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let focus_handle = cx.focus_handle();
        cx.on_focus(&focus_handle, window, |_, _, cx| cx.notify())
            .detach();

        if fallback_to_recent_projects {
            let fs = workspace
                .upgrade()
                .map(|ws| ws.read(cx).app_state().fs.clone());
            let db = WorkspaceDb::global(cx);
            cx.spawn_in(window, async move |this: WeakEntity<Self>, cx| {
                let Some(fs) = fs else { return };
                let workspaces = db
                    .recent_project_workspaces(fs.as_ref())
                    .await
                    .log_err()
                    .unwrap_or_default();

                this.update(cx, |this, cx| {
                    this.recent_workspaces = Some(workspaces);
                    cx.notify();
                })
                .ok();
            })
            .detach();
        }

        WelcomePage {
            workspace,
            focus_handle,
            fallback_to_recent_projects,
            recent_workspaces: None,
        }
    }

    fn select_next(&mut self, _: &SelectNext, window: &mut Window, cx: &mut Context<Self>) {
        window.focus_next(cx);
        cx.notify();
    }

    fn select_previous(&mut self, _: &SelectPrevious, window: &mut Window, cx: &mut Context<Self>) {
        window.focus_prev(cx);
        cx.notify();
    }

    fn open_recent_project(
        &mut self,
        action: &OpenRecentProject,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(recent_workspaces) = &self.recent_workspaces {
            if let Some(workspace) = recent_workspaces.get(action.index) {
                ask_how_to_work_on_next_project(cx);
                let is_local = matches!(workspace.location, SerializedWorkspaceLocation::Local);

                if is_local {
                    let paths = workspace.paths.paths().to_vec();
                    let open_mode = match WorkspaceSettings::get_global(cx).default_open_behavior {
                        DefaultOpenBehavior::ExistingWindow => OpenMode::Activate,
                        DefaultOpenBehavior::NewWindow => OpenMode::NewWindow,
                    };
                    self.workspace
                        .update(cx, |workspace, cx| {
                            workspace
                                .open_workspace_for_paths(open_mode, paths, window, cx)
                                .detach_and_log_err(cx);
                        })
                        .log_err();
                } else {
                    use zed_actions::OpenRecent;
                    window.dispatch_action(OpenRecent::default().boxed_clone(), cx);
                }
            }
        }
    }

    /// The two ways to work, side by side: Solo (a normal editor with your
    /// AI) and I-mode (a live session with your team and everyone's AI).
    fn render_mode_cards(&self, tab_index: usize, cx: &mut Context<Self>) -> impl IntoElement {
        let color = cx.theme().colors();
        let card = || v_flex().flex_1().min_w(gpui::px(0.)).p_2().gap_2().rounded_md().border_1().border_color(color.border_variant);
        let open_focus = self.focus_handle.clone();
        let start_focus = self.focus_handle.clone();
        let join_focus = self.focus_handle.clone();
        v_flex()
            .w_full()
            .child(SectionHeader::new("How do you want to work?"))
            .child(
                h_flex()
                    .w_full()
                    .gap_2()
                    .items_start()
                    .child(
                        card()
                            .child(
                                h_flex()
                                    .gap_1p5()
                                    .child(Icon::new(IconName::Person).color(Color::Muted).size(IconSize::Small))
                                    .child(Label::new("Solo")),
                            )
                            .child(
                                Label::new("Just you and your AI. Works like the code editor you already know. Nothing is shared.")
                                    .size(LabelSize::Small)
                                    .color(Color::Muted),
                            )
                            .child(
                                Button::new("welcome-solo-open", "Open a project")
                                    .full_width()
                                    .tab_index(tab_index as isize)
                                    .style(ButtonStyle::Outlined)
                                    .on_click(move |_, window, cx| {
                                        ask_how_to_work_on_next_project(cx);
                                        open_focus.dispatch_action(&Open::DEFAULT, window, cx);
                                    }),
                            ),
                    )
                    .child(
                        card()
                            .child(
                                h_flex()
                                    .gap_1p5()
                                    .child(Icon::new(IconName::UserGroup).color(Color::Accent).size(IconSize::Small))
                                    .child(Label::new("I-mode")),
                            )
                            .child(
                                Label::new("You, your team and everyone's AI in one live session. Code, chat and AI work stay in step.")
                                    .size(LabelSize::Small)
                                    .color(Color::Muted),
                            )
                            .child(
                                Button::new("welcome-start-session", "Start a team session")
                                    .full_width()
                                    .tab_index(tab_index as isize + 1)
                                    .style(ButtonStyle::Filled)
                                    .on_click(move |_, window, cx| {
                                        start_focus.dispatch_action(&zed_actions::i_mode::NewSession, window, cx);
                                    }),
                            )
                            .child(
                                Button::new("welcome-join-session", "Join with an invite link")
                                    .full_width()
                                    .tab_index(tab_index as isize + 2)
                                    .style(ButtonStyle::Outlined)
                                    .on_click(move |_, window, cx| {
                                        join_focus.dispatch_action(&zed_actions::i_mode::JoinSession, window, cx);
                                    }),
                            ),
                    ),
            )
    }

    /// The less common things, as one quiet row under the main choices.
    fn render_quiet_links(&self, tab_index: usize, cx: &mut Context<Self>) -> impl IntoElement {
        let link = |id: &'static str, label: &'static str, offset: usize, action: Box<dyn Action>, opens_project: bool| {
            let focus = self.focus_handle.clone();
            Button::new(id, label)
                .label_size(LabelSize::Small)
                .color(Color::Muted)
                .tab_index((tab_index + offset) as isize)
                .on_click(move |_, window, cx| {
                    if opens_project {
                        ask_how_to_work_on_next_project(cx);
                    }
                    focus.dispatch_action(&*action, window, cx)
                })
        };
        h_flex()
            .w_full()
            .justify_center()
            .gap_3()
            .pt_2()
            .border_t_1()
            .border_color(cx.theme().colors().border_variant)
            .child(link("welcome-new-file", "New file", 0, NewFile.boxed_clone(), false))
            .child(link("welcome-clone", "Clone a repository", 1, GitClone.boxed_clone(), true))
            .child(link("welcome-extensions", "Extensions", 2, Extensions { category_filter: None, id: None }.boxed_clone(), false))
            .child(link("welcome-keys", "Keyboard shortcuts", 3, OpenKeymap.boxed_clone(), false))
            .child(link("welcome-settings", "Settings", 4, OpenSettings.boxed_clone(), false))
    }

    fn render_recent_project_section(
        &self,
        recent_projects: Vec<impl IntoElement>,
    ) -> impl IntoElement {
        v_flex()
            .w_full()
            .child(SectionHeader::new("Pick up where you left off"))
            .children(recent_projects)
    }

    fn render_recent_project(
        &self,
        project_index: usize,
        tab_index: usize,
        location: &SerializedWorkspaceLocation,
        paths: &PathList,
    ) -> impl IntoElement {
        let name = project_name(paths);

        let (icon, title) = match location {
            SerializedWorkspaceLocation::Local => (IconName::Folder, name),
            SerializedWorkspaceLocation::Remote(_) => (IconName::Server, name),
        };

        SectionButton::new(
            title,
            icon,
            &OpenRecentProject {
                index: project_index,
            },
            tab_index,
            self.focus_handle.clone(),
        )
    }
}

impl Render for WelcomePage {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        // Tab order: the three buttons on the two cards, recent projects,
        // then the quiet links.
        let recent_tab_start = 3;
        let recent_projects = self
            .recent_workspaces
            .as_ref()
            .into_iter()
            .flatten()
            .take(5)
            .enumerate()
            .map(|(index, workspace)| {
                self.render_recent_project(index, recent_tab_start + index, &workspace.location, &workspace.identity_paths)
            })
            .collect::<Vec<_>>();
        let links_tab_start = recent_tab_start + recent_projects.len();
        let showing_recent_projects = self.fallback_to_recent_projects && !recent_projects.is_empty();

        h_flex()
            .key_context("Welcome")
            .track_focus(&self.focus_handle(cx))
            .on_action(cx.listener(Self::select_previous))
            .on_action(cx.listener(Self::select_next))
            .on_action(cx.listener(Self::open_recent_project))
            .size_full()
            .bg(cx.theme().colors().editor_background)
            .justify_center()
            .child(
                v_flex()
                    .id("welcome-content")
                    .p_8()
                    .max_w_128()
                    .size_full()
                    .gap_6()
                    .justify_center()
                    .overflow_y_scroll()
                    .child(
                        // The same opening as i-ide.dev: one line of what it
                        // is, one of who it's for.
                        v_flex()
                            .w_full()
                            .items_center()
                            .gap_1()
                            .mb_2()
                            .child(Vector::square(VectorName::ZedLogo, rems_from_px(52_f32)))
                            .child(div().mt_3().child(Headline::new("Build together.").size(HeadlineSize::XLarge)))
                            .child(Label::new("You, your team and your AI, working in one place.").color(Color::Muted)),
                    )
                    .child(self.render_mode_cards(0, cx))
                    .when(showing_recent_projects, |this| this.child(self.render_recent_project_section(recent_projects)))
                    .child(self.render_quiet_links(links_tab_start, cx))
                    .when(!self.fallback_to_recent_projects, |this| {
                        this.child(
                            v_flex().gap_4().child(Divider::horizontal()).child(
                                Button::new("welcome-exit", "Return to Onboarding")
                                    .tab_index((links_tab_start + QUIET_LINKS) as isize)
                                    .full_width()
                                    .label_size(LabelSize::XSmall)
                                    .on_click(|_, window, cx| {
                                        window.dispatch_action(OpenOnboarding.boxed_clone(), cx);
                                    }),
                            ),
                        )
                    }),
            )
    }
}

impl EventEmitter<ItemEvent> for WelcomePage {}

impl Focusable for WelcomePage {
    fn focus_handle(&self, _: &App) -> gpui::FocusHandle {
        self.focus_handle.clone()
    }
}

impl Item for WelcomePage {
    type Event = ItemEvent;

    fn tab_content_text(&self, _detail: usize, _cx: &App) -> SharedString {
        "Welcome".into()
    }

    fn telemetry_event_text(&self) -> Option<&'static str> {
        Some("New Welcome Page Opened")
    }

    fn show_toolbar(&self) -> bool {
        false
    }

    fn to_item_events(event: &Self::Event, f: &mut dyn FnMut(crate::item::ItemEvent)) {
        f(*event)
    }
}

impl crate::SerializableItem for WelcomePage {
    fn serialized_item_kind() -> &'static str {
        "WelcomePage"
    }

    fn cleanup(
        workspace_id: crate::WorkspaceId,
        alive_items: Vec<crate::ItemId>,
        _window: &mut Window,
        cx: &mut App,
    ) -> Task<gpui::Result<()>> {
        crate::delete_unloaded_items(
            alive_items,
            workspace_id,
            "welcome_pages",
            &persistence::WelcomePagesDb::global(cx),
            cx,
        )
    }

    fn deserialize(
        _project: Entity<project::Project>,
        workspace: gpui::WeakEntity<Workspace>,
        workspace_id: crate::WorkspaceId,
        item_id: crate::ItemId,
        window: &mut Window,
        cx: &mut App,
    ) -> Task<gpui::Result<Entity<Self>>> {
        if persistence::WelcomePagesDb::global(cx)
            .get_welcome_page(item_id, workspace_id)
            .ok()
            .is_some_and(|is_open| is_open)
        {
            Task::ready(Ok(
                cx.new(|cx| WelcomePage::new(workspace, false, window, cx))
            ))
        } else {
            Task::ready(Err(anyhow::anyhow!("No welcome page to deserialize")))
        }
    }

    fn serialize(
        &mut self,
        workspace: &mut Workspace,
        item_id: crate::ItemId,
        _closing: bool,
        cx: &mut Context<Self>,
    ) -> Option<Task<gpui::Result<()>>> {
        let workspace_id = workspace.database_id()?;
        let db = persistence::WelcomePagesDb::global(cx);
        Some(cx.background_spawn(
            async move { db.save_welcome_page(item_id, workspace_id, true).await },
        ))
    }

    fn should_serialize(&self, event: &Self::Event) -> bool {
        event == &ItemEvent::UpdateTab
    }
}

mod persistence {
    use crate::WorkspaceDb;
    use db::{
        query,
        sqlez::{domain::Domain, thread_safe_connection::ThreadSafeConnection},
        sqlez_macros::sql,
    };

    pub struct WelcomePagesDb(ThreadSafeConnection);

    impl Domain for WelcomePagesDb {
        const NAME: &str = stringify!(WelcomePagesDb);

        const MIGRATIONS: &[&str] = (&[sql!(
                    CREATE TABLE welcome_pages (
                        workspace_id INTEGER,
                        item_id INTEGER UNIQUE,
                        is_open INTEGER DEFAULT FALSE,

                        PRIMARY KEY(workspace_id, item_id),
                        FOREIGN KEY(workspace_id) REFERENCES workspaces(workspace_id)
                        ON DELETE CASCADE
                    ) STRICT;
        )]);
    }

    db::static_connection!(WelcomePagesDb, [WorkspaceDb]);

    impl WelcomePagesDb {
        query! {
            pub async fn save_welcome_page(
                item_id: crate::ItemId,
                workspace_id: crate::WorkspaceId,
                is_open: bool
            ) -> Result<()> {
                INSERT OR REPLACE INTO welcome_pages(item_id, workspace_id, is_open)
                VALUES (?, ?, ?)
            }
        }

        query! {
            pub fn get_welcome_page(
                item_id: crate::ItemId,
                workspace_id: crate::WorkspaceId
            ) -> Result<bool> {
                SELECT is_open
                FROM welcome_pages
                WHERE item_id = ? AND workspace_id = ?
            }
        }
    }
}

fn project_name(paths: &PathList) -> String {
    let joined = paths
        .paths()
        .iter()
        .filter_map(|p| p.file_name().map(|n| n.to_string_lossy().to_string()))
        .collect::<Vec<_>>()
        .join(", ");
    if joined.is_empty() {
        "Untitled".to_string()
    } else {
        joined
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_project_name_empty() {
        let paths = PathList::new::<&str>(&[]);
        assert_eq!(project_name(&paths), "Untitled");
    }

    #[test]
    fn test_project_name_single() {
        let paths = PathList::new(&["/home/user/my-project"]);
        assert_eq!(project_name(&paths), "my-project");
    }

    #[test]
    fn test_project_name_multiple() {
        // PathList sorts lexicographically, so filenames appear in alpha order
        let paths = PathList::new(&["/home/user/zed", "/home/user/api"]);
        assert_eq!(project_name(&paths), "api, zed");
    }

    #[test]
    fn test_project_name_root_path_filtered() {
        // A bare root "/" has no file_name(), falls back to "Untitled"
        let paths = PathList::new(&["/"]);
        assert_eq!(project_name(&paths), "Untitled");
    }
}
