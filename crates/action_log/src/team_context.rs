//! The team's shared picture, for agents that aren't part of the team session
//! themselves (the Agent panel): the collaboration panel registers a provider
//! while it's in a session, and an agent asks for it only when a question
//! needs it, so private chats stay private and pay nothing otherwise.

use gpui::{App, Global, Task};
use std::sync::Arc;

type Provider = Arc<dyn Fn(&App) -> Option<String>>;

#[derive(Default)]
struct TeamContextProvider(Option<Provider>);

impl Global for TeamContextProvider {}

/// A short "what changed around you" note that the Agent panel adds to every
/// model request while it works, so team decisions and the other AI's progress
/// reach it between steps instead of only when it thinks to ask.
/// It's told which thread is asking (the id its activity is recorded under),
/// so that thread's own work isn't described back to it as another AI's.
#[derive(Default)]
struct LiveBriefProvider(Option<BriefProvider>);

type BriefProvider = Arc<dyn Fn(&App, Option<&str>) -> Option<String>>;

impl Global for LiveBriefProvider {}

pub fn set_live_brief_provider(cx: &mut App, provider: impl Fn(&App, Option<&str>) -> Option<String> + 'static) {
    cx.default_global::<LiveBriefProvider>().0 = Some(Arc::new(provider));
}

/// The live note for `thread`, or `None` when there's nothing around this person's AI.
pub fn live_brief(cx: &App, thread: Option<&str>) -> Option<String> {
    let provider = cx.try_global::<LiveBriefProvider>()?.0.clone()?;
    provider(cx, thread).filter(|text| !text.trim().is_empty())
}

/// Registers what the current team session looks like right now.
pub fn set_provider(cx: &mut App, provider: impl Fn(&App) -> Option<String> + 'static) {
    cx.default_global::<TeamContextProvider>().0 = Some(Arc::new(provider));
}

pub fn clear_provider(cx: &mut App) {
    cx.default_global::<TeamContextProvider>().0 = None;
}

/// The team's context, or `None` when this user isn't in a team session.
pub fn current(cx: &App) -> Option<String> {
    let provider = cx.try_global::<TeamContextProvider>()?.0.clone()?;
    provider(cx).filter(|text| !text.trim().is_empty())
}

/// Editor use and team code search, for every agent: the collaboration panel
/// answers these with the editor's language servers and its code index.
/// The Agent panel's own agent reaches them as a tool; external agents
/// (Claude Code, Codex and others) through a local MCP server whose address
/// is kept here.
type ToolRunner = Arc<dyn Fn(&str, serde_json::Value, &mut App) -> Option<Task<Result<String, String>>>>;

#[derive(Default)]
struct EditorTools {
    runner: Option<ToolRunner>,
    // The local MCP server's URL and the bearer token it requires.
    endpoint: Option<(String, String)>,
}

impl Global for EditorTools {}

pub fn set_tool_runner(
    cx: &mut App,
    runner: impl Fn(&str, serde_json::Value, &mut App) -> Option<Task<Result<String, String>>> + 'static,
) {
    cx.default_global::<EditorTools>().runner = Some(Arc::new(runner));
}

/// Runs one of `editor_tool_specs`, or `None` when nothing answers them
/// (no collaboration panel open).
pub fn run_tool(cx: &mut App, name: &str, input: serde_json::Value) -> Option<Task<Result<String, String>>> {
    let runner = cx.try_global::<EditorTools>()?.runner.clone()?;
    runner(name, input, cx)
}

pub fn set_mcp_endpoint(cx: &mut App, url: String, token: String) {
    cx.default_global::<EditorTools>().endpoint = Some((url, token));
}

/// The local MCP server external agents are given: URL and bearer token.
pub fn mcp_endpoint(cx: &App) -> Option<(String, String)> {
    cx.try_global::<EditorTools>()?.endpoint.clone()
}

/// The name external agents see the editor's tools under.
pub const MCP_SERVER_NAME: &str = "i-ide";

/// Every editor tool: name, description and JSON input schema.
pub fn editor_tool_specs() -> Vec<(&'static str, &'static str, serde_json::Value)> {
    use serde_json::json;
    let symbol_in_file = |extra: Option<(&str, serde_json::Value)>| {
        let mut properties = json!({
            "path": {"type": "string", "description": "A project file that defines or uses the symbol, relative to the project root"},
            "symbol": {"type": "string", "description": "The function, class or variable name"},
            "line": {"type": "integer", "description": "Optional 1-based line where it appears"}
        });
        let mut required = vec!["path", "symbol"];
        if let Some((name, schema)) = extra {
            properties[name] = schema;
            required.push(name);
        }
        json!({"type": "object", "properties": properties, "required": required})
    };
    vec![
        (
            "find_code",
            "Searches the functions and types defined across the whole project, including teammates' synced code \
             and signatures of their unsent work. Use before writing a new helper, to reuse what exists. Instant and free.",
            json!({"type": "object", "properties": {"query": {"type": "string", "description": "What the code does, in a few words or names"}}, "required": ["query"]}),
        ),
        (
            "find_references",
            "Every place in the project that uses a symbol, from the editor's language server (exact, not a text search).",
            symbol_in_file(None),
        ),
        (
            "go_to_definition",
            "Where a symbol is defined, with its code, from the editor's language server.",
            symbol_in_file(None),
        ),
        (
            "rename_symbol",
            "Renames a symbol everywhere it's used with the editor's language server, saves the files and syncs them to the team.",
            symbol_in_file(Some(("new_name", json!({"type": "string", "description": "The new name"})))),
        ),
        (
            "get_diagnostics",
            "The errors and warnings the editor shows: for one file by line, or without a path, which files have problems.",
            json!({"type": "object", "properties": {"path": {"type": "string", "description": "Optional file path"}}}),
        ),
        (
            "show_code",
            "Opens a file in the user's editor at a line and selects the lines, so they see what you mean.",
            json!({"type": "object", "properties": {
                "path": {"type": "string"},
                "line": {"type": "integer", "description": "1-based first line"},
                "lines": {"type": "integer", "description": "How many lines to select (default 1)"}
            }, "required": ["path"]}),
        ),
        (
            "start_change",
            "Call before you change a file: it tells teammates' AIs which functions you are on, so two AIs never \
             rewrite the same code. If another AI already has them you are told whose, and you work on something \
             else first. Instant and free.",
            json!({"type": "object", "properties": {
                "path": {"type": "string", "description": "The file you are about to change, relative to the project root"},
                "functions": {"type": "array", "items": {"type": "string"}, "description": "The functions or classes you will change; leave out for the whole file"}
            }, "required": ["path"]}),
        ),
        (
            "finish_change",
            "Call after you changed files: the editor finds the calls your change breaks elsewhere, runs the \
             project's tests, sends the files to the team (only once the tests pass, if the user chose that) and \
             frees the functions for other AIs. The answer says what broke and whether the tests passed, so you \
             can fix it and call this again.",
            json!({"type": "object", "properties": {
                "paths": {"type": "array", "items": {"type": "string"}, "description": "The files you changed, relative to the project root"}
            }, "required": ["paths"]}),
        ),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[gpui::test]
    fn the_provider_answers_only_while_registered(cx: &mut gpui::TestAppContext) {
        cx.update(|cx| {
            assert_eq!(current(cx), None);
            set_provider(cx, |_| Some("Session: Tiny Tasks".to_string()));
            assert_eq!(current(cx).as_deref(), Some("Session: Tiny Tasks"));
            set_provider(cx, |_| Some("   ".to_string()));
            assert_eq!(current(cx), None, "an empty picture is no picture");
            clear_provider(cx);
            assert_eq!(current(cx), None);
        });
    }
}
