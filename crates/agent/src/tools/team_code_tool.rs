use crate::{AgentTool, ToolCallEventStream, ToolInput};
use agent_client_protocol::schema::v2 as acp;
use gpui::{App, Task};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use std::sync::Arc;
use ui::SharedString;

/// Search the functions and types defined across the whole project: the
/// team's synced code, the user's own, and the signatures of teammates' work
/// that isn't sent yet. Returns path:line, the signature and who wrote it.
///
/// Use it before writing a new helper, to reuse or extend what already exists
/// instead of writing a second copy. It's instant and free.
#[derive(Debug, Serialize, Deserialize, JsonSchema)]
pub struct TeamCodeToolInput {
    /// What the code does, in a few words or names, e.g. "format price".
    pub query: String,
}

pub struct TeamCodeTool;

impl AgentTool for TeamCodeTool {
    type Input = TeamCodeToolInput;
    type Output = String;

    const NAME: &'static str = "find_code";

    fn kind() -> acp::ToolKind {
        acp::ToolKind::Search
    }

    fn initial_title(&self, input: Result<Self::Input, serde_json::Value>, _cx: &mut App) -> SharedString {
        match input {
            Ok(input) => format!("Search the team's code for {}", input.query).into(),
            Err(_) => "Search the team's code".into(),
        }
    }

    fn run(
        self: Arc<Self>,
        input: ToolInput<Self::Input>,
        _event_stream: ToolCallEventStream,
        cx: &mut App,
    ) -> Task<Result<Self::Output, Self::Output>> {
        cx.spawn(async move |cx| {
            let input = input.recv().await.map_err(|error| error.to_string())?;
            let task = cx.update(|cx| {
                action_log::team_context::run_tool(cx, "find_code", serde_json::json!({"query": input.query}))
            });
            match task {
                Some(task) => task.await,
                None => Err("The project's code index isn't available; use grep and find_path instead.".to_string()),
            }
        })
    }
}
