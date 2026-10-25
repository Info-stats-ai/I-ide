mod crdt_wire;

use std::collections::HashMap;
use std::sync::Arc;

use anyhow::Context as _;
use async_tungstenite::tungstenite::{Message, client::IntoClientRequest};
use clock::ReplicaId;
use crdt_wire::{WireOperation, edits_for_diff};
use editor::Editor;
use futures::{StreamExt, channel::mpsc};
use gpui::{
    App, AppContext as _, AsyncWindowContext, Context, Entity, EventEmitter, FocusHandle,
    Focusable, IntoElement, Render, SharedString, Subscription, Task, WeakEntity, Window, actions,
    div,
};
use gpui_tokio::Tokio;
use menu::Confirm;
use serde::{Deserialize, Serialize};
use settings::Settings as _;
use tokio::net::TcpStream;
use ui::{Color, CopyButton, Icon, IconName, Label, LabelCommon, h_flex, prelude::*, v_flex};
use url::Url;
use util::ResultExt;
use uuid::Uuid;
use workspace::{
    Workspace,
    dock::{DockPosition, Panel, PanelEvent},
};

const BLUEPRINT_MAX_HEIGHT: gpui::Pixels = gpui::px(200.);
const BLUEPRINT_LOGIN_WIDTH: gpui::Pixels = gpui::px(260.);

// Mirrors the shared reference doc to a real file in the project instead of
// keeping it only in panel state, so it shows up in the file tree and future
// edits to it flow through the same BufferJoin/BufferOp merge path every
// other collaboratively-edited file already uses.
const REFERENCE_FILE_RELATIVE_PATH: &str = ".i-ide/reference.md";

actions!(blueprint_panel, [ToggleFocus, ToggleCollabMode]);

const BLUEPRINT_PANEL_KEY: &str = "BlueprintPanel";
const BLUEPRINT_WS_BASE_URL: &str = "wss://blueprintserver-production.up.railway.app/ws";
const BLUEPRINT_HTTP_BASE_URL: &str = "https://blueprintserver-production.up.railway.app";

// TEMPORARY: lets local/dev runs point at a non-Railway server without
// touching the Railway default other builds rely on.
fn blueprint_ws_base_url() -> String {
    std::env::var("BLUEPRINT_SERVER_URL").unwrap_or_else(|_| BLUEPRINT_WS_BASE_URL.to_string())
}

// TEMPORARY: same override pattern as blueprint_ws_base_url, for the HTTP
// auth/session endpoints.
fn blueprint_http_base_url() -> String {
    std::env::var("BLUEPRINT_HTTP_URL").unwrap_or_else(|_| BLUEPRINT_HTTP_BASE_URL.to_string())
}

/// Whether "I" currently runs single-user (collaboration dormant) or
/// multi-user (login, peers, shared blueprint).
#[derive(Copy, Clone, Debug, settings::RegisterSetting)]
pub struct CollabModeSetting(pub settings::CollabMode);

impl settings::Settings for CollabModeSetting {
    fn from_settings(content: &settings::SettingsContent) -> Self {
        Self(content.collab_mode.unwrap_or_default())
    }
}

impl CollabModeSetting {
    pub fn is_multi_user(cx: &App) -> bool {
        matches!(Self::get_global(cx).0, settings::CollabMode::Multi)
    }
}

struct CollabModeToggled;

pub fn init(cx: &mut App) {
    cx.observe_new(|workspace: &mut Workspace, _, _| {
        workspace.register_action(|workspace, _: &ToggleFocus, window, cx| {
            workspace.toggle_panel_focus::<BlueprintPanel>(window, cx);
        });
        workspace.register_action(|workspace, _: &ToggleCollabMode, _window, cx| {
            let fs = workspace.app_state().fs.clone();
            let currently_multi_user = CollabModeSetting::is_multi_user(cx);
            settings::update_settings_file(fs, cx, move |settings, _| {
                settings.collab_mode = Some(if currently_multi_user {
                    settings::CollabMode::Single
                } else {
                    settings::CollabMode::Multi
                });
            });
            let message = if currently_multi_user {
                "Switched to single-user mode. Restart \"I\" to apply."
            } else {
                "Switched to multi-user mode. Restart \"I\" to apply."
            };
            workspace.show_toast(
                workspace::Toast::new(
                    workspace::notifications::NotificationId::unique::<CollabModeToggled>(),
                    message,
                ),
                cx,
            );
        });
    })
    .detach();
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
enum BlueprintMessage {
    FileOpen { sender: String, path: String },
    Chat { sender: String, text: String },
    FileSave { path: String, content: String },
    // Requests a CRDT replica id and the current merged text for `path`, so
    // future syncs can send real merge operations instead of overwriting
    // the whole file. See `BlueprintPanel::join_collab_buffer`.
    BufferJoin { path: String },
    // A locally-generated edit operation to merge into the shared buffer.
    BufferOp { path: String, op: WireOperation },
}

/// Mirrors `blueprint-server`'s `ws::SessionMetrics` — the running totals
/// behind the "conflicts avoided" overlay (Phase 6). Field names must match
/// the server's exactly; it derives plain `Serialize` with no rename rule.
#[derive(Debug, Clone, Default, Deserialize)]
pub struct SessionMetrics {
    pub merges_applied: u64,
    pub divergences_caught: u64,
    pub lane_warnings: u64,
    pub llm_calls: u64,
    pub estimated_cost_usd: f64,
}

/// Server-originated messages the client never sends itself, so they aren't
/// part of `BlueprintMessage`. `Snapshot` only names the fields this panel
/// cares about; serde ignores the rest (contracts/intents/files — files
/// stay server-side truth and are never used to silently overwrite an
/// already-open editor buffer on reconnect).
#[derive(Debug, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
enum ServerNotice {
    BlueprintUpdate {
        content: String,
    },
    Snapshot {
        #[serde(default)]
        blueprint: String,
        #[serde(default)]
        peers: Vec<String>,
        // Phase 7 resume: the chat log and presence as they stood right
        // before this connection, so a reconnecting client doesn't start
        // from a blank feed/chat/presence list.
        #[serde(default)]
        chat_history: Vec<ChatHistoryEntry>,
        // A short deterministic digest of what happened while this user was
        // disconnected (see `ws::Hub::catch_up_digest` server-side) — absent
        // (or `None`) on a first-ever join, since there's nothing to catch
        // up on.
        #[serde(default)]
        catch_up: Option<String>,
        #[serde(default)]
        presence: HashMap<String, String>,
        #[serde(default)]
        metrics: SessionMetrics,
    },
    PeerJoined {
        user_id: String,
    },
    PeerLeft {
        user_id: String,
    },
    // Reply to a `BufferJoin` request: the replica id this client should
    // merge under, and the buffer's current text to seed a local copy from.
    BufferJoined {
        path: String,
        replica_id: u16,
        text: String,
    },
    // A peer's merge operation, relayed to everyone in the session
    // (including the sender, who skips re-applying its own echo).
    BufferOp {
        path: String,
        sender: String,
        op: WireOperation,
    },
    // Phase 6's live "conflicts avoided" counters, pushed on every change.
    MetricsUpdate {
        metrics: SessionMetrics,
    },
    // Phase 6's work-lane advisory: `editor` just saved `path`, which the
    // blueprint's "## Work Split" section assigns to `owner` instead.
    LaneWarning {
        path: String,
        editor: String,
        owner: String,
    },
}

#[derive(Debug, Clone, Deserialize)]
struct ChatHistoryEntry {
    sender: String,
    text: String,
}

/// The sender id the server uses for AI agent chat replies.
const AGENT_SENDER_ID: &str = "agent";

#[derive(Clone, Copy, PartialEq, Eq)]
enum ConnectionState {
    Disconnected,
    Connecting,
    Connected,
}

#[derive(Clone)]
enum AuthState {
    LoggedOut,
    LoggingIn,
    Registering,
    LoggedIn { token: String, user_id: String },
}

enum FeedOrigin {
    System,
    Incoming,
}

struct FeedEntry {
    origin: FeedOrigin,
    text: SharedString,
}

struct ChatEntry {
    sender: String,
    text: SharedString,
}

pub struct BlueprintPanel {
    focus_handle: FocusHandle,
    workspace: WeakEntity<Workspace>,
    agent_id: String,
    auth: AuthState,
    auth_error: Option<SharedString>,
    email_editor: Entity<Editor>,
    password_editor: Entity<Editor>,
    join_session_editor: Entity<Editor>,
    chat_input_editor: Entity<Editor>,
    feed: Vec<FeedEntry>,
    chat_messages: Vec<ChatEntry>,
    blueprint: SharedString,
    connection: ConnectionState,
    current_session_id: Option<SharedString>,
    outgoing: Option<mpsc::UnboundedSender<String>>,
    connection_task: Option<Task<()>>,
    auth_task: Option<Task<()>>,
    session_task: Option<Task<()>>,
    last_broadcast_path: Option<String>,
    // This connection's CRDT identity, assigned by the server on the first
    // `BufferJoin` response and stable for the rest of the session.
    collab_replica_id: Option<ReplicaId>,
    // Per-path local mirror of the shared CRDT buffer. A path with no entry
    // here hasn't been joined yet, so `sync_active_file` falls back to a
    // plain whole-file save for it rather than blocking on the round trip.
    collab_buffers: HashMap<String, text::Buffer>,
    // Phase 4 presence: user_id -> the path they last opened, for the
    // "who's working on what" list.
    presence: HashMap<String, String>,
    // Phase 6's live "conflicts avoided" counters.
    metrics: SessionMetrics,
    _workspace_subscription: Subscription,
}

impl BlueprintPanel {
    pub async fn load(
        workspace: WeakEntity<Workspace>,
        mut cx: AsyncWindowContext,
    ) -> anyhow::Result<Entity<Self>> {
        workspace.update_in(&mut cx, |workspace, window, cx| {
            Self::new(workspace, window, cx)
        })
    }

    fn new(
        _workspace: &mut Workspace,
        window: &mut Window,
        cx: &mut Context<Workspace>,
    ) -> Entity<Self> {
        let workspace_entity = cx.entity();
        cx.new(|cx| {
            let focus_handle = cx.focus_handle();

            let email_editor = cx.new(|cx| {
                let mut editor = Editor::single_line(window, cx);
                editor.set_placeholder_text("Email…", window, cx);
                editor
            });

            let password_editor = cx.new(|cx| {
                let mut editor = Editor::single_line(window, cx);
                editor.set_placeholder_text("Password…", window, cx);
                editor.set_masked(true, cx);
                editor
            });

            let join_session_editor = cx.new(|cx| {
                let mut editor = Editor::single_line(window, cx);
                editor.set_placeholder_text("Session ID…", window, cx);
                editor
            });

            let chat_input_editor = cx.new(|cx| {
                let mut editor = Editor::single_line(window, cx);
                editor.set_placeholder_text("Message the team…", window, cx);
                editor
            });

            let workspace_subscription = cx.subscribe_in(
                &workspace_entity,
                window,
                |panel: &mut Self, workspace, event, _window, cx| {
                    if let workspace::Event::ActiveItemChanged = event {
                        let project_path = workspace
                            .read(cx)
                            .active_item(cx)
                            .and_then(|item| item.project_path(cx));
                        if let Some(project_path) = project_path {
                            let path = project_path.path.as_unix_str().to_string();
                            // Some workspace actions fire ActiveItemChanged more than
                            // once for what is logically a single focus change; skip
                            // re-broadcasting the same path back to back.
                            if panel.last_broadcast_path.as_deref() != Some(path.as_str()) {
                                panel.last_broadcast_path = Some(path.clone());
                                panel.broadcast_file_open(path, cx);
                            }
                        }
                    }
                },
            );

            Self {
                focus_handle,
                workspace: workspace_entity.downgrade(),
                agent_id: Uuid::new_v4().to_string(),
                auth: AuthState::LoggedOut,
                auth_error: None,
                email_editor,
                password_editor,
                join_session_editor,
                chat_input_editor,
                feed: Vec::new(),
                chat_messages: Vec::new(),
                blueprint: "".into(),
                connection: ConnectionState::Disconnected,
                current_session_id: None,
                outgoing: None,
                connection_task: None,
                auth_task: None,
                session_task: None,
                last_broadcast_path: None,
                collab_replica_id: None,
                collab_buffers: HashMap::new(),
                presence: HashMap::new(),
                metrics: SessionMetrics::default(),
                _workspace_subscription: workspace_subscription,
            }
        })
    }

    fn push_feed_entry(&mut self, origin: FeedOrigin, text: SharedString, cx: &mut Context<Self>) {
        self.feed.push(FeedEntry { origin, text });
        cx.notify();
    }

    fn push_system_message(&mut self, text: SharedString, cx: &mut Context<Self>) {
        self.push_feed_entry(FeedOrigin::System, text, cx);
    }

    fn push_chat_entry(&mut self, sender: String, text: SharedString, cx: &mut Context<Self>) {
        self.chat_messages.push(ChatEntry { sender, text });
        cx.notify();
    }

    fn login(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.auth_task.is_some() {
            return;
        }
        let email = self.email_editor.read(cx).text(cx).trim().to_string();
        let password = self.password_editor.read(cx).text(cx);
        if email.is_empty() || password.is_empty() {
            self.auth_error = Some("Enter an email and password to log in.".into());
            cx.notify();
            return;
        }

        self.auth = AuthState::LoggingIn;
        self.auth_error = None;
        cx.notify();

        let task = cx.spawn_in(window, async move |this, cx| {
            let result = request_token(cx, "/auth/login", email, password).await;
            this.update_in(cx, |panel, window, cx| {
                panel.auth_task = None;
                match result {
                    Ok(AuthResult { token, user_id }) => {
                        panel.auth = AuthState::LoggedIn { token, user_id };
                        panel
                            .password_editor
                            .update(cx, |editor, cx| editor.clear(window, cx));
                        panel.push_system_message("Logged in.".into(), cx);
                    }
                    Err(error) => {
                        panel.auth = AuthState::LoggedOut;
                        panel.auth_error = Some(format!("Login failed: {error}").into());
                        cx.notify();
                    }
                }
            })
            .log_err();
        });
        self.auth_task = Some(task);
    }

    fn register(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.auth_task.is_some() {
            return;
        }
        let email = self.email_editor.read(cx).text(cx).trim().to_string();
        let password = self.password_editor.read(cx).text(cx);
        if email.is_empty() || password.is_empty() {
            self.auth_error = Some("Enter an email and password to register.".into());
            cx.notify();
            return;
        }

        self.auth = AuthState::Registering;
        self.auth_error = None;
        cx.notify();

        let task = cx.spawn_in(window, async move |this, cx| {
            let result = request_token(cx, "/auth/register", email, password).await;
            this.update_in(cx, |panel, window, cx| {
                panel.auth_task = None;
                match result {
                    Ok(AuthResult { token, user_id }) => {
                        panel.auth = AuthState::LoggedIn { token, user_id };
                        panel
                            .password_editor
                            .update(cx, |editor, cx| editor.clear(window, cx));
                        panel.push_system_message("Registered and logged in.".into(), cx);
                    }
                    Err(error) => {
                        panel.auth = AuthState::LoggedOut;
                        panel.auth_error = Some(format!("Registration failed: {error}").into());
                        cx.notify();
                    }
                }
            })
            .log_err();
        });
        self.auth_task = Some(task);
    }

    /// Phase 8 desktop-loopback OAuth: opens the user's real browser to
    /// blueprint-server's `/auth/{provider}` and waits on a local one-shot
    /// listener for the resulting redirect (see `authenticate_with_browser`).
    fn login_with_provider(&mut self, provider: &'static str, window: &mut Window, cx: &mut Context<Self>) {
        if self.auth_task.is_some() {
            return;
        }
        self.auth = AuthState::LoggingIn;
        self.auth_error = None;
        cx.notify();

        let task = cx.spawn_in(window, async move |this, cx| {
            let result = authenticate_with_browser(cx, provider).await;
            this.update_in(cx, |panel, _window, cx| {
                panel.auth_task = None;
                match result {
                    Ok(AuthResult { token, user_id }) => {
                        panel.auth = AuthState::LoggedIn { token, user_id };
                        panel.push_system_message("Logged in.".into(), cx);
                    }
                    Err(error) => {
                        panel.auth = AuthState::LoggedOut;
                        panel.auth_error = Some(format!("Sign-in failed: {error}").into());
                        cx.notify();
                    }
                }
            })
            .log_err();
        });
        self.auth_task = Some(task);
    }

    fn log_out(&mut self, cx: &mut Context<Self>) {
        if self.connection != ConnectionState::Disconnected {
            self.disconnect(cx);
        }
        self.auth = AuthState::LoggedOut;
        self.auth_error = None;
        self.push_system_message("Logged out.".into(), cx);
    }

    fn disconnect(&mut self, cx: &mut Context<Self>) {
        self.connection_task.take();
        self.outgoing.take();
        self.connection = ConnectionState::Disconnected;
        self.current_session_id = None;
        // A reconnect re-joins fresh: the server keeps this user's replica id
        // stable, but the local buffers need re-seeding from whatever the
        // server's merged text is by then, not whatever we had before we
        // dropped off.
        self.collab_replica_id = None;
        self.collab_buffers.clear();
        self.presence.clear();
        self.metrics = SessionMetrics::default();
        self.push_system_message("Disconnected.".into(), cx);
    }

    fn create_session(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.session_task.is_some() || self.connection != ConnectionState::Disconnected {
            return;
        }
        let AuthState::LoggedIn { token, .. } = self.auth.clone() else {
            self.push_system_message("Log in before creating a session.".into(), cx);
            return;
        };

        self.push_system_message("Creating session…".into(), cx);

        let task = cx.spawn_in(window, async move |this, cx| {
            let result = create_and_join_session(&this, cx, token.clone()).await;
            match result {
                Ok(session_id) => {
                    this.update_in(cx, |panel, window, cx| {
                        panel.session_task = None;
                        panel.current_session_id = Some(session_id.clone().into());
                        panel.push_system_message(
                            format!("Joined session {session_id}.").into(),
                            cx,
                        );
                        panel.open_websocket(session_id, token, window, cx);
                    })
                    .log_err();
                }
                Err(error) => {
                    this.update_in(cx, |panel, _window, cx| {
                        panel.session_task = None;
                        panel.push_system_message(
                            format!("Failed to create session: {error}").into(),
                            cx,
                        );
                    })
                    .log_err();
                }
            }
        });
        self.session_task = Some(task);
    }

    fn join_session(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.session_task.is_some() || self.connection != ConnectionState::Disconnected {
            return;
        }
        let AuthState::LoggedIn { token, .. } = self.auth.clone() else {
            self.push_system_message("Log in before joining a session.".into(), cx);
            return;
        };
        let session_id = self
            .join_session_editor
            .read(cx)
            .text(cx)
            .trim()
            .to_string();
        if session_id.is_empty() {
            self.push_system_message("Enter a session ID to join.".into(), cx);
            return;
        }

        self.push_system_message(format!("Joining session {session_id}…").into(), cx);

        let task = cx.spawn_in(window, async move |this, cx| {
            let result = join_session_request(cx, token.clone(), &session_id).await;
            match result {
                Ok(()) => {
                    this.update_in(cx, |panel, window, cx| {
                        panel.session_task = None;
                        panel.current_session_id = Some(session_id.clone().into());
                        panel.push_system_message(
                            format!("Joined session {session_id}.").into(),
                            cx,
                        );
                        panel.open_websocket(session_id, token, window, cx);
                    })
                    .log_err();
                }
                Err(error) => {
                    this.update_in(cx, |panel, _window, cx| {
                        panel.session_task = None;
                        panel.push_system_message(
                            format!("Failed to join session: {error}").into(),
                            cx,
                        );
                    })
                    .log_err();
                }
            }
        });
        self.session_task = Some(task);
    }

    fn open_websocket(
        &mut self,
        session_id: String,
        token: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.connection != ConnectionState::Disconnected {
            return;
        }

        self.connection = ConnectionState::Connecting;
        self.push_system_message(format!("Connecting to session {session_id}…").into(), cx);

        let agent_id = self.agent_id.clone();
        let task = cx.spawn_in(window, async move |this, cx| {
            // The outgoing channel is created here, inside the task, rather than
            // in `open_websocket` before spawning it. That way `self.outgoing`
            // is set in the exact same `update_in` call that flips `self.connection`
            // to `Connected` (below, inside `run_blueprint_connection`) — the two
            // can never disagree about whether sending is actually possible.
            let (outgoing_tx, outgoing_rx) = mpsc::unbounded();
            let result = run_blueprint_connection(
                session_id.clone(),
                token,
                agent_id,
                outgoing_tx,
                outgoing_rx,
                &this,
                cx,
            )
            .await;
            this.update_in(cx, |panel, _window, cx| {
                panel.connection = ConnectionState::Disconnected;
                panel.current_session_id = None;
                panel.collab_replica_id = None;
                panel.collab_buffers.clear();
                panel.presence.clear();
                panel.metrics = SessionMetrics::default();
                panel.outgoing = None;
                match result {
                    Ok(()) => panel.push_system_message("Connection closed.".into(), cx),
                    Err(error) => {
                        panel.push_system_message(format!("Connection error: {error}").into(), cx)
                    }
                }
            })
            .log_err();
        });
        self.connection_task = Some(task);
    }

    fn broadcast_file_open(&mut self, path: String, cx: &mut Context<Self>) {
        let sender = self.agent_id.clone();
        self.send_wire_message(BlueprintMessage::FileOpen { sender, path }, cx);
    }

    // The sent message isn't appended to the chat list here: the server echoes
    // every chat message back to the sender, and rendering it twice would
    // duplicate it in the UI.
    fn send_chat(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let text = self.chat_input_editor.read(cx).text(cx).trim().to_string();
        if text.is_empty() {
            return;
        }
        let AuthState::LoggedIn { user_id, .. } = &self.auth else {
            self.push_system_message("Log in before chatting.".into(), cx);
            return;
        };
        let sender = user_id.clone();
        self.send_wire_message(BlueprintMessage::Chat { sender, text }, cx);
        self.chat_input_editor
            .update(cx, |editor, cx| editor.clear(window, cx));
    }

    /// Sends the active buffer's path and full text as a `file_save` message
    /// so the server's watcher can check it against the blueprint.
    // TODO(Phase 4.4): hook this into Zed's real buffer-save event instead of
    // a manual button.
    fn sync_active_file(&mut self, cx: &mut Context<Self>) {
        let file_info = self.workspace.read_with(cx, |workspace, cx| {
            let project_path = workspace.active_item(cx)?.project_path(cx)?;
            let editor = workspace.active_item_as::<Editor>(cx)?;
            let content = editor.read(cx).text(cx);
            Some((project_path.path.as_unix_str().to_string(), content))
        });

        let Ok(Some((path, content))) = file_info else {
            self.push_system_message("No active file to sync.".into(), cx);
            return;
        };

        if let Some(buffer) = self.collab_buffers.get_mut(&path) {
            // Already collaborating on this path: send only what changed as
            // a real merge operation instead of overwriting the whole file,
            // so a concurrent edit elsewhere in it survives instead of being
            // silently clobbered.
            let edits = edits_for_diff(&buffer.text(), &content);
            if edits.is_empty() {
                self.push_system_message(format!("{path} already in sync.").into(), cx);
                return;
            }
            let operation = buffer.edit(edits);
            let wire_op: WireOperation = (&operation).into();
            self.push_system_message(format!("Syncing {path}…").into(), cx);
            self.send_wire_message(BlueprintMessage::BufferOp { path, op: wire_op }, cx);
            return;
        }

        // Not joined yet: ask the server for a replica id and the current
        // merged text so future syncs can use real merge operations, and
        // fall back to a plain whole-file save this one time so nothing is
        // lost while that join is in flight.
        self.send_wire_message(BlueprintMessage::BufferJoin { path: path.clone() }, cx);
        self.push_system_message(format!("Syncing {path}…").into(), cx);
        self.send_wire_message(BlueprintMessage::FileSave { path, content }, cx);
    }

    /// Auto-syncs the active file and then sends "@agent blueprint" as a chat
    /// message, so the server generates the blueprint from fresh file context
    /// plus the recent conversation in one click. Both messages go out over
    /// the same socket, and the server's per-socket loop awaits each message
    /// before reading the next, so the file_save is stored before the chat
    /// trigger is processed.
    fn request_blueprint_generation(&mut self, cx: &mut Context<Self>) {
        let AuthState::LoggedIn { user_id, .. } = &self.auth else {
            self.push_system_message("Log in before requesting a reference.".into(), cx);
            return;
        };
        let sender = user_id.clone();
        self.sync_active_file(cx);
        self.send_wire_message(
            BlueprintMessage::Chat {
                sender,
                text: "@agent blueprint".to_string(),
            },
            cx,
        );
    }

    fn send_wire_message(&mut self, message: BlueprintMessage, cx: &mut Context<Self>) {
        let Some(outgoing) = self.outgoing.as_ref() else {
            self.push_system_message("Not connected to a session.".into(), cx);
            return;
        };
        let payload = match serde_json::to_string(&message) {
            Ok(payload) => payload,
            Err(error) => {
                self.push_system_message(format!("Failed to encode message: {error}").into(), cx);
                return;
            }
        };
        if let Err(error) = outgoing.unbounded_send(payload) {
            self.push_system_message(format!("Failed to send message: {error}").into(), cx);
        }
    }

    /// Writes `content` to `REFERENCE_FILE_RELATIVE_PATH` under the
    /// workspace's first worktree. A no-op when there's no worktree open or
    /// nothing generated yet — an empty reference doc has no file worth
    /// creating.
    fn write_reference_file(&self, content: String, cx: &mut Context<Self>) {
        if content.is_empty() {
            return;
        }
        let found = self.workspace.read_with(cx, |workspace, cx| {
            let fs = workspace.app_state().fs.clone();
            let root = workspace
                .project()
                .read(cx)
                .visible_worktrees(cx)
                .next()?
                .read(cx)
                .abs_path()
                .to_path_buf();
            Some((fs, root))
        });
        let Ok(Some((fs, root))) = found else {
            return;
        };
        let path = root.join(REFERENCE_FILE_RELATIVE_PATH);
        cx.background_spawn(async move {
            let parent = path
                .parent()
                .context("reference file path has no parent")?;
            fs.create_dir(parent).await?;
            fs.write(&path, content.as_bytes()).await
        })
        .detach_and_log_err(cx);
    }

    fn handle_incoming_text(&mut self, text: String, cx: &mut Context<Self>) {
        if let Ok(notice) = serde_json::from_str::<ServerNotice>(&text) {
            match notice {
                ServerNotice::BlueprintUpdate { content } => {
                    self.write_reference_file(content.clone(), cx);
                    self.blueprint = content.into();
                    cx.notify();
                    // The server also posts a short "Reference updated." chat
                    // message, so nothing else needs to go in the feed here.
                }
                ServerNotice::Snapshot {
                    blueprint,
                    peers,
                    chat_history,
                    catch_up,
                    presence,
                    metrics,
                } => {
                    self.write_reference_file(blueprint.clone(), cx);
                    self.blueprint = blueprint.into();
                    let count = peers.len().max(1);
                    let noun = if count == 1 { "peer" } else { "peers" };
                    self.push_feed_entry(
                        FeedOrigin::System,
                        format!("Connected — {count} {noun} in session.").into(),
                        cx,
                    );
                    // Phase 7 resume: restore the chat log and presence as
                    // they stood server-side, so a reconnect doesn't start
                    // from a blank feed.
                    self.chat_messages = chat_history
                        .into_iter()
                        .map(|entry| ChatEntry {
                            sender: entry.sender,
                            text: entry.text.into(),
                        })
                        .collect();
                    self.presence = presence;
                    self.metrics = metrics;
                    if let Some(digest) = catch_up {
                        self.push_system_message(digest.into(), cx);
                    }
                }
                ServerNotice::PeerJoined { user_id } => {
                    let display_text = format!("{} joined the session.", short_sender(&user_id));
                    self.push_feed_entry(FeedOrigin::Incoming, display_text.into(), cx);
                }
                ServerNotice::PeerLeft { user_id } => {
                    self.presence.remove(&user_id);
                    let display_text = format!("{} left the session.", short_sender(&user_id));
                    self.push_feed_entry(FeedOrigin::Incoming, display_text.into(), cx);
                }
                ServerNotice::MetricsUpdate { metrics } => {
                    self.metrics = metrics;
                    cx.notify();
                }
                ServerNotice::LaneWarning {
                    path,
                    editor,
                    owner,
                } => {
                    let display_text = format!(
                        "{} just edited {path}, which the reference assigns to {}.",
                        short_sender(&editor),
                        short_sender(&owner),
                    );
                    self.push_feed_entry(FeedOrigin::Incoming, display_text.into(), cx);
                }
                ServerNotice::BufferJoined {
                    path,
                    replica_id,
                    text,
                } => {
                    let replica_id = ReplicaId::new(replica_id);
                    self.collab_replica_id.get_or_insert(replica_id);
                    match text::BufferId::new(1) {
                        Ok(buffer_id) => {
                            self.collab_buffers.insert(
                                path.clone(),
                                text::Buffer::new(replica_id, buffer_id, text),
                            );
                            self.push_system_message(
                                format!("Now merging live changes to {path}.").into(),
                                cx,
                            );
                        }
                        Err(error) => self.push_system_message(
                            format!("Failed to start collaborative editing on {path}: {error}")
                                .into(),
                            cx,
                        ),
                    }
                }
                ServerNotice::BufferOp { path, sender, op } => {
                    let is_own_echo = matches!(&self.auth, AuthState::LoggedIn { user_id, .. } if *user_id == sender);
                    if is_own_echo {
                        // Already applied locally before sending it.
                        return;
                    }
                    if let Some(buffer) = self.collab_buffers.get_mut(&path) {
                        buffer.apply_ops([text::Operation::from(op)]);
                        let display_text =
                            format!("{} merged a change into {}.", short_sender(&sender), path);
                        self.push_feed_entry(FeedOrigin::Incoming, display_text.into(), cx);
                    }
                }
            }
            return;
        }

        match serde_json::from_str::<BlueprintMessage>(&text) {
            Ok(BlueprintMessage::FileOpen { sender, path }) => {
                let display_text = format!("{} opened {}", short_sender(&sender), path);
                self.presence.insert(sender, path);
                self.push_feed_entry(FeedOrigin::Incoming, display_text.into(), cx);
            }
            Ok(BlueprintMessage::Chat { sender, text }) => {
                self.push_chat_entry(sender, text.into(), cx);
            }
            // The client only ever sends these; the server replies to them with
            // its own differently-shaped `buffer_joined`/`buffer_op`/file_save
            // acknowledgements (handled above, as `ServerNotice` variants, or
            // not at all), never by echoing this exact outbound shape back.
            Ok(BlueprintMessage::FileSave { .. })
            | Ok(BlueprintMessage::BufferJoin { .. })
            | Ok(BlueprintMessage::BufferOp { .. }) => {}
            // Any other/unrecognized message type is ignored rather than dumped
            // into the feed as raw JSON.
            Err(_) => {}
        }
    }

    fn confirm(&mut self, _: &Confirm, window: &mut Window, cx: &mut Context<Self>) {
        if self.email_editor.focus_handle(cx).is_focused(window)
            || self.password_editor.focus_handle(cx).is_focused(window)
        {
            self.login(window, cx);
        } else if self.join_session_editor.focus_handle(cx).is_focused(window) {
            self.join_session(window, cx);
        } else if self.chat_input_editor.focus_handle(cx).is_focused(window) {
            self.send_chat(window, cx);
        }
    }

    fn render_feed_entry(entry: &FeedEntry) -> impl IntoElement {
        let color = match entry.origin {
            FeedOrigin::System => Color::Muted,
            FeedOrigin::Incoming => Color::Default,
        };
        div()
            .w_full()
            .child(Label::new(entry.text.clone()).color(color))
    }

    fn render_chat_entry(entry: &ChatEntry) -> impl IntoElement {
        let label = chat_label(&entry.sender);
        div()
            .w_full()
            .child(Label::new(format!("[{label}]: {}", entry.text)))
    }

    /// The panel's dedicated sign-in screen. This is the only thing the panel
    /// renders while logged out — no session/blueprint/chat UI is reachable
    /// until authentication succeeds.
    /// The panel's dedicated sign-in screen: this is ALL the panel renders
    /// while logged out — no feed, no blueprint section, no chat.
    fn render_login_view(&self, cx: &Context<Self>) -> impl IntoElement {
        let pending = matches!(self.auth, AuthState::LoggingIn | AuthState::Registering);
        let login_label = match self.auth {
            AuthState::LoggingIn => "Logging in…",
            _ => "Log in",
        };
        let register_label = match self.auth {
            AuthState::Registering => "Registering…",
            _ => "Register",
        };

        div()
            .size_full()
            .flex()
            .flex_col()
            .items_center()
            .justify_center()
            .gap_4()
            .p(gpui::px(24.))
            .child(
                div()
                    .text_size(gpui::px(28.))
                    .font_weight(gpui::FontWeight::BOLD)
                    .child(Label::new("I")),
            )
            .child(
                div()
                    .text_size(gpui::px(13.))
                    .child(Label::new("Sign in to collaborate with your team").color(Color::Muted)),
            )
            .child(
                v_flex()
                    .gap_2()
                    .w(BLUEPRINT_LOGIN_WIDTH)
                    .child(
                        // Stacked, not side-by-side: `BLUEPRINT_LOGIN_WIDTH`
                        // is 260px, narrower than "Sign in with GitHub" and
                        // "Sign in with Google" would fit two-across with
                        // any padding to spare.
                        v_flex()
                            .gap_2()
                            .child(
                                Button::new("blueprint_login_github", "Sign in with GitHub")
                                    .full_width()
                                    .disabled(pending)
                                    .on_click(cx.listener(|panel, _, window, cx| {
                                        panel.login_with_provider("github", window, cx);
                                    })),
                            )
                            .child(
                                Button::new("blueprint_login_google", "Sign in with Google")
                                    .full_width()
                                    .disabled(pending)
                                    .on_click(cx.listener(|panel, _, window, cx| {
                                        panel.login_with_provider("google", window, cx);
                                    })),
                            ),
                    )
                    .child(Label::new("or use email/password").color(Color::Muted))
                    .child(div().w_full().child(self.email_editor.clone()))
                    .child(div().w_full().child(self.password_editor.clone()))
                    .when_some(self.auth_error.as_ref(), |this, error| {
                        this.child(Label::new(error.clone()).color(Color::Error))
                    })
                    .child(
                        h_flex()
                            .gap_2()
                            .child(
                                Button::new("blueprint_login", login_label)
                                    .disabled(pending)
                                    .on_click(cx.listener(|panel, _, window, cx| {
                                        panel.login(window, cx);
                                    })),
                            )
                            .child(
                                Button::new("blueprint_register", register_label)
                                    .disabled(pending)
                                    .on_click(cx.listener(|panel, _, window, cx| {
                                        panel.register(window, cx);
                                    })),
                            ),
                    ),
            )
    }

    fn render_session_area(&self, cx: &Context<Self>) -> impl IntoElement {
        match self.connection {
            ConnectionState::Disconnected => {
                let pending = self.session_task.is_some();
                v_flex()
                    .gap_2()
                    .child(
                        Button::new("blueprint_create_session", "Create Session")
                            .start_icon(Icon::new(IconName::Plus))
                            .disabled(pending)
                            .on_click(cx.listener(|panel, _, window, cx| {
                                panel.create_session(window, cx);
                            })),
                    )
                    .child(
                        h_flex()
                            .gap_2()
                            .child(div().flex_1().child(self.join_session_editor.clone()))
                            .child(
                                Button::new("blueprint_join_session", "Join Session")
                                    .disabled(pending)
                                    .on_click(cx.listener(|panel, _, window, cx| {
                                        panel.join_session(window, cx);
                                    })),
                            ),
                    )
                    .child(
                        Button::new("blueprint_logout", "Log Out")
                            .disabled(pending)
                            .on_click(cx.listener(|panel, _, _window, cx| {
                                panel.log_out(cx);
                            })),
                    )
                    .into_any_element()
            }
            ConnectionState::Connecting => Button::new("blueprint_connecting", "Connecting…")
                .start_icon(Icon::new(IconName::LoadCircle))
                .disabled(true)
                .into_any_element(),
            ConnectionState::Connected => {
                v_flex()
                    .gap_2()
                    .when_some(self.current_session_id.clone(), |this, session_id| {
                        this.child(
                            v_flex()
                                .gap_1()
                                .child(Label::new("Session:").color(Color::Muted))
                                .child(
                                    h_flex()
                                        .w_full()
                                        .gap_2()
                                        .child(div().flex_1().min_w(gpui::px(0.)).child(
                                            Label::new(session_id.clone()).truncate_middle(),
                                        ))
                                        .child(CopyButton::new(
                                            "blueprint_copy_session_id",
                                            session_id,
                                        )),
                                ),
                        )
                    })
                    .child(
                        Button::new("blueprint_disconnect", "Disconnect")
                            .start_icon(Icon::new(IconName::Close))
                            .on_click(cx.listener(|panel, _, _window, cx| {
                                panel.disconnect(cx);
                            })),
                    )
                    .into_any_element()
            }
        }
    }

    /// Everything shown once the user is authenticated: session controls,
    /// the blueprint section, the status feed, and chat. No auth fields live
    /// here — those only ever appear in `render_login_view`.
    fn render_session_view(&self, cx: &Context<Self>) -> impl IntoElement {
        v_flex()
            .size_full()
            .child(
                v_flex()
                    .p_2()
                    .gap_2()
                    .border_b_1()
                    .border_color(cx.theme().colors().border)
                    .child(self.render_session_area(cx)),
            )
            .child(self.render_presence_and_metrics(cx))
            .child(self.render_blueprint_section(cx))
            .child(self.render_feed())
            .child(
                div()
                    .h(gpui::px(1.))
                    .w_full()
                    .bg(cx.theme().colors().border),
            )
            .child(self.render_chat_list())
            .child(self.render_chat_composer(cx))
    }

    /// Phase 4 presence ("who's working on what") and Phase 6's "conflicts
    /// avoided" overlay — the differentiator the demo is built around, so
    /// this renders unconditionally whenever connected rather than being
    /// tucked behind a toggle, even though both start at zero/empty.
    fn render_presence_and_metrics(&self, cx: &Context<Self>) -> impl IntoElement {
        v_flex()
            .id("blueprint_presence_metrics")
            .gap_1()
            .p_2()
            .border_b_1()
            .border_color(cx.theme().colors().border)
            .when(!self.presence.is_empty(), |this| {
                // Sorted by user_id — `HashMap` iteration order isn't
                // stable across renders, which would otherwise make the
                // list visibly reshuffle itself on every unrelated re-render.
                let mut entries: Vec<_> = self.presence.iter().collect();
                entries.sort_by_key(|(user_id, _)| user_id.as_str());
                let text = entries
                    .into_iter()
                    .map(|(user_id, path)| format!("{} → {path}", short_sender(user_id)))
                    .collect::<Vec<_>>()
                    .join("  ·  ");
                // `truncate()`, not wrapping — this is a one-line presence
                // strip, and at the panel's default 320px width (see
                // `default_size`) a handful of peers already fills it; an
                // ellipsis degrades far better than overflow once there are
                // more than that. `w_full()` + `min_w(0)` because a flex
                // child otherwise floors its width at its content's size
                // (the same reason the session-id row above wraps its
                // truncated label the same way) — without it, `truncate()`
                // would have nothing narrower than the text to truncate
                // against.
                this.child(
                    div()
                        .w_full()
                        .min_w(gpui::px(0.))
                        .child(Label::new(text).truncate().color(Color::Muted)),
                )
            })
            .child(
                // `flex_wrap` because the panel's default width (320px, see
                // `default_size`) is too narrow for all four of these on one
                // line — short labels, since even wrapped, "Divergences
                // caught: N" alone is close to a third of that width.
                h_flex()
                    .gap_3()
                    .flex_wrap()
                    .child(Label::new(format!("Merges: {}", self.metrics.merges_applied)).color(Color::Muted))
                    .child(
                        Label::new(format!("Divergences: {}", self.metrics.divergences_caught))
                            .color(Color::Muted),
                    )
                    .child(
                        Label::new(format!("Lane warnings: {}", self.metrics.lane_warnings))
                            .color(Color::Muted),
                    )
                    .child(Label::new(format!("Cost: ${:.4}", self.metrics.estimated_cost_usd)).color(Color::Muted)),
            )
    }

    fn render_blueprint_section(&self, cx: &Context<Self>) -> impl IntoElement {
        v_flex()
            .id("blueprint_doc")
            .gap_2()
            .p_2()
            .border_b_1()
            .border_color(cx.theme().colors().border)
            .child(
                h_flex()
                    .gap_2()
                    .child(Label::new("Reference").color(Color::Muted))
                    .child(
                        Button::new("blueprint_generate", "Generate Reference").on_click(
                            cx.listener(|panel, _, _window, cx| {
                                panel.request_blueprint_generation(cx);
                            }),
                        ),
                    )
                    .child(
                        Button::new("blueprint_sync_file", "Sync file").on_click(cx.listener(
                            |panel, _, _window, cx| {
                                panel.sync_active_file(cx);
                            },
                        )),
                    ),
            )
            .child(
                div()
                    .id("blueprint_doc_body")
                    .max_h(BLUEPRINT_MAX_HEIGHT)
                    .overflow_y_scroll()
                    .when(self.blueprint.is_empty(), |this| {
                        this.child(Label::new("No reference yet.").color(Color::Muted))
                    })
                    .when(!self.blueprint.is_empty(), |this| {
                        this.child(Label::new(self.blueprint.clone()))
                    }),
            )
    }

    fn render_feed(&self) -> impl IntoElement {
        v_flex()
            .id("blueprint_feed")
            .flex_1()
            .min_h(gpui::px(0.))
            .overflow_y_scroll()
            .gap_1()
            .p_2()
            .when(self.feed.is_empty(), |this| {
                this.child(
                    Label::new("No activity yet. Create or join a session to get started.")
                        .color(Color::Muted),
                )
            })
            .children(self.feed.iter().map(Self::render_feed_entry))
    }

    // Visually separate from the status feed above: its own scroll region and
    // its own composer, so chat doesn't mix with connection/session status lines.
    fn render_chat_list(&self) -> impl IntoElement {
        v_flex()
            .id("blueprint_chat")
            .flex_1()
            .min_h(gpui::px(0.))
            .overflow_y_scroll()
            .gap_1()
            .p_2()
            .when(self.chat_messages.is_empty(), |this| {
                this.child(Label::new("No chat messages yet.").color(Color::Muted))
            })
            .children(self.chat_messages.iter().map(Self::render_chat_entry))
    }

    fn render_chat_composer(&self, cx: &Context<Self>) -> impl IntoElement {
        h_flex()
            .flex_shrink_0()
            .p_2()
            .gap_2()
            .border_t_1()
            .border_color(cx.theme().colors().border)
            .child(div().flex_1().child(self.chat_input_editor.clone()))
            .child(
                Button::new("blueprint_chat_send", "Send").on_click(cx.listener(
                    |panel, _, window, cx| {
                        panel.send_chat(window, cx);
                    },
                )),
            )
    }
}

fn short_sender(sender: &str) -> &str {
    sender
        .split_once('-')
        .map(|(prefix, _)| prefix)
        .unwrap_or(sender)
}

// `.chars().take(8)` instead of byte-slicing: sender ids are server-generated
// and expected to be ASCII, but this avoids ever panicking on a UTF-8 boundary.
fn chat_label(sender: &str) -> String {
    if sender == AGENT_SENDER_ID {
        AGENT_SENDER_ID.to_string()
    } else {
        sender.chars().take(8).collect()
    }
}

#[derive(Deserialize)]
struct ErrorResponse {
    error: String,
}

async fn blueprint_request<Response>(
    cx: &mut AsyncWindowContext,
    path: String,
    bearer_token: Option<String>,
    body: Option<serde_json::Value>,
) -> anyhow::Result<Response>
where
    Response: serde::de::DeserializeOwned + Send + 'static,
{
    Tokio::spawn_result(cx, async move {
        let client = reqwest::Client::new();
        let base_url = blueprint_http_base_url();
        let mut request = client.post(format!("{base_url}{path}"));
        if let Some(token) = bearer_token {
            request = request.bearer_auth(token);
        }
        if let Some(body) = body {
            request = request.json(&body);
        }

        let response = request.send().await?;
        let status = response.status();
        if status.is_success() {
            Ok(response.json::<Response>().await?)
        } else {
            let message = match response.json::<ErrorResponse>().await {
                Ok(error) => error.error,
                Err(_) => status.to_string(),
            };
            Err(anyhow::anyhow!(message))
        }
    })
    .await
}

struct AuthResult {
    token: String,
    user_id: String,
}

async fn request_token(
    cx: &mut AsyncWindowContext,
    path: &'static str,
    email: String,
    password: String,
) -> anyhow::Result<AuthResult> {
    #[derive(Deserialize)]
    struct AuthResponse {
        token: String,
        user_id: String,
    }

    let body = serde_json::json!({ "email": email, "password": password });
    let response: AuthResponse = blueprint_request(cx, path.to_string(), None, Some(body)).await?;
    Ok(AuthResult {
        token: response.token,
        user_id: response.user_id,
    })
}

/// Opens the user's real browser to blueprint-server's
/// `/auth/{provider}?redirect_port=PORT` and waits on a one-shot local HTTP
/// listener bound to `PORT` for the resulting redirect — the same
/// desktop-loopback OAuth pattern `client::Client::authenticate_with_browser`
/// already uses for Zed's own collab sign-in (`crates/client/src/client.rs`),
/// just against this server's `/auth/{provider}` instead of Zed's own
/// `/native_app_signin`.
///
/// Known gap versus that pattern, not just "plaintext transit": this
/// accepts whatever request lands on the bound port first, with nothing
/// proving it actually came from blueprint-server's redirect rather than
/// another local process that noticed the freshly-opened port and raced to
/// connect first with a forged `?token=...&user_id=...` — a local
/// impersonation risk, not a network one (blueprint-server's own CSRF
/// `state` check already stops a remote attacker from driving the OAuth
/// exchange itself).
///
/// Zed's own flow (`client.rs`) closes exactly this gap with an asymmetric
/// keypair (`rpc::auth::keypair`): the client sends only the public key in
/// the initial redirect, the server encrypts the real secret with it, and a
/// local attacker racing the connection can't produce anything that
/// decrypts to something valid. Checked whether that same mechanism drops
/// in here and it doesn't, cleanly: `rpc::auth`'s RSA-2048/OAEP-SHA256 has a
/// ~190-byte plaintext ceiling, and Zed's own flow stays under it by only
/// ever encrypting a short `random_token()` (64 chars) — never a JWT. This
/// server's actual JWT (`sub` + `exp`, HS256) lands close to that ceiling
/// today (~170 chars) but isn't guaranteed to stay under it (one more
/// claim added later and `encrypt_string` starts failing silently-ish, as a
/// login error with no obvious cause). Encrypting it anyway, right at that
/// margin, would trade a known, documented gap for an unknown, latent one —
/// worse, not better. A real fix needs either hybrid encryption (RSA-wrap a
/// random AES key, encrypt the JWT with that) or switching this server to
/// issue a short opaque session token instead of a JWT for this path
/// specifically. Not attempted tonight for exactly that reason — it's a
/// coordinated protocol change on both ends, not a safe one-file patch.
async fn authenticate_with_browser(
    cx: &mut AsyncWindowContext,
    provider: &'static str,
) -> anyhow::Result<AuthResult> {
    let server = tiny_http::Server::http("127.0.0.1:0")
        .map_err(|error| anyhow::anyhow!("failed to bind oauth callback port: {error}"))?;
    let port = server
        .server_addr()
        .to_ip()
        .context("oauth callback server not bound to a tcp address")?
        .port();

    let base_url = blueprint_http_base_url();
    let start_url = format!("{base_url}/auth/{provider}?redirect_port={port}");
    cx.update(|_window, cx| cx.open_url(&start_url))?;

    Tokio::spawn_result(cx, async move { tokio::task::spawn_blocking(move || receive_oauth_callback(server)).await? })
        .await
}

/// Blocks waiting for exactly one HTTP request on `server` — the browser's
/// redirect back from blueprint-server's OAuth callback — parses
/// `token`/`user_id`/`error` out of its query string, responds with a page
/// telling the person to close the tab, and returns. Must run inside
/// `tokio::task::spawn_blocking` rather than directly in an async task,
/// since `tiny_http::Server::recv_timeout` blocks the calling thread.
fn receive_oauth_callback(server: tiny_http::Server) -> anyhow::Result<AuthResult> {
    // ~10 minutes at 1s/poll — generous for a human to switch to their
    // browser and complete a login, not a hard protocol requirement.
    for _ in 0..600 {
        let Some(request) = server.recv_timeout(std::time::Duration::from_secs(1))? else {
            continue;
        };
        let target = format!("http://localhost{}", request.url());
        let parsed = Url::parse(&target).context("failed to parse oauth callback url")?;

        let mut token = None;
        let mut user_id = None;
        let mut error = None;
        for (key, value) in parsed.query_pairs() {
            match key.as_ref() {
                "token" => token = Some(value.into_owned()),
                "user_id" => user_id = Some(value.into_owned()),
                "error" => error = Some(value.into_owned()),
                _ => {}
            }
        }

        let body = "<html><body>Signed in \u{2014} you can close this tab and return to \u{201c}I\u{201d}.</body></html>";
        let content_type = tiny_http::Header::from_bytes(&b"Content-Type"[..], &b"text/html; charset=utf-8"[..])
            .map_err(|_| anyhow::anyhow!("invalid content-type header"))?;
        let response = tiny_http::Response::from_string(body).with_header(content_type);
        request.respond(response).context("failed to respond to oauth callback")?;

        if let Some(error) = error {
            anyhow::bail!("sign-in failed: {error}");
        }
        let token = token.ok_or_else(|| anyhow::anyhow!("oauth callback had no token"))?;
        let user_id = user_id.ok_or_else(|| anyhow::anyhow!("oauth callback had no user_id"))?;
        return Ok(AuthResult { token, user_id });
    }
    anyhow::bail!("timed out waiting for the browser sign-in to complete")
}

// The backend requires a non-empty `name` on session creation; the UI doesn't
// expose a name field, so a fixed placeholder is sent (the session is identified
// by its server-generated id everywhere else).
async fn create_and_join_session(
    this: &WeakEntity<BlueprintPanel>,
    cx: &mut AsyncWindowContext,
    token: String,
) -> anyhow::Result<String> {
    #[derive(Deserialize)]
    struct SessionInfo {
        id: String,
    }
    #[derive(Deserialize)]
    struct CreateSessionResponse {
        session: SessionInfo,
    }

    let body = serde_json::json!({ "name": "New Session" });
    let response: CreateSessionResponse =
        blueprint_request(cx, "/sessions".to_string(), Some(token.clone()), Some(body)).await?;
    let session_id = response.session.id;

    this.update_in(cx, |panel, _window, cx| {
        panel.push_system_message(format!("Session {session_id} created. Joining…").into(), cx);
    })?;

    join_session_request(cx, token, &session_id).await?;

    Ok(session_id)
}

async fn join_session_request(
    cx: &mut AsyncWindowContext,
    token: String,
    session_id: &str,
) -> anyhow::Result<()> {
    #[derive(Deserialize)]
    struct JoinResponse {
        ok: bool,
    }

    let path = format!("/sessions/{session_id}/join");
    let response: JoinResponse = blueprint_request(cx, path, Some(token), None).await?;
    if !response.ok {
        anyhow::bail!("server reported the join request failed");
    }
    Ok(())
}

async fn run_blueprint_connection(
    session_id: String,
    token: String,
    agent_id: String,
    outgoing_tx: mpsc::UnboundedSender<String>,
    mut outgoing_rx: mpsc::UnboundedReceiver<String>,
    this: &WeakEntity<BlueprintPanel>,
    cx: &mut AsyncWindowContext,
) -> anyhow::Result<()> {
    let mut parsed_url =
        Url::parse(&blueprint_ws_base_url()).context("parsing blueprint websocket url")?;
    parsed_url
        .query_pairs_mut()
        .append_pair("session_id", &session_id)
        .append_pair("token", &token);

    let request = parsed_url.as_str().into_client_request()?;

    let host = parsed_url
        .host_str()
        .context("missing host in blueprint websocket url")?
        .to_string();
    let port = parsed_url
        .port_or_known_default()
        .context("missing port in blueprint websocket url")?;

    let tcp_stream = Tokio::spawn_result(cx, async move {
        Ok(TcpStream::connect((host.as_str(), port)).await?)
    })
    .await?;

    let (ws_stream, _response) =
        async_tungstenite::tokio::client_async_tls_with_connector_and_config(
            request,
            tcp_stream,
            Some(Arc::new(http_client_tls::tls_config()).into()),
            None,
        )
        .await?;

    this.update_in(cx, |panel, _window, cx| {
        panel.connection = ConnectionState::Connected;
        panel.outgoing = Some(outgoing_tx);
        panel.push_system_message(format!("Connected to session {session_id}.").into(), cx);
    })?;

    let (mut write, mut read) = ws_stream.split();
    let _ = agent_id;

    loop {
        futures::select_biased! {
            incoming = read.next() => {
                match incoming {
                    Some(Ok(Message::Text(text))) => {
                        this.update_in(cx, |panel, _window, cx| {
                            panel.handle_incoming_text(text.to_string(), cx);
                        })?;
                    }
                    Some(Ok(_)) => {}
                    Some(Err(error)) => return Err(anyhow::anyhow!(error)),
                    None => break,
                }
            }
            outgoing = outgoing_rx.next() => {
                match outgoing {
                    Some(payload) => write.send(Message::Text(payload.into())).await?,
                    None => break,
                }
            }
        }
    }

    Ok(())
}

impl Focusable for BlueprintPanel {
    fn focus_handle(&self, _cx: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl EventEmitter<PanelEvent> for BlueprintPanel {}

impl Render for BlueprintPanel {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let content = if matches!(self.auth, AuthState::LoggedIn { .. }) {
            self.render_session_view(cx).into_any_element()
        } else {
            self.render_login_view(cx).into_any_element()
        };

        v_flex()
            .key_context("BlueprintPanel")
            .track_focus(&self.focus_handle)
            .on_action(cx.listener(Self::confirm))
            .size_full()
            .bg(cx.theme().colors().panel_background)
            .child(content)
    }
}

impl Panel for BlueprintPanel {
    fn persistent_name() -> &'static str {
        BLUEPRINT_PANEL_KEY
    }

    fn panel_key() -> &'static str {
        BLUEPRINT_PANEL_KEY
    }

    fn position(&self, _window: &Window, _cx: &App) -> DockPosition {
        DockPosition::Left
    }

    fn position_is_valid(&self, position: DockPosition) -> bool {
        position == DockPosition::Left
    }

    fn set_position(
        &mut self,
        _position: DockPosition,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) {
    }

    fn default_size(&self, _window: &Window, _cx: &App) -> gpui::Pixels {
        gpui::px(320.)
    }

    fn icon(&self, _window: &Window, _cx: &App) -> Option<IconName> {
        Some(IconName::Share)
    }

    fn icon_tooltip(&self, _window: &Window, _cx: &App) -> Option<&'static str> {
        Some("Reference")
    }

    fn toggle_action(&self) -> Box<dyn gpui::Action> {
        Box::new(ToggleFocus)
    }

    fn activation_priority(&self) -> u32 {
        100
    }
}
