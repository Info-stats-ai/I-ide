//! A small local MCP server, so external agents (Claude Code, Codex and any
//! agent that takes HTTP MCP servers) get I's editor use and team code search.
//!
//! It speaks MCP's streamable HTTP transport in its simplest form: each POST
//! carries one JSON-RPC message and gets one JSON reply. It listens only on
//! 127.0.0.1, on a port the OS picks, and refuses any request without the
//! bearer token handed to agents when their session starts. Tool calls are
//! passed to the editor (on its main thread) through `requests`.

use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::time::Duration;

use futures::channel::mpsc;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

/// One tool call waiting for the editor's answer: (output, is_error).
pub struct ToolCall {
    pub name: String,
    pub input: Value,
    pub reply: std::sync::mpsc::Sender<(String, bool)>,
}

pub struct Server {
    pub url: String,
    pub token: String,
    pub calls: mpsc::UnboundedReceiver<ToolCall>,
}

/// Tool calls that run longer than this answer with an error.
const CALL_TIMEOUT: Duration = Duration::from_secs(90);
/// Requests larger than this are refused.
const MAX_BODY: usize = 1024 * 1024;

const PROTOCOL_VERSIONS: &[&str] = &["2025-06-18", "2025-03-26", "2024-11-05"];

fn new_token() -> String {
    let mut hasher = Sha256::new();
    hasher.update(std::process::id().to_le_bytes());
    hasher.update(format!("{:?}", std::time::SystemTime::now()).as_bytes());
    hasher.update(format!("{:p}", &hasher).as_bytes());
    if let Ok(mut random) = std::fs::File::open("/dev/urandom") {
        let mut bytes = [0u8; 32];
        if random.read_exact(&mut bytes).is_ok() {
            hasher.update(bytes);
        }
    }
    hasher.finalize().iter().map(|byte| format!("{byte:02x}")).collect()
}

/// The port tried first, so the address stays the same between launches and
/// an agent set up once (Claude Code in a terminal, say) keeps working. Offset
/// by the user id, like the single-instance port.
fn preferred_port() -> u16 {
    #[cfg(unix)]
    let uid = {
        unsafe extern "C" {
            fn getuid() -> u32;
        }
        // SAFETY: getuid takes nothing, can't fail and has no side effects.
        unsafe { getuid() }
    };
    #[cfg(not(unix))]
    let uid = 0u32;
    47_737u16.wrapping_add((uid % 1000) as u16)
}

/// The token, kept in I's data folder (readable only by this user) so it
/// survives restarts; a fresh one if there's none yet.
fn saved_token(path: Option<&std::path::Path>) -> String {
    if let Some(path) = path
        && let Ok(saved) = std::fs::read_to_string(path)
        && saved.trim().len() == 64
    {
        return saved.trim().to_string();
    }
    let token = new_token();
    if let Some(path) = path {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).ok();
        }
        if std::fs::write(path, &token).is_ok() {
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600)).ok();
            }
        }
    }
    token
}

/// Starts the server on a background thread. `token_path` keeps the token
/// between launches; tests pass `None`.
pub fn start(tools: Vec<(&'static str, &'static str, Value)>, token_path: Option<&std::path::Path>) -> std::io::Result<Server> {
    let listener = TcpListener::bind(("127.0.0.1", preferred_port())).or_else(|_| TcpListener::bind("127.0.0.1:0"))?;
    let port = listener.local_addr()?.port();
    let token = saved_token(token_path);
    let (sender, calls) = mpsc::unbounded();
    let expected = format!("Bearer {token}");
    let tools: Vec<Value> = tools
        .into_iter()
        .map(|(name, description, schema)| json!({"name": name, "description": description, "inputSchema": schema}))
        .collect();
    std::thread::Builder::new().name("i-ide-mcp".into()).spawn(move || {
        for stream in listener.incoming().flatten() {
            let (sender, expected, tools) = (sender.clone(), expected.clone(), tools.clone());
            std::thread::spawn(move || {
                let _ = serve(stream, &expected, &tools, &sender);
            });
        }
    })?;
    Ok(Server { url: format!("http://127.0.0.1:{port}/mcp"), token, calls })
}

fn respond(stream: &mut TcpStream, status: &str, body: Option<&Value>) -> std::io::Result<()> {
    let body = body.map(|body| body.to_string()).unwrap_or_default();
    write!(
        stream,
        "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    )?;
    stream.flush()
}

fn serve(
    mut stream: TcpStream,
    expected: &str,
    tools: &[Value],
    sender: &mpsc::UnboundedSender<ToolCall>,
) -> std::io::Result<()> {
    stream.set_read_timeout(Some(Duration::from_secs(30)))?;
    let mut reader = BufReader::new(stream.try_clone()?);
    let mut request_line = String::new();
    reader.read_line(&mut request_line)?;
    let mut length = 0usize;
    let mut authorized = false;
    loop {
        let mut line = String::new();
        if reader.read_line(&mut line)? == 0 || line == "\r\n" || line == "\n" {
            break;
        }
        let Some((name, value)) = line.split_once(':') else { continue };
        let (name, value) = (name.trim().to_ascii_lowercase(), value.trim());
        match name.as_str() {
            "content-length" => length = value.parse().unwrap_or(0),
            "authorization" => authorized = value == expected,
            _ => {}
        }
    }
    let mut parts = request_line.split_whitespace();
    let (method, path) = (parts.next().unwrap_or_default(), parts.next().unwrap_or_default());
    if !authorized {
        return respond(&mut stream, "401 Unauthorized", None);
    }
    if path.split('?').next() != Some("/mcp") {
        return respond(&mut stream, "404 Not Found", None);
    }
    if method != "POST" {
        // No server-initiated stream: every answer comes back on its POST.
        return respond(&mut stream, "405 Method Not Allowed", None);
    }
    if length > MAX_BODY {
        return respond(&mut stream, "413 Payload Too Large", None);
    }
    let mut body = vec![0u8; length];
    reader.read_exact(&mut body)?;
    let Ok(message) = serde_json::from_slice::<Value>(&body) else {
        let error = json!({"jsonrpc": "2.0", "id": null, "error": {"code": -32700, "message": "Parse error"}});
        return respond(&mut stream, "400 Bad Request", Some(&error));
    };
    match handle(&message, tools, sender) {
        Some(reply) => respond(&mut stream, "200 OK", Some(&reply)),
        // A notification or a reply from the client: nothing to answer.
        None => respond(&mut stream, "202 Accepted", None),
    }
}

/// The JSON-RPC answer to one message, or `None` for a notification.
fn handle(message: &Value, tools: &[Value], sender: &mpsc::UnboundedSender<ToolCall>) -> Option<Value> {
    let id = message.get("id")?.clone();
    let method = message["method"].as_str().unwrap_or_default();
    let result = match method {
        "initialize" => {
            let asked = message["params"]["protocolVersion"].as_str().unwrap_or_default();
            let version = PROTOCOL_VERSIONS.iter().find(|known| **known == asked).copied().unwrap_or(PROTOCOL_VERSIONS[0]);
            json!({
                "protocolVersion": version,
                "capabilities": {"tools": {"listChanged": false}},
                "serverInfo": {"name": action_log::team_context::MCP_SERVER_NAME, "version": env!("CARGO_PKG_VERSION")},
                "instructions": "Editor use from the I editor: exact references, definitions, renames and diagnostics \
                                 from its language servers, and a search of the team's code. Prefer these over text search. \
                                 Other people and their AIs may be working in this project at the same time: call \
                                 start_change before you edit a file and finish_change when you are done, and act on \
                                 what finish_change says about broken calls and failing tests."
            })
        }
        "ping" => json!({}),
        "tools/list" => json!({"tools": tools}),
        "tools/call" => {
            let name = message["params"]["name"].as_str().unwrap_or_default().to_string();
            let input = message["params"]["arguments"].clone();
            let input = if input.is_null() { json!({}) } else { input };
            let (reply, answer) = std::sync::mpsc::channel();
            let (text, is_error) = if sender.unbounded_send(ToolCall { name, input, reply }).is_err() {
                ("The editor isn't answering tool calls right now.".to_string(), true)
            } else {
                answer
                    .recv_timeout(CALL_TIMEOUT)
                    .unwrap_or_else(|_| ("The editor took too long to answer.".to_string(), true))
            };
            json!({"content": [{"type": "text", "text": text}], "isError": is_error})
        }
        _ => {
            return Some(json!({"jsonrpc": "2.0", "id": id, "error": {"code": -32601, "message": format!("Unknown method {method}")}}));
        }
    };
    Some(json!({"jsonrpc": "2.0", "id": id, "result": result}))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn post(url: &str, token: &str, body: &str) -> (String, String) {
        let address = url.trim_start_matches("http://").split('/').next().unwrap().to_string();
        let mut stream = TcpStream::connect(address).unwrap();
        write!(
            stream,
            "POST /mcp HTTP/1.1\r\nHost: x\r\nAuthorization: Bearer {token}\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{body}",
            body.len()
        )
        .unwrap();
        let mut response = String::new();
        stream.read_to_string(&mut response).unwrap();
        let (head, body) = response.split_once("\r\n\r\n").unwrap();
        (head.lines().next().unwrap().to_string(), body.to_string())
    }

    #[test]
    fn answers_mcp_with_the_token_only() {
        let mut server = start(action_log::team_context::editor_tool_specs(), None).unwrap();

        let (status, _) = post(&server.url, "wrong", "{}");
        assert!(status.contains("401"));

        let (status, body) = post(&server.url, &server.token, r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-03-26"}}"#);
        assert!(status.contains("200"), "{status}");
        let reply: Value = serde_json::from_str(&body).unwrap();
        assert_eq!(reply["result"]["protocolVersion"], "2025-03-26");

        let (status, _) = post(&server.url, &server.token, r#"{"jsonrpc":"2.0","method":"notifications/initialized"}"#);
        assert!(status.contains("202"));

        let (_, body) = post(&server.url, &server.token, r#"{"jsonrpc":"2.0","id":2,"method":"tools/list"}"#);
        let reply: Value = serde_json::from_str(&body).unwrap();
        let names: Vec<&str> = reply["result"]["tools"].as_array().unwrap().iter().map(|tool| tool["name"].as_str().unwrap()).collect();
        assert!(names.contains(&"find_references") && names.contains(&"find_code"));
        assert!(names.contains(&"start_change") && names.contains(&"finish_change"));

        // A tool call goes to the editor and its answer comes back.
        let (url, token) = (server.url.clone(), server.token.clone());
        let editor = std::thread::spawn(move || {
            let call = futures::executor::block_on(futures::StreamExt::next(&mut server.calls)).unwrap();
            assert_eq!(call.name, "find_code");
            assert_eq!(call.input["query"], "cart total");
            call.reply.send(("- cart.py:12 `total(self)`".into(), false)).unwrap();
        });
        let (_, body) = post(
            &url,
            &token,
            r#"{"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"find_code","arguments":{"query":"cart total"}}}"#,
        );
        editor.join().unwrap();
        let reply: Value = serde_json::from_str(&body).unwrap();
        assert_eq!(reply["result"]["isError"], false);
        assert_eq!(reply["result"]["content"][0]["text"], "- cart.py:12 `total(self)`");
    }
}
