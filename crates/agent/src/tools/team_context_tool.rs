use crate::{AgentTool, ToolCallEventStream, ToolInput};
use agent_client_protocol::schema::v2 as acp;
use gpui::{App, Task};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use std::sync::Arc;
use ui::SharedString;

/// Get what the user's team is doing in their shared I-mode session: who is in
/// it and which files they have open, the agreed plan and shared reference,
/// the work split, other agents' current work, recently changed files, and the
/// latest team chat.
///
/// Use this only when the user's request depends on the team: "what did we
/// decide", "who's working on X", "is anyone editing this file", or before
/// changing code a teammate might be working on. Don't call it for requests
/// that are only about the code in front of you.
///
/// Returns a short note when the user isn't in a team session.
#[derive(Debug, Serialize, Deserialize, JsonSchema)]
pub struct TeamContextToolInput {}

pub struct TeamContextTool;

impl AgentTool for TeamContextTool {
    type Input = TeamContextToolInput;
    type Output = String;

    const NAME: &'static str = "team_context";

    fn kind() -> acp::ToolKind {
        acp::ToolKind::Read
    }

    fn initial_title(&self, _input: Result<Self::Input, serde_json::Value>, _cx: &mut App) -> SharedString {
        "Check the team's session".into()
    }

    fn run(
        self: Arc<Self>,
        input: ToolInput<Self::Input>,
        _event_stream: ToolCallEventStream,
        cx: &mut App,
    ) -> Task<Result<Self::Output, Self::Output>> {
        cx.spawn(async move |cx| {
            input.recv().await.map_err(|error| error.to_string())?;
            Ok(cx
                .update(|cx| action_log::team_context::current(cx))
                .unwrap_or_else(|| {
                    "The user isn't in a team (I-mode) session right now, so there's no team context.".to_string()
                }))
        })
    }
}
