use crate::{
    NewFile, Open, OpenMode, PathList, RecentWorkspace, SerializedWorkspaceLocation,
    Workspace, WorkspaceSettings,
    item::{Item, ItemEvent},
    persistence::WorkspaceDb,
};
use git::Clone as GitClone;
use gpui::{
    Action, App, Context, Entity, EventEmitter, FocusHandle, Focusable, FontWeight, Hsla,
    InteractiveElement, ParentElement, Render, StatefulInteractiveElement, Styled, Task, TaskExt,
    Window, actions,
};
use gpui::WeakEntity;
use menu::{SelectNext, SelectPrevious};

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use settings::{DefaultOpenBehavior, Settings};
use ui::{Vector, VectorName, prelude::*};
use util::ResultExt;
use zed_actions::{Extensions, OpenKeymap, OpenSettings};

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

/// What the home screen already knows about how the next project should be
/// worked on.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HowToWork {
    /// The person hasn't said: the window that opens the project asks.
    Ask,
    /// They picked Solo on the home screen, so there's nothing left to ask.
    Solo,
}

/// Set when a project is being opened from the home screen, so the window
/// that opens it knows how the person wants to work there, or asks. It's
/// one-shot and goes stale after a few minutes, so a cancelled folder picker
/// doesn't change how some later, unrelated project opens.
struct HowToWorkRequest(std::time::Instant, HowToWork);

impl gpui::Global for HowToWorkRequest {}

const HOW_TO_WORK_REQUEST_LIFETIME: std::time::Duration = std::time::Duration::from_secs(5 * 60);

/// The next project opened asks Solo or I-mode.
pub fn ask_how_to_work_on_next_project(cx: &mut App) {
    cx.set_global(HowToWorkRequest(std::time::Instant::now(), HowToWork::Ask));
}

/// The next project opened is worked on Solo, without asking.
pub fn open_next_project_solo(cx: &mut App) {
    cx.set_global(HowToWorkRequest(std::time::Instant::now(), HowToWork::Solo));
}

/// What the home screen said about the project that just opened, if it said
/// anything recently. Reading it uses the request up.
pub fn take_how_to_work_request(cx: &mut App) -> Option<HowToWork> {
    if !cx.has_global::<HowToWorkRequest>() {
        return None;
    }
    let HowToWorkRequest(asked_at, how) = cx.remove_global::<HowToWorkRequest>();
    (asked_at.elapsed() < HOW_TO_WORK_REQUEST_LIFETIME).then_some(how)
}

/// This page's colours. They come from the theme, so the page follows light
/// and dark like the rest of the app.
#[derive(Clone, Copy)]
struct Palette {
    page: Hsla,
    card: Hsla,
    line: Hsla,
    text: Hsla,
    muted: Hsla,
    accent: Hsla,
}

impl Palette {
    fn of(cx: &App) -> Self {
        let colors = cx.theme().colors();
        Self {
            page: colors.editor_background,
            card: colors.surface_background,
            line: colors.border_variant,
            text: colors.text,
            muted: colors.text_muted,
            accent: colors.text_accent,
        }
    }
}

/// A large button in this page's own style: one solid colour with the label
/// in the middle. Tab reaches it, and Enter or Space presses it.
fn call_to_action(
    id: &'static str,
    label: &'static str,
    tab_index: usize,
    background: Hsla,
    foreground: Hsla,
    border: Hsla,
    focus_ring: Hsla,
) -> gpui::Stateful<gpui::Div> {
    h_flex()
        .id(id)
        .w_full()
        .h(rems(2.5))
        .justify_center()
        .rounded_lg()
        .border_1()
        .border_color(border)
        .bg(background)
        .text_color(foreground)
        .font_weight(FontWeight::MEDIUM)
        .cursor_pointer()
        .tab_index(tab_index as isize)
        .tab_stop(true)
        .hover(|style| style.opacity(0.88))
        .active(|style| style.opacity(0.76))
        .focus_visible(move |style| style.border_color(focus_ring))
        .child(label)
}

/// One short promise on a card, with a tick in front of it.
fn promise(text: &'static str, tick: Color) -> impl IntoElement {
    h_flex()
        .gap_2()
        .child(Icon::new(IconName::Check).size(IconSize::Small).color(tick))
        .child(Label::new(text).color(Color::Muted))
}

pub struct WelcomePage {
    workspace: WeakEntity<Workspace>,
    focus_handle: FocusHandle,
    recent_workspaces: Option<Vec<RecentWorkspace>>,
}

impl WelcomePage {
    pub fn new(
        workspace: WeakEntity<Workspace>,
        // Kept for callers: the page always offers recent projects now.
        _fallback_to_recent_projects: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let focus_handle = cx.focus_handle();
        cx.on_focus(&focus_handle, window, |_, _, cx| cx.notify())
            .detach();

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

        WelcomePage {
            workspace,
            focus_handle,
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
    fn render_mode_cards(&self, tab_index: usize, palette: Palette) -> impl IntoElement {
        let card = |highlighted: bool| {
            v_flex()
                .flex_1()
                .min_w(px(0.))
                .p_6()
                .gap_4()
                .rounded_xl()
                .border_1()
                .border_color(if highlighted { palette.accent.opacity(0.55) } else { palette.line })
                .bg(palette.card)
                .hover(move |style| style.border_color(palette.accent))
        };
        let badge = |icon: IconName, tint: Hsla, colour: Color| {
            h_flex()
                .size_10()
                .flex_none()
                .justify_center()
                .rounded_lg()
                .bg(tint.opacity(0.12))
                .child(Icon::new(icon).size(IconSize::Medium).color(colour))
        };
        let title = |text: &'static str| div().text_size(rems(1.375)).font_weight(FontWeight::MEDIUM).text_color(palette.text).child(text);
        let open_focus = self.focus_handle.clone();
        let start_focus = self.focus_handle.clone();
        let join_focus = self.focus_handle.clone();

        // Not `h_flex`: that centers its children, and the two cards should
        // be the same height.
        div()
            .flex()
            .w_full()
            .gap_4()
            .child(
                card(false)
                    .child(h_flex().gap_3().child(badge(IconName::Person, palette.muted, Color::Muted)).child(title("Solo")))
                    .child(Label::new("Just you and your AI.").color(Color::Muted))
                    .child(
                        v_flex()
                            .gap_1p5()
                            .child(promise("Works like the editor you already know", Color::Muted))
                            .child(promise("Your AI sits beside your code", Color::Muted))
                            .child(promise("Nothing is shared with anyone", Color::Muted)),
                    )
                    // Keeps the button at the bottom, level with the other card's.
                    .child(div().flex_1())
                    .child(
                        call_to_action("welcome-solo-open", "Open a project", tab_index, palette.text, palette.page, palette.text, palette.accent)
                            .on_click(move |_, window, cx| {
                                open_next_project_solo(cx);
                                open_focus.dispatch_action(&Open::DEFAULT, window, cx);
                            }),
                    ),
            )
            .child(
                card(true)
                    .child(h_flex().gap_3().child(badge(IconName::UserGroup, palette.accent, Color::Accent)).child(title("I-mode")))
                    .child(Label::new("You, your team and everyone's AI, in one live session.").color(Color::Muted))
                    .child(
                        v_flex()
                            .gap_1p5()
                            .child(promise("See who is working on what, as it happens", Color::Accent))
                            .child(promise("Every AI follows the same plan", Color::Accent))
                            .child(promise("Everyone's changes fit together on their own", Color::Accent)),
                    )
                    .child(div().flex_1())
                    .child(
                        call_to_action("welcome-start-session", "Start a team session", tab_index + 1, palette.accent, palette.page, palette.accent, palette.text)
                            .on_click(move |_, window, cx| {
                                start_focus.dispatch_action(&zed_actions::i_mode::NewSession, window, cx);
                            }),
                    )
                    .child(
                        call_to_action("welcome-join-session", "Join with an invite link", tab_index + 2, palette.card, palette.text, palette.line, palette.accent)
                            .on_click(move |_, window, cx| {
                                join_focus.dispatch_action(&zed_actions::i_mode::JoinSession, window, cx);
                            }),
                    ),
            )
    }

    /// The less common things, as one quiet row under the main choices.
    fn render_quiet_links(&self, tab_index: usize) -> impl IntoElement {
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
            .flex_wrap()
            .gap_3()
            .child(link("welcome-new-file", "New file", 0, NewFile.boxed_clone(), false))
            .child(link("welcome-clone", "Clone a repository", 1, GitClone.boxed_clone(), true))
            .child(link("welcome-extensions", "Extensions", 2, Extensions { category_filter: None, id: None }.boxed_clone(), false))
            .child(link("welcome-keys", "Keyboard shortcuts", 3, OpenKeymap.boxed_clone(), false))
            .child(link("welcome-settings", "Settings", 4, OpenSettings.boxed_clone(), false))
    }

    /// Recent projects, one click each. Opening one asks Solo or I-mode.
    fn render_recent_projects(&self, recent_projects: Vec<impl IntoElement>) -> impl IntoElement {
        v_flex()
            .w_full()
            .items_center()
            .gap_3()
            .child(Label::new("Pick up where you left off").color(Color::Muted))
            .child(h_flex().w_full().justify_center().flex_wrap().gap_2().children(recent_projects))
    }

    fn render_recent_project(
        &self,
        project_index: usize,
        tab_index: usize,
        location: &SerializedWorkspaceLocation,
        paths: &PathList,
        palette: Palette,
    ) -> impl IntoElement {
        let icon = match location {
            SerializedWorkspaceLocation::Local => IconName::Folder,
            SerializedWorkspaceLocation::Remote(_) => IconName::Server,
        };
        let focus_handle = self.focus_handle.clone();
        h_flex()
            .id(("welcome-recent", project_index))
            .h(rems(2.25))
            .px_3()
            .gap_2()
            .rounded_full()
            .border_1()
            .border_color(palette.line)
            .cursor_pointer()
            .tab_index(tab_index as isize)
            .tab_stop(true)
            .hover(move |style| style.border_color(palette.accent).bg(palette.card))
            .focus_visible(move |style| style.border_color(palette.accent))
            .child(Icon::new(icon).size(IconSize::Small).color(Color::Muted))
            .child(Label::new(project_name(paths)))
            .on_click(move |_, window, cx| {
                focus_handle.dispatch_action(&OpenRecentProject { index: project_index }, window, cx);
            })
    }
}

impl Render for WelcomePage {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let palette = Palette::of(cx);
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
                self.render_recent_project(index, recent_tab_start + index, &workspace.location, &workspace.identity_paths, palette)
            })
            .collect::<Vec<_>>();
        let links_tab_start = recent_tab_start + recent_projects.len();
        let headline = |text: &'static str, colour: Hsla| {
            div()
                .text_size(rems(2.75))
                .line_height(relative(1.1))
                .font_weight(FontWeight::MEDIUM)
                .text_color(colour)
                .child(text)
        };

        h_flex()
            .key_context("Welcome")
            .track_focus(&self.focus_handle(cx))
            .on_action(cx.listener(Self::select_previous))
            .on_action(cx.listener(Self::select_next))
            .on_action(cx.listener(Self::open_recent_project))
            .size_full()
            .bg(palette.page)
            .justify_center()
            .child(
                v_flex()
                    .id("welcome-content")
                    .px_8()
                    .py_10()
                    .max_w(rems(52.))
                    .size_full()
                    .gap_10()
                    .justify_center()
                    .overflow_y_scroll()
                    .child(
                        // The same opening as i-ide.dev.
                        v_flex()
                            .w_full()
                            .items_center()
                            .child(Vector::square(VectorName::ZedLogo, rems_from_px(56_f32)))
                            .child(div().mt_6().child(headline("Build together.", palette.text)))
                            .child(headline("Every AI in sync.", palette.muted))
                            .child(div().mt_5().child(Label::new("How do you want to work today?").size(LabelSize::Large).color(Color::Muted))),
                    )
                    .child(self.render_mode_cards(0, palette))
                    .when(!recent_projects.is_empty(), |this| this.child(self.render_recent_projects(recent_projects)))
                    .child(
                        v_flex()
                            .w_full()
                            .items_center()
                            .gap_2()
                            .child(Label::new("You can switch between Solo and I-mode at any time.").size(LabelSize::Small).color(Color::Muted))
                            .child(self.render_quiet_links(links_tab_start)),
                    ),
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
        "Home".into()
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

    #[gpui::test]
    fn the_home_screens_choice_is_used_once_and_the_latest_wins(cx: &mut gpui::TestAppContext) {
        cx.update(|cx| {
            assert_eq!(take_how_to_work_request(cx), None, "nothing was chosen yet");

            ask_how_to_work_on_next_project(cx);
            assert_eq!(take_how_to_work_request(cx), Some(HowToWork::Ask));
            assert_eq!(take_how_to_work_request(cx), None, "a request is used up by reading it");

            open_next_project_solo(cx);
            assert_eq!(take_how_to_work_request(cx), Some(HowToWork::Solo));

            open_next_project_solo(cx);
            ask_how_to_work_on_next_project(cx);
            assert_eq!(take_how_to_work_request(cx), Some(HowToWork::Ask), "the latest choice wins");

            cx.set_global(HowToWorkRequest(
                std::time::Instant::now() - HOW_TO_WORK_REQUEST_LIFETIME - std::time::Duration::from_secs(1),
                HowToWork::Solo,
            ));
            assert_eq!(take_how_to_work_request(cx), None, "an old request doesn't apply to a later project");
        });
    }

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
