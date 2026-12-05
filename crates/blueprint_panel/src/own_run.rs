//! A cloud run on a machine the person owns (a rented EC2, a box under the
//! desk), reached over SSH. It has the shape of a run on Claude's machine: a
//! copy of the project goes there, the AI works on the copy, and what it
//! changed comes back to be kept or undone. What is different:
//!
//! - The copy's folder stays on the machine between runs, so what installs
//!   and builds left behind is still there and the next run starts warm.
//! - The AI is asked from this computer, with the person's own Claude key,
//!   which never leaves it; only its steps (a command, a file to write) are
//!   carried out on the machine.
//! - The machine needs nothing of ours: SSH, a shell, git and tar.

use super::cloud_run::{self, Outcome, Progress, RunRequest};
use anyhow::{Context as _, Result, anyhow, bail};
use futures::channel::mpsc;
use serde_json::{Value, json};
use std::io::Write as _;
use std::process::{Command, Stdio};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

const MESSAGES: &str = "https://api.anthropic.com/v1/messages";
const API_VERSION: &str = "2026-10-21";
/// The most times the AI is asked in one run.
const MOST_TURNS: usize = 150;
const MOST_ANSWER_TOKENS: u32 = 16_000;
/// How long one command may take on the machine.
const COMMAND_LIMIT: Duration = Duration::from_secs(15 * 60);
const QUICK: Duration = Duration::from_secs(60);
const TRANSFER_LIMIT: Duration = Duration::from_secs(20 * 60);
/// What the AI is shown of one command's output, and of one file.
const MOST_OUTPUT: usize = 30_000;
const MOST_FILE_BYTES: usize = 400_000;
const MOST_CHANGES_BYTES: usize = 300 * 1024 * 1024;

/// A machine the person owns, and the folder on it that holds this
/// project's copy.
#[derive(Clone, Debug, PartialEq)]
pub struct Machine {
    /// "user@host", or a name from the person's SSH settings. Empty for
    /// this computer itself, which only tests ask for.
    destination: String,
    port: Option<u16>,
    folder: String,
}

impl Machine {
    /// Reads "user@host", "user@host:2222" or a host's name. `None` for
    /// anything that SSH could take for an option or the machine for a
    /// command.
    pub fn parse(text: &str) -> Option<Self> {
        let text = text.trim();
        let (destination, port) = match text.rsplit_once(':') {
            Some((destination, port)) => (destination, Some(port.parse::<u16>().ok()?)),
            None => (text, None),
        };
        let plain = |part: &str| {
            !part.is_empty()
                && part.len() <= 120
                && !part.starts_with('-')
                && part.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_'))
        };
        let fine = match destination.split_once('@') {
            Some((user, host)) => plain(user) && plain(host),
            None => plain(destination),
        };
        fine.then(|| Self { destination: destination.to_string(), port, folder: "project".to_string() })
    }

    /// The same machine, with the folder this project's copy lives in:
    /// named after the project, and told apart from another project of the
    /// same name by where it is on this computer.
    pub fn for_project(mut self, root: &std::path::Path) -> Self {
        let name: String = root
            .file_name()
            .map(|name| name.to_string_lossy().to_string())
            .unwrap_or_default()
            .chars()
            .map(|c| if c.is_ascii_alphanumeric() || c == '-' || c == '_' { c } else { '-' })
            .take(40)
            .collect();
        let mark = &cloud_run::content_hash(root.to_string_lossy().as_bytes())[..8];
        self.folder = format!("{}-{mark}", if name.is_empty() { "project" } else { name.as_str() });
        self
    }

    /// As the person wrote it.
    pub fn name(&self) -> String {
        match self.port {
            Some(port) => format!("{}:{port}", self.destination),
            None if self.destination.is_empty() => "this computer".to_string(),
            None => self.destination.clone(),
        }
    }

    fn is_here(&self) -> bool {
        self.destination.is_empty()
    }

    #[cfg(test)]
    fn here(folder: &str) -> Self {
        Self { destination: String::new(), port: None, folder: folder.to_string() }
    }

    /// The command that runs `script` with the machine's shell.
    fn command(&self, script: &str) -> Command {
        if self.is_here() {
            let mut command = Command::new("sh");
            command.arg("-c").arg(script);
            return command;
        }
        let mut command = Command::new("ssh");
        // Never a question on the screen: a machine that wants a password
        // or isn't known yet is an error the person is told about.
        command.args(["-o", "BatchMode=yes", "-o", "ConnectTimeout=15", "-o", "ServerAliveInterval=30", "-o", "ServerAliveCountMax=4"]);
        // One connection for the whole run, not one per step.
        #[cfg(unix)]
        command.args(["-o", "ControlMaster=auto", "-o", "ControlPersist=90", "-o", "ControlPath=/tmp/i-machine-%C"]);
        if let Some(port) = self.port {
            command.arg("-p").arg(port.to_string());
        }
        // (For trying this against a machine set up just for a test.)
        if let Ok(more) = std::env::var("I_MACHINE_SSH_ARGS") {
            command.args(more.split_whitespace());
        }
        command.arg("--").arg(&self.destination).arg(format!("sh -c {}", quoted(script)));
        command
    }
}

/// `text` as one word for a shell, whatever is in it.
fn quoted(text: &str) -> String {
    format!("'{}'", text.replace('\'', r"'\''"))
}

struct Ran {
    code: i32,
    out: Vec<u8>,
    err: String,
    /// It was ended here: it took too long, or the run was stopped.
    cut_short: bool,
}

impl Ran {
    fn text(&self) -> String {
        String::from_utf8_lossy(&self.out).to_string()
    }

    fn ok(&self) -> bool {
        self.code == 0 && !self.cut_short
    }
}

/// Reads all of `from` on a thread of its own, keeping the first `most`
/// bytes where they can be looked at any time: the rest is read and
/// dropped, so whoever writes it is never left waiting.
fn read_most(mut from: impl std::io::Read + Send + 'static, most: usize) -> (Arc<std::sync::Mutex<Vec<u8>>>, std::sync::mpsc::Receiver<()>) {
    let kept = Arc::new(std::sync::Mutex::new(Vec::new()));
    let (done, ended) = std::sync::mpsc::channel();
    std::thread::spawn({
        let kept = kept.clone();
        move || {
            let mut part = [0u8; 16 * 1024];
            while let Ok(count) = from.read(&mut part) {
                if count == 0 {
                    break;
                }
                if let Ok(mut kept) = kept.lock() {
                    let room = most.saturating_sub(kept.len());
                    kept.extend_from_slice(&part[..count.min(room)]);
                }
            }
            done.send(()).ok();
        }
    });
    (kept, ended)
}

/// Runs `script` on the machine and waits for it, feeding it `input`.
/// Blocks: call it off the async threads.
fn run_blocking(machine: &Machine, script: &str, input: Option<Vec<u8>>, limit: Duration, most: usize, stop: &AtomicBool) -> Result<Ran> {
    let mut command = machine.command(script);
    command
        .stdin(if input.is_some() { Stdio::piped() } else { Stdio::null() })
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut child = command.spawn().context("this computer has no ssh command to reach the machine with")?;
    let writer = input.and_then(|bytes| {
        let mut stdin = child.stdin.take()?;
        Some(std::thread::spawn(move || {
            stdin.write_all(&bytes).ok();
        }))
    });
    let stdout = child.stdout.take().context("no output from ssh")?;
    let stderr = child.stderr.take().context("no output from ssh")?;
    let (out, out_ended) = read_most(stdout, most);
    let (err, err_ended) = read_most(stderr, 16 * 1024);
    let began = Instant::now();
    let mut cut_short = false;
    let status = loop {
        if let Some(status) = child.try_wait()? {
            break status;
        }
        if stop.load(Ordering::Relaxed) || began.elapsed() > limit {
            cut_short = true;
            child.kill().ok();
            break child.wait()?;
        }
        std::thread::sleep(Duration::from_millis(30));
    };
    drop(writer);
    // What it printed is all there once it has ended. Something it left
    // going in the background may hold the output open: that isn't waited for.
    out_ended.recv_timeout(Duration::from_secs(2)).ok();
    err_ended.recv_timeout(Duration::from_millis(300)).ok();
    let out = out.lock().map(|kept| kept.clone()).unwrap_or_default();
    let err = err.lock().map(|kept| String::from_utf8_lossy(&kept).trim().to_string()).unwrap_or_default();
    Ok(Ran { code: status.code().unwrap_or(-1), out, err, cut_short })
}

/// The machine for one run: where things are on it, and how to stop.
#[derive(Clone)]
struct On {
    machine: Machine,
    stop: Arc<AtomicBool>,
    /// The folder for this project on the machine, and inside it what was
    /// sent up, the project's copy, and what is handed back.
    base: String,
    up: String,
    project: String,
    out: String,
}

impl On {
    async fn sh(&self, script: &str, input: Option<Vec<u8>>, limit: Duration, most: usize) -> Result<Ran> {
        let (machine, stop, script) = (self.machine.clone(), self.stop.clone(), script.to_string());
        tokio::task::spawn_blocking(move || run_blocking(&machine, &script, input, limit, most, &stop)).await?
    }

    /// What every script on the machine starts with: where things are, for
    /// the helper and for whatever the AI runs.
    fn places(&self) -> String {
        format!("export I_UP={} I_PROJECT={} I_OUT={}; ", quoted(&self.up), quoted(&self.project), quoted(&self.out))
    }

    /// A file's whole address on the machine, when it is inside this
    /// project's folder there: the file steps never leave it.
    fn inside(&self, path: &str) -> Result<String> {
        let whole = if path.starts_with('/') { path.to_string() } else { format!("{}/{path}", self.project) };
        let mut parts: Vec<&str> = Vec::new();
        for part in whole.split('/') {
            match part {
                "" | "." => {}
                ".." => bail!("{path} is outside the project's folder on the machine"),
                part => parts.push(part),
            }
        }
        let whole = format!("/{}", parts.join("/"));
        if !whole.starts_with(&format!("{}/", self.base)) {
            bail!("{path} is outside the project's folder on the machine");
        }
        Ok(whole)
    }

    async fn read(&self, file: &str, most: usize) -> Result<Vec<u8>> {
        let ran = self.sh(&format!("cat {}", quoted(file)), None, QUICK, most).await?;
        if !ran.ok() {
            bail!("{}", if ran.err.is_empty() { "the file couldn't be read".to_string() } else { cloud_run::first_line(&ran.err, 200) });
        }
        Ok(ran.out)
    }

    async fn write(&self, file: &str, content: Vec<u8>, limit: Duration) -> Result<()> {
        let folder = file.rsplit_once('/').map_or("/", |(folder, _)| folder);
        let ran = self.sh(&format!("mkdir -p {} && cat > {}", quoted(folder), quoted(file)), Some(content), limit, 4096).await?;
        if !ran.ok() {
            bail!("{}", if ran.err.is_empty() { "the file couldn't be written".to_string() } else { cloud_run::first_line(&ran.err, 200) });
        }
        Ok(())
    }

    /// Ends what a command that was cut short left running on the machine.
    async fn end_command(&self) {
        if self.machine.is_here() {
            return;
        }
        let script = format!("group=$(cat {0}/command.group 2>/dev/null) && [ -n \"$group\" ] && kill -TERM -- \"-$group\" 2>/dev/null; true", quoted(&self.base));
        let (machine, script) = (self.machine.clone(), script);
        tokio::task::spawn_blocking(move || run_blocking(&machine, &script, None, QUICK, 1024, &AtomicBool::new(false))).await.ok();
    }

    /// Carries out one step the AI asked for. The text is what the AI is
    /// told; the flag says it went wrong.
    async fn step(&self, name: &str, input: &Value) -> (String, bool) {
        let done = match name {
            "bash" => self.run_command(input["command"].as_str().unwrap_or_default()).await,
            "read" => self.read_file(input["file_path"].as_str().unwrap_or_default()).await,
            "write" => self.write_file(input["file_path"].as_str().unwrap_or_default(), input["content"].as_str().unwrap_or_default()).await,
            "edit" => {
                self.edit_file(
                    input["file_path"].as_str().unwrap_or_default(),
                    input["old_string"].as_str().unwrap_or_default(),
                    input["new_string"].as_str().unwrap_or_default(),
                )
                .await
            }
            other => Err(anyhow!("there is no step called {other}")),
        };
        match done {
            Ok(text) => (text, false),
            Err(error) => (format!("{error:#}"), true),
        }
    }

    async fn run_command(&self, command: &str) -> Result<String> {
        if command.trim().is_empty() {
            bail!("no command was given");
        }
        // The command's group is written down first, so everything it
        // started can be ended if it is cut short.
        let script = format!(
            "{places}mkdir -p {base}; ps -o pgid= -p $$ 2>/dev/null | tr -d ' ' > {base}/command.group; cd {project} 2>/dev/null || cd {base}; {{ sh -c {command}; }} 2>&1",
            places = self.places(),
            base = quoted(&self.base),
            project = quoted(&self.project),
            command = quoted(command),
        );
        let ran = self.sh(&script, None, COMMAND_LIMIT, MOST_OUTPUT * 2).await?;
        let mut text = shortened(&ran.text(), MOST_OUTPUT);
        if ran.cut_short {
            self.end_command().await;
            text.push_str(&format!("\n[stopped: it was still going after {} minutes]", COMMAND_LIMIT.as_secs() / 60));
        } else if ran.code != 0 {
            if !ran.err.is_empty() && text.trim().is_empty() {
                text.push_str(&ran.err);
            }
            text.push_str(&format!("\n[exit code {}]", ran.code));
        }
        Ok(if text.trim().is_empty() { "(no output)".to_string() } else { text })
    }

    async fn read_file(&self, path: &str) -> Result<String> {
        let file = self.inside(path)?;
        let bytes = self.read(&file, MOST_FILE_BYTES + 1).await?;
        let cut = bytes.len() > MOST_FILE_BYTES;
        let mut text = String::from_utf8_lossy(&bytes[..bytes.len().min(MOST_FILE_BYTES)]).to_string();
        if cut {
            text.push_str("\n[the file goes on: only its start is shown]");
        }
        Ok(text)
    }

    async fn write_file(&self, path: &str, content: &str) -> Result<String> {
        let file = self.inside(path)?;
        self.write(&file, content.as_bytes().to_vec(), QUICK).await?;
        Ok(format!("Wrote {path}."))
    }

    async fn edit_file(&self, path: &str, old: &str, new: &str) -> Result<String> {
        let file = self.inside(path)?;
        let before = String::from_utf8(self.read(&file, 5 * 1024 * 1024).await?).map_err(|_| anyhow!("{path} isn't a text file"))?;
        let after = edited(&before, old, new)?;
        self.write(&file, after.into_bytes(), QUICK).await?;
        Ok(format!("Changed {path}."))
    }
}

/// `text` with the one place that reads `old` reading `new`.
fn edited(text: &str, old: &str, new: &str) -> Result<String> {
    if old.is_empty() {
        bail!("old_string is empty: say which text to replace");
    }
    match text.matches(old).count() {
        0 => bail!("old_string isn't in the file: read the file again and copy the text exactly"),
        1 => Ok(text.replacen(old, new, 1)),
        times => bail!("old_string is in the file {times} times: include more of the text around it, so that it is there once"),
    }
}

/// The start and the end of a long output, with a note where the middle
/// was left out.
fn shortened(text: &str, most: usize) -> String {
    if text.chars().count() <= most {
        return text.to_string();
    }
    let head: String = text.chars().take(most * 2 / 3).collect();
    let tail: Vec<char> = text.chars().rev().take(most / 3).collect();
    format!("{head}\n[... the middle of the output is left out ...]\n{}", tail.into_iter().rev().collect::<String>())
}

/// What the AI is told about working on the person's own machine: the
/// cloud run's instructions, with this machine's folders, without the parts
/// that need what only Claude's machine comes with (a browser to record).
fn instructions(on: &On) -> String {
    let all = cloud_run::INSTRUCTIONS;
    let (head, rest) = all.split_once("When your change is something a person would see in a browser").unwrap_or((all, ""));
    let tail = rest.find("Last, always").map_or("", |at| &rest[at..]);
    format!("{head}{tail}")
        .replace(
            "This machine reaches package sites (pip, npm, cargo and the like) and nothing else on the internet.",
            "This machine is the person's own and it stays as you leave it: keep to the project's folder, and never \
             change or remove anything else on it.",
        )
        .replace("/mnt/session/uploads", &on.up)
        .replace("/mnt/session/outputs", &on.out)
        .replace("/workspace/project", &on.project)
}

fn tools() -> Value {
    let file = json!({"type": "string", "description": "The file, from the project's folder (shop/cart.py) or with its whole address."});
    json!([
        {
            "name": "bash",
            "description": "Runs a shell command on the machine, starting in the project's folder. Gives back what it printed and, when it failed, its exit code. Something started in the background has to send its output elsewhere (>/dev/null 2>&1 &), or the step waits for it.",
            "input_schema": {"type": "object", "properties": {"command": {"type": "string"}}, "required": ["command"]}
        },
        {
            "name": "read",
            "description": "Reads a text file.",
            "input_schema": {"type": "object", "properties": {"file_path": file}, "required": ["file_path"]}
        },
        {
            "name": "write",
            "description": "Writes a whole file, making its folders. For a new file, or to replace all of one.",
            "input_schema": {"type": "object", "properties": {"file_path": file, "content": {"type": "string"}}, "required": ["file_path", "content"]}
        },
        {
            "name": "edit",
            "description": "Replaces one piece of a file's text with another. old_string has to be in the file exactly once, character for character.",
            "input_schema": {
                "type": "object",
                "properties": {"file_path": file, "old_string": {"type": "string"}, "new_string": {"type": "string"}},
                "required": ["file_path", "old_string", "new_string"]
            }
        }
    ])
}

/// What the tokens of one answer cost at these prices per million: a cache
/// write costs a quarter more than a new token in, a cache read a tenth.
fn cost_usd(usage: &Value, (into, out): (f64, f64)) -> f64 {
    let count = |name: &str| usage[name].as_u64().unwrap_or(0) as f64;
    (count("input_tokens") * into
        + count("cache_creation_input_tokens") * into * 1.25
        + count("cache_read_input_tokens") * into * 0.1
        + count("output_tokens") * out)
        / 1_000_000.0
}

/// One request to Claude: everything said so far, and the answer. The last
/// thing said is marked to be remembered, so a long run pays for each step
/// once and not again with every later one.
fn request_body(model: &str, system: &str, said: &[Value]) -> Value {
    let mut messages = said.to_vec();
    if let Some(last) = messages.last_mut().and_then(|message| message["content"].as_array_mut()).and_then(|blocks| blocks.last_mut()) {
        last["cache_control"] = json!({"type": "ephemeral"});
    }
    json!({
        "model": model,
        "max_tokens": MOST_ANSWER_TOKENS,
        "system": [{"type": "text", "text": system, "cache_control": {"type": "ephemeral"}}],
        "tools": tools(),
        "messages": messages,
    })
}

async fn ask(client: &reqwest::Client, claude: &str, key: &str, body: &Value) -> Result<Value> {
    let mut wait = Duration::from_secs(2);
    for attempt in 0..5 {
        let sent = client
            .post(claude)
            .header("x-api-key", key)
            .header("anthropic-version", API_VERSION)
            .timeout(Duration::from_secs(600))
            .json(body)
            .send()
            .await;
        let response = match sent {
            Ok(response) => response,
            Err(_) if attempt < 4 => {
                tokio::time::sleep(wait).await;
                wait *= 2;
                continue;
            }
            Err(error) => return Err(anyhow!("Claude couldn't be reached: {}", error.without_url())),
        };
        let status = response.status().as_u16();
        if response.status().is_success() {
            return Ok(response.json().await?);
        }
        // Busy or over a limit for the moment: wait and ask again.
        if matches!(status, 429 | 500 | 502 | 503 | 529) && attempt < 4 {
            tokio::time::sleep(wait).await;
            wait *= 2;
            continue;
        }
        let answer: Value = response.json().await.unwrap_or_default();
        let message = answer["error"]["message"].as_str().unwrap_or("no reason given");
        return Err(match status {
            401 => anyhow!("Claude didn't accept the key. Check your Claude key in settings."),
            429 => anyhow!("Claude is busy or your key is at its limit. Try again in a minute."),
            _ => anyhow!("Claude answered {status}: {message}"),
        });
    }
    bail!("Claude couldn't be reached")
}

/// Why the machine couldn't be used, in words for the person.
fn unreachable(machine: &Machine, ran: &Ran) -> anyhow::Error {
    let said = ran.err.lines().last().unwrap_or_default().trim().to_string();
    let lower = said.to_lowercase();
    let name = machine.name();
    if lower.contains("host key verification failed") {
        anyhow!("This computer hasn't met {name} yet. Connect to it once in a terminal (ssh {name}) and say yes, then send this again.")
    } else if lower.contains("permission denied") {
        anyhow!("{name} wants a password. Set up an SSH key for it, so that \"ssh {name}\" in a terminal gets in without asking, then send this again.")
    } else if said.is_empty() {
        anyhow!("{name} didn't answer.")
    } else {
        anyhow!("Couldn't reach {name}: {said}")
    }
}

/// Runs one task on the person's own machine, start to hand-back, telling
/// `progress` what to show. Dropping the `progress` receiver stops the run.
pub async fn run(request: RunRequest, machine: Machine, progress: mpsc::UnboundedSender<Progress>) -> Result<Outcome> {
    run_asking(request, machine, progress, MESSAGES).await
}

/// As `run`, asking Claude at `claude` (a test's stand-in for it).
async fn run_asking(request: RunRequest, machine: Machine, progress: mpsc::UnboundedSender<Progress>, claude: &str) -> Result<Outcome> {
    let started = Instant::now();
    let name = machine.name();
    let say = |text: String| {
        progress.unbounded_send(Progress::Status(text)).ok();
    };
    let stop = Arc::new(AtomicBool::new(false));
    // Stopping the run ends whatever is going on the machine for it.
    let watch = tokio::spawn({
        let (progress, stop) = (progress.clone(), stop.clone());
        async move {
            while !progress.is_closed() {
                tokio::time::sleep(Duration::from_millis(250)).await;
            }
            stop.store(true, Ordering::Relaxed);
        }
    });
    let outcome = run_on(&request, &machine, &progress, &stop, started, &say, claude).await;
    watch.abort();
    log::info!("I cloud run: on {name}: {}", if outcome.is_ok() { "done" } else { "ended early" });
    outcome
}

async fn run_on(
    request: &RunRequest,
    machine: &Machine,
    progress: &mpsc::UnboundedSender<Progress>,
    stop: &Arc<AtomicBool>,
    started: Instant,
    say: &impl Fn(String),
    claude: &str,
) -> Result<Outcome> {
    let name = machine.name();
    say(format!("Reaching {name}…"));
    let first = tokio::task::spawn_blocking({
        let (machine, stop) = (machine.clone(), stop.clone());
        move || {
            run_blocking(&machine, "printf '%s\\n' \"$HOME\"; command -v git >/dev/null 2>&1 && command -v tar >/dev/null 2>&1 && echo has-tools", None, QUICK, 4096, &stop)
        }
    })
    .await??;
    if !first.ok() {
        return Err(unreachable(machine, &first));
    }
    let hello = first.text();
    let home = hello.lines().next().unwrap_or_default().trim().trim_end_matches('/').to_string();
    if !home.starts_with('/') {
        bail!("{name} didn't say where its home folder is.");
    }
    if !hello.contains("has-tools") {
        bail!("{name} needs git and tar. Install them there, then send this again.");
    }
    let base = format!("{home}/.i-machine/{}", machine.folder);
    let on = On {
        machine: machine.clone(),
        stop: stop.clone(),
        up: format!("{base}/uploads"),
        project: format!("{base}/project"),
        out: format!("{base}/outputs"),
        base,
    };
    log::info!("I cloud run: on {name}, in {}; reached {} ms after the ask", on.base, started.elapsed().as_millis());

    // One run at a time in a project's copy. (A lock nobody took off for
    // five hours is one a crash left.)
    let lock = quoted(&format!("{}/lock", on.base));
    let locked = on
        .sh(
            &format!(
                "mkdir -p {base} && if mkdir {lock} 2>/dev/null; then echo free; elif [ -n \"$(find {lock} -maxdepth 0 -mmin +300 2>/dev/null)\" ]; then touch {lock}; echo free; else echo busy; fi",
                base = quoted(&on.base)
            ),
            None,
            QUICK,
            1024,
        )
        .await?;
    if !locked.text().contains("free") {
        bail!("Another run is working in this project's copy on {name}. Wait for it, or stop it first.");
    }
    let tidy = Tidy { on: on.clone() };

    say(format!("Sending the project to {name}…"));
    let fresh = format!("mkdir -p {up} {out} && rm -rf {out}/* {up}/replay.json", up = quoted(&on.up), out = quoted(&on.out));
    if !on.sh(&fresh, None, QUICK, 1024).await?.ok() {
        bail!("The project's folder couldn't be made on {name}.");
    }
    on.write(&format!("{}/project.tgz", on.up), request.archive.clone(), TRANSFER_LIMIT).await.context("the project didn't get to the machine")?;
    on.write(&format!("{}/i-cloud.sh", on.up), cloud_run::HELPER.as_bytes().to_vec(), QUICK).await?;
    if !request.replay.is_empty() {
        let replay = serde_json::to_vec(&cloud_run::replay_file(&request.replay))?;
        on.write(&format!("{}/replay.json", on.up), replay, QUICK).await?;
    }
    log::info!("I cloud run: the project was on {name} {} ms after the ask", started.elapsed().as_millis());

    let client = reqwest::Client::builder().connect_timeout(Duration::from_secs(20)).build()?;
    let system = instructions(&on);
    let project_prefix = format!("{}/", on.project);
    let mut said = vec![json!({"role": "user", "content": [{"type": "text", "text": request.task}]})];
    let mut outcome = Outcome::default();
    let mut spent = 0.0;
    let mut last_words = String::new();
    let mut wrapping_up = false;
    say(format!("Working on {name}…"));
    for turn in 0..MOST_TURNS {
        if stop.load(Ordering::Relaxed) {
            bail!("stopped");
        }
        if started.elapsed() > cloud_run::LONGEST_RUN {
            outcome.trouble = Some("It was stopped after four hours.".to_string());
            break;
        }
        let answer = ask(&client, claude, &request.api_key, &request_body(&request.model, &system, &said)).await?;
        if let Some(prices) = request.prices {
            spent += cost_usd(&answer["usage"], prices);
        }
        let blocks = answer["content"].as_array().cloned().unwrap_or_default();
        said.push(json!({"role": "assistant", "content": blocks}));
        let mut results = Vec::new();
        for block in &blocks {
            match block["type"].as_str() {
                Some("text") => {
                    let text = block["text"].as_str().unwrap_or_default().trim();
                    if !text.is_empty() {
                        last_words = text.to_string();
                        progress.unbounded_send(Progress::Said(text.to_string())).ok();
                    }
                }
                Some("tool_use") => {
                    let (tool, id) = (block["name"].as_str().unwrap_or_default(), block["id"].as_str().unwrap_or_default());
                    // Shown with the file's whole address, as a step on
                    // Claude's machine is, so both read the same.
                    let mut shown = block["input"].clone();
                    if let Some(path) = shown["file_path"].as_str()
                        && let Ok(whole) = on.inside(path)
                    {
                        shown["file_path"] = Value::String(whole);
                    }
                    if let Some((tool, detail, path, wrote)) = cloud_run::describe_step(&project_prefix, tool, &shown) {
                        progress.unbounded_send(Progress::Step { tool, detail, path, wrote }).ok();
                    }
                    let (text, failed) = on.step(tool, &block["input"]).await;
                    if stop.load(Ordering::Relaxed) {
                        bail!("stopped");
                    }
                    results.push(json!({"type": "tool_result", "tool_use_id": id, "content": text, "is_error": failed}));
                }
                _ => {}
            }
        }
        let over = request.prices.is_some() && spent * 100.0 >= request.cap_cents as f64;
        let reason = answer["stop_reason"].as_str().unwrap_or_default();
        if reason == "refusal" {
            outcome.trouble = Some("Claude declined this task.".to_string());
            break;
        }
        if !results.is_empty() {
            // Every step asked for is answered, whatever else is said.
            if over && wrapping_up && spent * 100.0 >= (request.cap_cents + cloud_run::HAND_BACK_ALLOWANCE_CENTS) as f64 {
                break;
            }
            if over && !wrapping_up {
                // At the cap: it is told to wrap up, along with what its
                // last steps gave.
                wrapping_up = true;
                outcome.stopped_at_cap = true;
                results.push(json!({"type": "text", "text": cloud_run::WRAP_UP}));
            }
            said.push(json!({"role": "user", "content": results}));
        } else if matches!(reason, "pause_turn" | "max_tokens") {
            said.push(json!({"role": "user", "content": [{"type": "text", "text": "Go on."}]}));
        } else {
            break;
        }
        if turn + 1 == MOST_TURNS {
            outcome.trouble = Some("It was stopped after a great many steps.".to_string());
        }
    }

    say("Bringing the changes back…".to_string());
    let look = |file: &str| format!("{}/{file}", on.out);
    let mut handed_back = on.read(&look("handed-back.txt"), 200).await.ok();
    if handed_back.is_none() {
        // The AI didn't get to the hand-back: do it for it, so the work it
        // did isn't lost.
        let finish = format!("{}sh {}/i-cloud.sh finish", on.places(), quoted(&on.up));
        on.sh(&finish, None, QUICK * 5, 4096).await.ok();
        handed_back = on.read(&look("handed-back.txt"), 200).await.ok();
        if handed_back.is_none() && outcome.trouble.is_none() {
            outcome.trouble = Some(format!("{name} stopped without handing its work back."));
        }
    }
    let counts: Vec<usize> =
        String::from_utf8_lossy(&handed_back.unwrap_or_default()).split_whitespace().filter_map(|count| count.parse().ok()).collect();
    log::info!("I cloud run: handed back {counts:?} from {name}");
    outcome.summary = match on.read(&look("summary.md"), 200_000).await {
        Ok(bytes) if !bytes.is_empty() => String::from_utf8_lossy(&bytes).trim().to_string(),
        _ => last_words,
    };
    if let Ok(bytes) = on.read(&look("deleted.txt"), 2_000_000).await {
        outcome.deleted = String::from_utf8_lossy(&bytes)
            .lines()
            .map(str::trim)
            .filter(|path| !path.is_empty() && !path.split('/').any(|part| part == ".."))
            .map(str::to_string)
            .collect();
    }
    if let Ok(bytes) = on.read(&look("checks.tsv"), 2_000_000).await {
        outcome.checks = cloud_run::read_checks(&String::from_utf8_lossy(&bytes));
    }
    if counts.first().copied().unwrap_or(0) > 0 {
        let fetched = on.sh(&format!("cat {}", quoted(&look("changes.tgz"))), None, TRANSFER_LIMIT, MOST_CHANGES_BYTES).await?;
        if !fetched.ok() {
            bail!("The changed files didn't come back from {name}.");
        }
        let archive = fetched.out;
        outcome.changed = tokio::task::spawn_blocking(move || cloud_run::unpack_changes(&archive)).await??;
    }
    outcome.cost_usd = request.prices.map(|_| spent);
    outcome.seconds = started.elapsed().as_secs();
    outcome.on = Some(name);
    drop(tidy);
    Ok(outcome)
}

/// What a run leaves on the machine is the project's copy and nothing
/// else: what was sent up, what was handed back and the lock all go,
/// however the run ends.
struct Tidy {
    on: On,
}

impl Drop for Tidy {
    fn drop(&mut self) {
        let on = self.on.clone();
        std::thread::spawn(move || {
            let script = format!(
                "rm -rf {up} {out} {base}/command.group; rmdir {base}/lock 2>/dev/null; true",
                base = quoted(&on.base),
                up = quoted(&on.up),
                out = quoted(&on.out),
            );
            run_blocking(&on.machine, &script, None, QUICK, 1024, &AtomicBool::new(false)).ok();
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_machine_s_address_is_taken_only_when_it_is_plainly_one() {
        let machine = Machine::parse(" ubuntu@ec2-3-91-0-1.compute-1.amazonaws.com ").unwrap();
        assert_eq!(machine.name(), "ubuntu@ec2-3-91-0-1.compute-1.amazonaws.com");
        assert_eq!(Machine::parse("dev@10.0.0.7:2222").unwrap().name(), "dev@10.0.0.7:2222");
        assert_eq!(Machine::parse("buildbox").unwrap().name(), "buildbox");
        // Nothing SSH could take for an option, and nothing with room for a command.
        for bad in ["", "-oProxyCommand=evil", "me@-host", "me@host; rm -rf ~", "me@host name", "me@host:port", "a@b@c", "me@$(id)", "me@host:99999"] {
            assert_eq!(Machine::parse(bad), None, "{bad}");
        }
        let args: Vec<String> = Machine::parse("dev@box:2222").unwrap().command("echo 'hi'").get_args().map(|arg| arg.to_string_lossy().to_string()).collect();
        assert!(args.windows(2).any(|pair| pair == ["-o", "BatchMode=yes"]));
        assert!(args.windows(2).any(|pair| pair == ["-p", "2222"]));
        assert_eq!(&args[args.len() - 3..], ["--", "dev@box", r"sh -c 'echo '\''hi'\'''"]);
    }

    #[test]
    fn a_project_gets_a_folder_of_its_own_on_the_machine() {
        let machine = Machine::parse("dev@box").unwrap();
        let shop = machine.clone().for_project(std::path::Path::new("/Users/me/work/shop front"));
        let other = machine.for_project(std::path::Path::new("/Users/me/old/shop front"));
        assert!(shop.folder.starts_with("shop-front-"));
        assert_ne!(shop.folder, other.folder);
        assert!(shop.folder.chars().all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_'));
    }

    #[test]
    fn an_edit_changes_the_one_place_it_names() {
        assert_eq!(edited("a = 1\nb = 2\n", "b = 2", "b = 3").unwrap(), "a = 1\nb = 3\n");
        assert!(edited("a = 1\n", "c = 9", "c = 0").unwrap_err().to_string().contains("isn't in the file"));
        assert!(edited("x\nx\n", "x", "y").unwrap_err().to_string().contains("2 times"));
        assert!(edited("x", "", "y").is_err());
        assert_eq!(shortened("short", 100), "short");
        let long = shortened(&("a".repeat(50) + &"z".repeat(50)), 30);
        assert!(long.starts_with("aaaa") && long.ends_with("zzzz") && long.contains("left out"));
    }

    #[test]
    fn a_run_s_cost_counts_what_was_remembered_for_less() {
        let usage = json!({"input_tokens": 1000, "cache_creation_input_tokens": 2000, "cache_read_input_tokens": 100_000, "output_tokens": 500});
        let cost = cost_usd(&usage, (2.0, 10.0));
        assert!((cost - (0.002 + 0.005 + 0.02 + 0.005)).abs() < 1e-9, "{cost}");
        let body = request_body("claude-sonnet-5-5", "Be useful.", &[json!({"role": "user", "content": [{"type": "text", "text": "hi"}]})]);
        assert_eq!(body["messages"][0]["content"][0]["cache_control"]["type"], "ephemeral");
        assert_eq!(body["system"][0]["cache_control"]["type"], "ephemeral");
        assert!(body.get("temperature").is_none());
        assert_eq!(body["tools"].as_array().unwrap().len(), 4);
    }

    fn here(folder: &std::path::Path) -> On {
        let base = folder.to_string_lossy().to_string();
        On {
            machine: Machine::here("test"),
            stop: Arc::new(AtomicBool::new(false)),
            up: format!("{base}/uploads"),
            project: format!("{base}/project"),
            out: format!("{base}/outputs"),
            base,
        }
    }

    #[test]
    fn the_ai_is_told_this_machine_s_folders_and_nothing_about_a_browser() {
        let kept = tempfile::tempdir().unwrap();
        let on = here(kept.path());
        let told = instructions(&on);
        assert!(told.contains(&format!("sh {}/i-cloud.sh start", on.up)) && told.contains(&on.project) && told.contains(&format!("{}/summary.md", on.out)));
        assert!(!told.contains("/mnt/session") && !told.contains("/workspace/project") && !told.contains("i-show.py"));
        assert!(told.contains("the person's own") && told.contains("Last, always"));
    }

    #[test]
    fn file_steps_stay_inside_the_project_s_folder() {
        let kept = tempfile::tempdir().unwrap();
        let on = here(kept.path());
        assert_eq!(on.inside("shop/cart.py").unwrap(), format!("{}/shop/cart.py", on.project));
        assert_eq!(on.inside(&format!("{}/summary.md", on.out)).unwrap(), format!("{}/summary.md", on.out));
        assert!(on.inside("../../etc/passwd").is_err());
        assert!(on.inside("/etc/passwd").is_err());
        assert!(on.inside(&format!("{}/../other", on.project)).is_err());
    }

    /// The whole trip on this computer standing in for the machine: the
    /// project goes up, steps are carried out, what changed comes back, and
    /// the copy's folder is still there for the next run, which starts warm.
    #[test]
    fn a_run_s_steps_and_its_hand_back_work_on_a_machine() {
        let runtime = tokio::runtime::Builder::new_multi_thread().enable_all().build().unwrap();
        let project = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(project.path().join("shop")).unwrap();
        std::fs::write(project.path().join("shop/cart.py"), "TOTAL = 0\n").unwrap();
        std::fs::write(project.path().join("README.md"), "Shop\n").unwrap();
        let packed = cloud_run::pack_project(project.path(), &|_| false).unwrap();
        let machine_folder = tempfile::tempdir().unwrap();
        let on = here(machine_folder.path());
        runtime.block_on(async {
            on.write(&format!("{}/project.tgz", on.up), packed.archive.clone(), QUICK).await.unwrap();
            on.write(&format!("{}/i-cloud.sh", on.up), cloud_run::HELPER.as_bytes().to_vec(), QUICK).await.unwrap();
            let start = format!("sh {}/i-cloud.sh start", on.up);
            let (said, failed) = on.step("bash", &json!({"command": start})).await;
            assert!(!failed && said.contains("Project ready"), "{said}");

            let (text, failed) = on.step("read", &json!({"file_path": "shop/cart.py"})).await;
            assert_eq!((text.as_str(), failed), ("TOTAL = 0\n", false));
            let (_, failed) = on.step("edit", &json!({"file_path": "shop/cart.py", "old_string": "TOTAL = 0", "new_string": "TOTAL = 5"})).await;
            assert!(!failed);
            let (_, failed) = on.step("write", &json!({"file_path": "shop/new/desk.py", "content": "print('hi')\n"})).await;
            assert!(!failed);
            let (text, failed) = on.step("edit", &json!({"file_path": "shop/cart.py", "old_string": "nothing like it", "new_string": "x"})).await;
            assert!(failed && text.contains("isn't in the file"), "{text}");
            let (text, failed) = on.step("write", &json!({"file_path": "../../outside.txt", "content": "no"})).await;
            assert!(failed && text.contains("outside"), "{text}");
            let (text, _) = on.step("bash", &json!({"command": "rm README.md; mkdir -p node_modules && echo kept > node_modules/warm; echo done; exit 3"})).await;
            assert!(text.contains("done") && text.contains("[exit code 3]"), "{text}");
            let check = format!("sh {}/i-cloud.sh check 'grep -q 5 shop/cart.py'", on.up);
            let (text, _) = on.step("bash", &json!({"command": check})).await;
            assert!(!text.contains("exit code"), "{text}");

            let finish = format!("sh {}/i-cloud.sh finish", on.up);
            let (text, failed) = on.step("bash", &json!({"command": finish})).await;
            assert!(!failed && text.contains("Handed back: 2 changed, 1 removed"), "{text}");
            let changes = on.read(&format!("{}/changes.tgz", on.out), 1_000_000).await.unwrap();
            let mut changed = cloud_run::unpack_changes(&changes).unwrap();
            changed.sort();
            assert_eq!(changed, vec![("shop/cart.py".to_string(), b"TOTAL = 5\n".to_vec()), ("shop/new/desk.py".to_string(), b"print('hi')\n".to_vec())]);
            assert_eq!(String::from_utf8(on.read(&format!("{}/deleted.txt", on.out), 1000).await.unwrap()).unwrap().trim(), "README.md");
            assert_eq!(cloud_run::read_checks(&String::from_utf8(on.read(&format!("{}/checks.tsv", on.out), 1000).await.unwrap()).unwrap())[0].1, 0);

            // The next run: the project as it is on the person's computer
            // again, with what the last run's installs left still there.
            let (said, failed) = on.step("bash", &json!({"command": format!("sh {}/i-cloud.sh start", on.up)})).await;
            assert!(!failed && said.contains("Project ready"), "{said}");
            let (text, _) = on.step("bash", &json!({"command": "cat shop/cart.py README.md node_modules/warm; ls shop"})).await;
            assert!(text.contains("TOTAL = 0") && text.contains("Shop") && text.contains("kept") && !text.contains("new"), "{text}");
        });
    }

    /// A stand-in for Claude: answers each request with the next scripted
    /// answer and keeps what it was asked.
    fn stand_in_for_claude(answers: Vec<Value>) -> (String, Arc<std::sync::Mutex<Vec<(String, Value)>>>) {
        use std::io::{BufRead as _, BufReader, Read as _};
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let address = format!("http://{}/v1/messages", listener.local_addr().unwrap());
        let asked = Arc::new(std::sync::Mutex::new(Vec::new()));
        std::thread::spawn({
            let asked = asked.clone();
            move || {
                let mut answers = answers.into_iter();
                for stream in listener.incoming() {
                    let Ok(mut stream) = stream else { break };
                    let mut reader = BufReader::new(stream.try_clone().unwrap());
                    let (mut length, mut key) = (0usize, String::new());
                    loop {
                        let mut line = String::new();
                        if reader.read_line(&mut line).unwrap_or(0) == 0 || line == "\r\n" {
                            break;
                        }
                        let lower = line.to_ascii_lowercase();
                        if let Some(value) = lower.strip_prefix("content-length:") {
                            length = value.trim().parse().unwrap_or(0);
                        }
                        if lower.starts_with("x-api-key:") {
                            key = line[10..].trim().to_string();
                        }
                    }
                    let mut body = vec![0u8; length];
                    reader.read_exact(&mut body).ok();
                    asked.lock().unwrap().push((key, serde_json::from_slice(&body).unwrap_or_default()));
                    let answer = answers.next().unwrap_or_else(|| json!({"content": [{"type": "text", "text": "Nothing more."}], "stop_reason": "end_turn"}));
                    let answer = answer.to_string();
                    write!(stream, "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{answer}", answer.len()).ok();
                }
            }
        });
        (address, asked)
    }

    /// One whole run on `machine`, with a stand-in for Claude that asks for
    /// the steps a real one would: start, change a file, check, sum up, hand
    /// back. What it leaves on the machine is checked too.
    fn a_whole_run_on(machine: Machine) {
        let runtime = tokio::runtime::Builder::new_multi_thread().enable_all().build().unwrap();
        let still = AtomicBool::new(false);
        let home = run_blocking(&machine, "printf '%s' \"$HOME\"", None, QUICK, 4096, &still).unwrap();
        assert!(home.ok(), "the machine is reached: {}", home.err);
        let base = format!("{}/.i-machine/{}", home.text().trim(), machine.folder);
        let (up, out) = (format!("{base}/uploads"), format!("{base}/outputs"));
        let step = |id: &str, name: &str, input: Value| json!({"type": "tool_use", "id": id, "name": name, "input": input});
        let usage = json!({"input_tokens": 1000, "output_tokens": 100, "cache_read_input_tokens": 5000});
        let answers = vec![
            json!({"content": [{"type": "text", "text": "On it."}, step("t1", "bash", json!({"command": format!("sh {up}/i-cloud.sh start")}))], "stop_reason": "tool_use", "usage": usage}),
            json!({"content": [
                step("t2", "read", json!({"file_path": "shop/cart.py"})),
                step("t3", "edit", json!({"file_path": "shop/cart.py", "old_string": "TOTAL = 0", "new_string": "TOTAL = 5"})),
            ], "stop_reason": "tool_use", "usage": usage}),
            json!({"content": [
                step("t4", "write", json!({"file_path": format!("{out}/summary.md"), "content": "Raised the total to 5."})),
                step("t5", "bash", json!({"command": format!("sh {up}/i-cloud.sh check 'grep -q 5 shop/cart.py'")})),
            ], "stop_reason": "tool_use", "usage": usage}),
            json!({"content": [step("t6", "bash", json!({"command": format!("sh {up}/i-cloud.sh finish")}))], "stop_reason": "tool_use", "usage": usage}),
            json!({"content": [{"type": "text", "text": "Done."}], "stop_reason": "end_turn", "usage": usage}),
        ];
        let (claude, asked) = stand_in_for_claude(answers);

        let project = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(project.path().join("shop")).unwrap();
        std::fs::write(project.path().join("shop/cart.py"), "TOTAL = 0\n").unwrap();
        let packed = cloud_run::pack_project(project.path(), &|_| false).unwrap();
        let request = RunRequest {
            api_key: "test-only-key".to_string(),
            model: "claude-sonnet-5-5".to_string(),
            task: "Raise the total to 5.".to_string(),
            archive: packed.archive.clone(),
            cap_cents: 100,
            saved: Default::default(),
            left_behind: Vec::new(),
            replay: Vec::new(),
            machine: Some(machine.clone()),
            prices: Some((2.0, 10.0)),
        };
        let (progress, mut shown) = mpsc::unbounded();
        let outcome = runtime.block_on(run_asking(request, machine.clone(), progress, &claude)).expect("the run goes through");

        assert_eq!(outcome.changed, vec![("shop/cart.py".to_string(), b"TOTAL = 5\n".to_vec())]);
        assert_eq!(outcome.summary, "Raised the total to 5.");
        assert_eq!(outcome.checks.len(), 1);
        assert_eq!(outcome.checks[0].1, 0, "the check passed");
        assert!(outcome.trouble.is_none() && !outcome.stopped_at_cap && outcome.deleted.is_empty());
        assert_eq!(outcome.on, Some(machine.name()));
        let cost = outcome.cost_usd.expect("counted at the model's prices");
        assert!((cost - 5.0 * (1000.0 * 2.0 + 5000.0 * 0.2 + 100.0 * 10.0) / 1_000_000.0).abs() < 1e-9, "{cost}");

        // What the person was shown while it went.
        let mut events = Vec::new();
        while let Ok(Some(event)) = shown.try_next() {
            events.push(event);
        }
        assert!(events.contains(&Progress::Said("On it.".to_string())));
        assert!(events.iter().any(|event| matches!(event, Progress::Step { tool: "edit_file", path: Some(path), wrote: Some(cloud_run::Wrote::Edit { old, new }), .. } if path == "shop/cart.py" && old == "TOTAL = 0" && new == "TOTAL = 5")));
        assert!(events.iter().any(|event| matches!(event, Progress::Step { tool: "read_file", path: Some(path), .. } if path == "shop/cart.py")));
        assert!(!events.iter().any(|event| matches!(event, Progress::Step { detail, .. } if detail.contains("summary.md"))), "its own notes aren't shown");

        // What Claude was asked: with the person's key, each step answered
        // in order, and the last thing said marked to be remembered.
        let asked = asked.lock().unwrap();
        assert_eq!(asked.len(), 5);
        assert!(asked.iter().all(|(key, body)| key == "test-only-key" && body.get("temperature").is_none() && body["system"][0]["cache_control"]["type"] == "ephemeral"));
        assert_eq!(asked[0].1["messages"][0]["content"][0]["text"], "Raise the total to 5.");
        let second = &asked[1].1["messages"][2]["content"];
        assert_eq!(second[0]["tool_use_id"], "t1");
        assert!(second[0]["content"].as_str().unwrap().contains("Project ready"), "{second}");
        assert_eq!(second[0]["cache_control"]["type"], "ephemeral");
        let third = &asked[2].1["messages"][4]["content"];
        assert_eq!((third[0]["tool_use_id"].as_str(), third[0]["content"].as_str()), (Some("t2"), Some("TOTAL = 0\n")));
        assert_eq!((third[1]["tool_use_id"].as_str(), third[1]["is_error"].as_bool()), (Some("t3"), Some(false)));
        assert!(asked[2].1["messages"][2]["content"][0].get("cache_control").is_none(), "only the newest is marked");
        assert!(asked[0].1["system"][0]["text"].as_str().unwrap().contains(&format!("sh {up}/i-cloud.sh start")));

        // What stays on the machine: the project's copy, and nothing else.
        std::thread::sleep(Duration::from_millis(1500));
        let left = run_blocking(&machine, &format!("cd {} && ls; cat project/shop/cart.py", quoted(&base)), None, QUICK, 4096, &still).unwrap();
        assert_eq!(left.text().trim(), "project\nTOTAL = 5", "{}", left.err);
        run_blocking(&machine, &format!("rm -rf {}; rmdir \"$HOME/.i-machine\" 2>/dev/null; true", quoted(&base)), None, QUICK, 1024, &still).unwrap();
    }

    #[test]
    fn a_whole_run_goes_through_with_a_stand_in_for_claude() {
        a_whole_run_on(Machine::here(&format!("i-test-here-{}", std::process::id())));
    }

    /// The same over a real SSH connection, when a machine to try it on is
    /// named: `I_TEST_MACHINE=user@host` (and `I_MACHINE_SSH_ARGS` for how to
    /// reach one set up for the test).
    #[test]
    fn a_whole_run_goes_through_over_ssh() {
        let Ok(address) = std::env::var("I_TEST_MACHINE") else {
            return;
        };
        let mut machine = Machine::parse(&address).expect("I_TEST_MACHINE is a machine's address");
        machine.folder = format!("i-test-ssh-{}", std::process::id());
        // A machine that can't be reached says why, in words for the person.
        let nowhere = Machine::parse("nobody@127.0.0.1:1").unwrap();
        let refused = run_blocking(&nowhere, "true", None, QUICK, 1024, &AtomicBool::new(false)).unwrap();
        assert!(!refused.ok());
        assert!(unreachable(&nowhere, &refused).to_string().contains("nobody@127.0.0.1:1"));
        a_whole_run_on(machine);
    }

    #[test]
    fn a_command_that_goes_on_too_long_is_ended() {
        let stop = AtomicBool::new(false);
        let began = Instant::now();
        let ran = run_blocking(&Machine::here("test"), "echo before; sleep 30; echo after", None, Duration::from_millis(400), 1000, &stop).unwrap();
        assert!(ran.cut_short && began.elapsed() < Duration::from_secs(5));
        assert!(ran.text().contains("before") && !ran.text().contains("after"));
        let fed = run_blocking(&Machine::here("test"), "cat", Some(b"through".to_vec()), QUICK, 3, &stop).unwrap();
        assert_eq!((fed.ok(), fed.out.as_slice()), (true, b"thr".as_slice()));
        // Something left going in the background doesn't hold the step up.
        let began = Instant::now();
        let left = run_blocking(&Machine::here("test"), "echo started; sleep 20 &", None, QUICK, 1000, &stop).unwrap();
        assert!(left.ok() && left.text().contains("started") && began.elapsed() < Duration::from_secs(8));
    }
}
