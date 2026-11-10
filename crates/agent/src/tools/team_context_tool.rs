use crate::{AgentTool, ToolCallEventStream, ToolInput};
use agent_client_protocol::schema::v2 as acp;
use gpui::{App, Task};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use std::sync::Arc;
use ui::SharedString;

/// Get what the user's other AI and their team are doing. The user has two
/// AIs that can both edit files and run commands: you, in the Agent panel, and
/// another in the I-mode panel. When the user has them work together, this
/// returns what the other AI was asked, is doing now and has changed. In a team
/// session it also returns who is in it, the agreed plan and shared reference,
/// the work split, teammates' agents' work, changed files and the latest chat.
///
/// Call it before changing files, so you don't redo or undo work the other AI
/// just did, and when the request depends on the team ("what did we decide",
/// "who's working on X"). Don't call it for questions only about the code in
/// front of you.
///
/// Returns a short note when there's nothing to report.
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
        "Check the other AI and the team".into()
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
                    "Nothing to report: the user isn't in a team session, and either their two AIs work separately or the other one hasn't done anything yet.".to_string()
                }))
        })
    }
}
