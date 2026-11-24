//! Computer use for the app being built: the AI opens a page the project
//! serves on this machine in a headless browser, clicks and types on it, and
//! gets back a screenshot and the page's visible text, so it can check that a
//! change works the way a person would see it.
//!
//! Pages on this machine (localhost, 127.0.0.1, [::1]) open right away; the
//! agent loop asks the person before any other site. A check stays on the
//! site it opened: the page can't navigate itself somewhere else. Each check
//! runs in a fresh browser profile (no saved logins) that is thrown away
//! afterwards, with a time limit.

use anyhow::{Context as _, Result, anyhow, bail};
use async_tungstenite::tungstenite::{self, Message};
use serde_json::{Value, json};
use std::io::{BufRead, BufReader};
use std::net::TcpStream;
use std::path::PathBuf;
use std::time::{Duration, Instant};

/// The most steps one check may take.
pub const MAX_STEPS: usize = 20;
/// The most a whole check may take, browser start to screenshot.
pub const TIME_LIMIT: Duration = Duration::from_secs(45);
/// How much of the page's visible text goes back to the AI.
const TEXT_LIMIT: usize = 6_000;

/// One thing to do on the page, in order.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Step {
    /// Click the first element matching a CSS selector.
    Click(String),
    /// Put text into the first element matching a CSS selector, as typing would.
    Type { selector: String, text: String },
    /// Wait, in milliseconds (up to 5 seconds), for the page to react.
    Wait(u64),
}

/// What a check found.
#[derive(Debug)]
pub struct PageCheck {
    pub url: String,
    pub title: String,
    pub text: String,
    /// One line per step: what happened.
    pub steps: Vec<String>,
    /// Places the page tried to go that weren't on its site, so it was stopped.
    pub blocked: Vec<String>,
    /// A PNG screenshot, base64-encoded.
    pub screenshot: String,
}

/// Accepts an http or https address with a host.
pub fn page_url(raw: &str) -> Result<url::Url> {
    let url = url::Url::parse(raw.trim()).with_context(|| format!("{raw:?} isn't a web address"))?;
    if !matches!(url.scheme(), "http" | "https") {
        bail!("only http and https pages can be checked, not {}", url.scheme());
    }
    if url.host().is_none() {
        bail!("{raw:?} has no site in it");
    }
    Ok(url)
}

/// Whether `url` is served by this machine.
pub fn is_local(url: &url::Url) -> bool {
    match url.host() {
        Some(url::Host::Domain(host)) => host.eq_ignore_ascii_case("localhost"),
        Some(url::Host::Ipv4(ip)) => ip.is_loopback(),
        Some(url::Host::Ipv6(ip)) => ip.is_loopback(),
        None => false,
    }
}

/// The site a person approves: the host, lowercase, without a leading "www.".
pub fn site(url: &url::Url) -> String {
    let host = url.host_str().unwrap_or_default().to_lowercase();
    host.strip_prefix("www.").map(str::to_string).unwrap_or(host)
}

/// Whether `to` is on the same site as `start`: both on this machine, or the
/// same host or one under it ("www." aside). A parent domain isn't the same
/// site: approving shop.example.com doesn't approve example.com.
pub fn same_site(start: &url::Url, to: &url::Url) -> bool {
    if !matches!(to.scheme(), "http" | "https") {
        return false;
    }
    if is_local(start) || is_local(to) {
        return is_local(start) && is_local(to);
    }
    let (start, to) = (site(start), site(to));
    !start.is_empty() && (to == start || to.ends_with(&format!(".{start}")))
}

/// Reads the steps the AI asked for, refusing anything malformed rather than
/// guessing.
pub fn parse_steps(value: &Value) -> Result<Vec<Step>> {
    let Some(items) = value.as_array() else {
        return if value.is_null() { Ok(Vec::new()) } else { Err(anyhow!("steps must be a list")) };
    };
    if items.len() > MAX_STEPS {
        bail!("at most {MAX_STEPS} steps per check, not {}", items.len());
    }
    items
        .iter()
        .map(|item| {
            let text = |key: &str| item[key].as_str().map(str::to_string);
            if let Some(selector) = text("click") {
                Ok(Step::Click(selector))
            } else if let (Some(selector), Some(typed)) = (text("type_into"), text("text")) {
                Ok(Step::Type { selector, text: typed })
            } else if let Some(ms) = item["wait_ms"].as_u64() {
                Ok(Step::Wait(ms.min(5_000)))
            } else {
                Err(anyhow!("each step is {{\"click\": selector}}, {{\"type_into\": selector, \"text\": ...}} or {{\"wait_ms\": n}}; got {item}"))
            }
        })
        .collect()
}

/// A Chromium-based browser on this machine, if there is one: Chrome,
/// Chromium, Edge or Brave, wherever each system installs them.
pub fn find_browser() -> Option<PathBuf> {
    browser_candidates().into_iter().find(|path| path.is_file())
}

fn browser_candidates() -> Vec<PathBuf> {
    if cfg!(target_os = "macos") {
        let apps = [
            "Google Chrome.app/Contents/MacOS/Google Chrome",
            "Chromium.app/Contents/MacOS/Chromium",
            "Microsoft Edge.app/Contents/MacOS/Microsoft Edge",
            "Brave Browser.app/Contents/MacOS/Brave Browser",
        ];
        let mut roots = vec![PathBuf::from("/Applications")];
        if let Some(home) = std::env::var_os("HOME") {
            roots.push(PathBuf::from(home).join("Applications"));
        }
        roots.iter().flat_map(|root| apps.iter().map(move |app| root.join(app))).collect()
    } else if cfg!(windows) {
        // Edge ships with Windows, so it's nearly always there.
        let apps = [
            r"Google\Chrome\Application\chrome.exe",
            r"Microsoft\Edge\Application\msedge.exe",
            r"BraveSoftware\Brave-Browser\Application\brave.exe",
            r"Chromium\Application\chrome.exe",
        ];
        ["ProgramFiles", "ProgramFiles(x86)", "LOCALAPPDATA"]
            .iter()
            .filter_map(std::env::var_os)
            .flat_map(|root| apps.iter().map(move |app| PathBuf::from(&root).join(app)))
            .collect()
    } else {
        let names = [
            "google-chrome",
            "google-chrome-stable",
            "chromium",
            "chromium-browser",
            "microsoft-edge",
            "microsoft-edge-stable",
            "brave-browser",
        ];
        let mut dirs: Vec<PathBuf> = std::env::var_os("PATH").map(|path| std::env::split_paths(&path).collect()).unwrap_or_default();
        for dir in ["/usr/bin", "/usr/local/bin", "/snap/bin", "/var/lib/flatpak/exports/bin"] {
            if !dirs.iter().any(|known| known == std::path::Path::new(dir)) {
                dirs.push(PathBuf::from(dir));
            }
        }
        names.iter().flat_map(|name| dirs.iter().map(move |dir| dir.join(name))).collect()
    }
}

/// Opens `url`, runs `steps`, and returns what the page shows. Blocking: call
/// it off the main thread.
pub fn check_page(url: &url::Url, steps: &[Step]) -> Result<PageCheck> {
    let browser = find_browser().context("no Chrome, Chromium, Edge or Brave on this machine to open the page with")?;
    let profile = tempfile::tempdir().context("couldn't make a browser profile")?;
    let started = Instant::now();
    let mut child = util::command::new_std_command(&browser)
        .args([
            "--headless=new",
            "--remote-debugging-port=0",
            "--no-first-run",
            "--no-default-browser-check",
            "--disable-extensions",
            "--window-size=1280,860",
        ])
        .arg(format!("--user-data-dir={}", profile.path().display()))
        .arg("about:blank")
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .context("couldn't start the browser")?;
    let result = (|| {
        let stderr = child.stderr.take().context("no browser output")?;
        let endpoint = devtools_endpoint(BufReader::new(stderr), started)?;
        let mut session = Devtools::connect(&endpoint, started)?;
        session.run(url, steps)
    })();
    child.kill().ok();
    child.wait().ok();
    result
}

/// The browser prints where to reach it once it's up.
fn devtools_endpoint(stderr: impl BufRead, started: Instant) -> Result<String> {
    for line in stderr.lines() {
        let line = line.context("couldn't read the browser's output")?;
        if let Some(endpoint) = line.trim().strip_prefix("DevTools listening on ") {
            return Ok(endpoint.to_string());
        }
        if started.elapsed() > TIME_LIMIT {
            break;
        }
    }
    bail!("the browser didn't start")
}

/// A connection to the headless browser, driving one tab.
struct Devtools {
    socket: tungstenite::WebSocket<tungstenite::stream::MaybeTlsStream<TcpStream>>,
    next_id: u64,
    session: Option<String>,
    started: Instant,
    /// The page the check opened, and its tab's top frame: navigations of
    /// that frame must stay on this page's site.
    start: Option<url::Url>,
    main_frame: Option<String>,
    blocked: Vec<String>,
}

impl Devtools {
    fn connect(endpoint: &str, started: Instant) -> Result<Self> {
        let (socket, _) = tungstenite::connect(endpoint).context("couldn't reach the browser")?;
        if let tungstenite::stream::MaybeTlsStream::Plain(stream) = socket.get_ref() {
            stream.set_read_timeout(Some(Duration::from_secs(5))).ok();
        }
        Ok(Self { socket, next_id: 0, session: None, started, start: None, main_frame: None, blocked: Vec::new() })
    }

    fn send(&mut self, method: &str, params: Value) -> Result<u64> {
        self.next_id += 1;
        let id = self.next_id;
        let mut message = json!({"id": id, "method": method, "params": params});
        if let Some(session) = &self.session {
            message["sessionId"] = json!(session);
        }
        self.socket.send(Message::Text(message.to_string().into()))?;
        Ok(id)
    }

    /// Lets a paused page load go ahead, unless it would take the tab off the
    /// site the check opened. Frames inside the page (embeds) aren't stopped.
    fn answer_paused_request(&mut self, params: &Value) -> Result<()> {
        let request_id = params["requestId"].as_str().unwrap_or_default().to_string();
        let to = params["request"]["url"].as_str().unwrap_or_default();
        let top_frame = params["frameId"].as_str().is_some_and(|frame| Some(frame) == self.main_frame.as_deref());
        let allowed = !top_frame
            || match (&self.start, url::Url::parse(to)) {
                (Some(start), Ok(to)) => same_site(start, &to),
                _ => false,
            };
        if allowed {
            self.send("Fetch.continueRequest", json!({"requestId": request_id}))?;
        } else {
            let place = url::Url::parse(to).ok().and_then(|to| to.host_str().map(str::to_string)).unwrap_or_else(|| to.to_string());
            if !self.blocked.contains(&place) {
                self.blocked.push(place);
            }
            self.send("Fetch.failRequest", json!({"requestId": request_id, "errorReason": "BlockedByClient"}))?;
        }
        Ok(())
    }

    /// Sends one command and waits for its answer, answering paused page
    /// loads and setting aside other events.
    fn call(&mut self, method: &str, params: Value) -> Result<Value> {
        let id = self.send(method, params)?;
        loop {
            if self.started.elapsed() > TIME_LIMIT {
                bail!("the page check took longer than {} seconds", TIME_LIMIT.as_secs());
            }
            let reply = match self.socket.read() {
                Ok(Message::Text(text)) => serde_json::from_str::<Value>(&text)?,
                Ok(_) => continue,
                Err(tungstenite::Error::Io(error)) if matches!(error.kind(), std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut) => continue,
                Err(error) => return Err(error.into()),
            };
            if reply["method"].as_str() == Some("Fetch.requestPaused") {
                self.answer_paused_request(&reply["params"])?;
                continue;
            }
            if reply["id"].as_u64() == Some(id) {
                if let Some(error) = reply.get("error") {
                    bail!("{method}: {}", error["message"].as_str().unwrap_or("failed"));
                }
                return Ok(reply["result"].clone());
            }
        }
    }

    /// Runs JavaScript in the page and returns its value.
    fn evaluate(&mut self, expression: &str) -> Result<Value> {
        let result = self.call("Runtime.evaluate", json!({"expression": expression, "returnByValue": true, "awaitPromise": true}))?;
        if let Some(exception) = result.get("exceptionDetails") {
            bail!("{}", exception["exception"]["description"].as_str().or(exception["text"].as_str()).unwrap_or("script error"));
        }
        Ok(result["result"]["value"].clone())
    }

    /// Waits until the page has finished loading (or the time runs out).
    fn wait_for_load(&mut self) -> Result<()> {
        let deadline = Instant::now() + Duration::from_secs(15);
        while Instant::now() < deadline {
            if self.evaluate("document.readyState")?.as_str() == Some("complete") {
                return Ok(());
            }
            std::thread::sleep(Duration::from_millis(150));
        }
        Ok(())
    }

    fn run(&mut self, url: &url::Url, steps: &[Step]) -> Result<PageCheck> {
        let target = self.call("Target.createTarget", json!({"url": "about:blank"}))?;
        let target_id = target["targetId"].as_str().context("no tab")?.to_string();
        let attached = self.call("Target.attachToTarget", json!({"targetId": target_id, "flatten": true}))?;
        self.session = Some(attached["sessionId"].as_str().context("no tab session")?.to_string());
        self.call("Page.enable", json!({}))?;
        // A tab's top frame has the tab's id.
        self.main_frame = Some(target_id.clone());
        self.start = Some(url.clone());
        self.call("Fetch.enable", json!({"patterns": [{"urlPattern": "*", "resourceType": "Document", "requestStage": "Request"}]}))?;
        let navigation = self.call("Page.navigate", json!({"url": url.as_str()}))?;
        if let Some(error) = navigation["errorText"].as_str().filter(|error| !error.is_empty()) {
            if self.blocked.is_empty() {
                bail!("couldn't open {url}: {error} (is the app running?)");
            }
            bail!("{url} sent the page to {}, which isn't the same site, so it was stopped", self.blocked.join(", "));
        }
        self.wait_for_load()?;

        let mut done = Vec::new();
        for step in steps {
            let line = match step {
                Step::Click(selector) => {
                    let outcome = self.evaluate(&format!(
                        "(() => {{ const e = document.querySelector({sel}); if (!e) return 'not found'; e.scrollIntoView({{block: 'center'}}); e.click(); return 'clicked'; }})()",
                        sel = json!(selector)
                    ))?;
                    format!("click {selector}: {}", outcome.as_str().unwrap_or("?"))
                }
                Step::Type { selector, text } => {
                    let outcome = self.evaluate(&format!(
                        "(() => {{ const e = document.querySelector({sel}); if (!e) return 'not found'; e.focus(); \
                         const proto = e instanceof HTMLTextAreaElement ? HTMLTextAreaElement.prototype : HTMLInputElement.prototype; \
                         const setter = Object.getOwnPropertyDescriptor(proto, 'value'); \
                         if (setter && setter.set && (e instanceof HTMLInputElement || e instanceof HTMLTextAreaElement)) setter.set.call(e, {text}); else e.textContent = {text}; \
                         e.dispatchEvent(new Event('input', {{bubbles: true}})); e.dispatchEvent(new Event('change', {{bubbles: true}})); return 'typed'; }})()",
                        sel = json!(selector),
                        text = json!(text)
                    ))?;
                    format!("type into {selector}: {}", outcome.as_str().unwrap_or("?"))
                }
                Step::Wait(ms) => {
                    std::thread::sleep(Duration::from_millis(*ms));
                    format!("wait {ms} ms")
                }
            };
            done.push(line);
            // Give the page a moment to react before the next step.
            std::thread::sleep(Duration::from_millis(150));
            self.wait_for_load()?;
        }

        let title = self.evaluate("document.title")?.as_str().unwrap_or_default().to_string();
        let mut text = self.evaluate("document.body ? document.body.innerText : ''")?.as_str().unwrap_or_default().to_string();
        if text.chars().count() > TEXT_LIMIT {
            text = text.chars().take(TEXT_LIMIT).collect::<String>() + "\n… (the rest of the page was left out)";
        }
        let shot = self.call("Page.captureScreenshot", json!({"format": "png"}))?;
        let screenshot = shot["data"].as_str().context("no screenshot")?.to_string();
        let now = self.evaluate("location.href")?.as_str().unwrap_or_default().to_string();
        self.call("Target.closeTarget", json!({"targetId": target_id})).ok();
        if let Ok(now) = url::Url::parse(&now)
            && matches!(now.scheme(), "http" | "https")
            && !same_site(url, &now)
        {
            bail!("the page ended up on {now}, which isn't the same site as {url}");
        }
        Ok(PageCheck { url: url.to_string(), title, text, steps: done, blocked: std::mem::take(&mut self.blocked), screenshot })
    }
}

/// A project folder of plain files served on 127.0.0.1 for one check, so the
/// AI can look at a static page without starting a server itself (its own
/// commands may not open ports). Only this machine can reach it, nothing
/// outside the folder is served, and it stops when dropped.
pub struct FolderServer {
    pub port: u16,
    stop: std::sync::Arc<std::sync::atomic::AtomicBool>,
}

impl Drop for FolderServer {
    fn drop(&mut self) {
        self.stop.store(true, std::sync::atomic::Ordering::SeqCst);
    }
}

pub fn serve_folder(folder: PathBuf) -> Result<FolderServer> {
    let root = folder.canonicalize().with_context(|| format!("no folder {}", folder.display()))?;
    anyhow::ensure!(root.is_dir(), "{} isn't a folder", folder.display());
    let listener = std::net::TcpListener::bind(("127.0.0.1", 0)).context("couldn't serve the folder")?;
    listener.set_nonblocking(true)?;
    let port = listener.local_addr()?.port();
    let stop = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let stopped = stop.clone();
    std::thread::spawn(move || {
        let started = Instant::now();
        while !stopped.load(std::sync::atomic::Ordering::SeqCst) && started.elapsed() < TIME_LIMIT * 2 {
            match listener.accept() {
                Ok((stream, _)) => {
                    let root = root.clone();
                    std::thread::spawn(move || answer_file_request(stream, &root).ok());
                }
                Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                    std::thread::sleep(Duration::from_millis(20));
                }
                Err(_) => break,
            }
        }
    });
    Ok(FolderServer { port, stop })
}

fn answer_file_request(mut stream: TcpStream, root: &std::path::Path) -> Result<()> {
    use std::io::Write as _;
    stream.set_nonblocking(false)?;
    stream.set_read_timeout(Some(Duration::from_secs(5)))?;
    let mut request_line = String::new();
    BufReader::new(&stream).read_line(&mut request_line)?;
    let target = request_line.split_whitespace().nth(1).unwrap_or("/");
    let (status, content_type, body) = match file_for_request(root, target) {
        Some(path) => match std::fs::read(&path) {
            Ok(body) => ("200 OK", content_type_for(&path), body),
            Err(_) => ("404 Not Found", "text/plain; charset=utf-8", b"Not found".to_vec()),
        },
        None => ("404 Not Found", "text/plain; charset=utf-8", b"Not found".to_vec()),
    };
    write!(
        stream,
        "HTTP/1.1 {status}\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\nCache-Control: no-store\r\nConnection: close\r\n\r\n",
        body.len()
    )?;
    stream.write_all(&body)?;
    Ok(())
}

/// The file a request names, only if it is inside the served folder.
fn file_for_request(root: &std::path::Path, target: &str) -> Option<PathBuf> {
    let path = target.split(['?', '#']).next().unwrap_or("/");
    let decoded = percent_decode(path)?;
    let mut file = root.to_path_buf();
    for part in decoded.split('/') {
        match part {
            "" | "." => {}
            ".." => return None,
            part => file.push(part),
        }
    }
    if file.is_dir() {
        file.push("index.html");
    }
    let file = file.canonicalize().ok()?;
    (file.starts_with(root) && file.is_file()).then_some(file)
}

fn percent_decode(text: &str) -> Option<String> {
    let bytes = text.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' {
            let hex = std::str::from_utf8(bytes.get(i + 1..i + 3)?).ok()?;
            out.push(u8::from_str_radix(hex, 16).ok()?);
            i += 3;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    String::from_utf8(out).ok()
}

fn content_type_for(path: &std::path::Path) -> &'static str {
    match path.extension().and_then(|ext| ext.to_str()).unwrap_or("").to_ascii_lowercase().as_str() {
        "html" | "htm" => "text/html; charset=utf-8",
        "js" | "mjs" => "text/javascript; charset=utf-8",
        "css" => "text/css; charset=utf-8",
        "json" => "application/json",
        "svg" => "image/svg+xml",
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "gif" => "image/gif",
        "webp" => "image/webp",
        "ico" => "image/x-icon",
        "txt" => "text/plain; charset=utf-8",
        "wasm" => "application/wasm",
        _ => "application/octet-stream",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_served_folder_gives_its_files_and_nothing_outside_it() {
        let dir = tempfile::tempdir().unwrap();
        let web = dir.path().join("web");
        std::fs::create_dir_all(web.join("sub")).unwrap();
        std::fs::write(web.join("index.html"), "<h1>Shop</h1>").unwrap();
        std::fs::write(web.join("app.js"), "console.log(1)").unwrap();
        std::fs::write(web.join("sub/my page.html"), "spaced").unwrap();
        std::fs::write(dir.path().join("secret.txt"), "keep out").unwrap();
        let server = serve_folder(web).unwrap();
        let get = |target: &str| {
            use std::io::{Read as _, Write as _};
            let mut stream = TcpStream::connect(("127.0.0.1", server.port)).unwrap();
            write!(stream, "GET {target} HTTP/1.1\r\nHost: x\r\n\r\n").unwrap();
            let mut reply = String::new();
            stream.read_to_string(&mut reply).unwrap();
            reply
        };
        let home = get("/");
        assert!(home.starts_with("HTTP/1.1 200") && home.contains("text/html") && home.ends_with("<h1>Shop</h1>"), "{home}");
        assert!(get("/app.js?v=2").contains("text/javascript"));
        assert!(get("/sub/my%20page.html").ends_with("spaced"));
        for outside in ["/../secret.txt", "/%2e%2e/secret.txt", "/sub/../../secret.txt", "/missing.html"] {
            assert!(get(outside).starts_with("HTTP/1.1 404"), "{outside}");
        }
        let port = server.port;
        drop(server);
        std::thread::sleep(Duration::from_millis(100));
        assert!(TcpStream::connect(("127.0.0.1", port)).is_err(), "stops when the check ends");
    }

    #[test]
    fn web_pages_only_and_local_ones_are_told_apart() {
        for local in ["http://localhost:8000/", "http://127.0.0.1:5173/cart", "https://localhost/", "http://[::1]:3000"] {
            assert!(is_local(&page_url(local).unwrap()), "{local}");
        }
        // Real web pages, but not on this machine: these need the person's yes.
        for elsewhere in ["https://example.com", "http://192.168.1.10:8000", "http://localhost.evil.com", "http://127.0.0.1.nip.io"] {
            assert!(!is_local(&page_url(elsewhere).unwrap()), "{elsewhere}");
        }
        for refused in ["file:///etc/passwd", "javascript:alert(1)", "data:text/html,hi", "not a url", "ftp://example.com"] {
            assert!(page_url(refused).is_err(), "{refused}");
        }
        assert_eq!(site(&page_url("https://WWW.Example.com/a").unwrap()), "example.com");
        assert_eq!(site(&page_url("https://shop.example.com").unwrap()), "shop.example.com");
    }

    #[test]
    fn a_check_stays_on_its_site() {
        let url = |raw: &str| url::Url::parse(raw).unwrap();
        let shop = url("https://shop.example.com/cart");
        assert!(same_site(&shop, &url("https://shop.example.com/checkout")));
        assert!(same_site(&shop, &url("http://www.shop.example.com/")));
        assert!(same_site(&shop, &url("https://eu.shop.example.com/")));
        // A parent domain or a look-alike isn't the approved site.
        assert!(!same_site(&shop, &url("https://example.com/")));
        assert!(!same_site(&shop, &url("https://evilshop.example.com/")));
        assert!(!same_site(&shop, &url("https://shop.example.com.evil.io/")));
        assert!(!same_site(&shop, &url("http://localhost:3000/")));
        assert!(!same_site(&shop, &url("file:///etc/passwd")));
        // On this machine, any local port is the same place; leaving it isn't.
        let local = url("http://localhost:5173/");
        assert!(same_site(&local, &url("http://127.0.0.1:8080/api")));
        assert!(!same_site(&local, &url("https://example.com/")));
    }

    #[test]
    fn steps_are_read_exactly_or_refused() {
        let steps = parse_steps(&json!([
            {"click": "#add"},
            {"type_into": "input[name=q]", "text": "socks"},
            {"wait_ms": 99999}
        ]))
        .unwrap();
        assert_eq!(
            steps,
            vec![Step::Click("#add".into()), Step::Type { selector: "input[name=q]".into(), text: "socks".into() }, Step::Wait(5_000)]
        );
        assert_eq!(parse_steps(&Value::Null).unwrap(), vec![]);
        assert!(parse_steps(&json!([{"hover": "#x"}])).is_err());
        assert!(parse_steps(&json!("click #x")).is_err());
        let too_many: Vec<Value> = (0..=MAX_STEPS).map(|_| json!({"wait_ms": 1})).collect();
        assert!(parse_steps(&Value::Array(too_many)).is_err());
    }

    /// A real browser on a real local page: click a button, type into a box,
    /// and see the result in the text and the screenshot.
    #[test]
    fn checks_a_real_page_in_a_real_browser() {
        let Some(_) = find_browser() else {
            panic!("this test needs Chrome, Chromium, Edge or Brave installed");
        };
        let site = tempfile::tempdir().unwrap();
        std::fs::write(
            site.path().join("index.html"),
            r#"<!doctype html><title>Shop</title>
<p id="count">Cart: 0</p><button id="add" onclick="n++; document.getElementById('count').textContent = 'Cart: ' + n">Add</button>
<input id="q"><p id="echo"></p><a id="away" href="http://elsewhere.invalid/steal">Leave</a>
<script>let n = 0; document.getElementById('q').addEventListener('input', e => document.getElementById('echo').textContent = 'Searching ' + e.target.value);</script>"#,
        )
        .unwrap();
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let root = site.path().to_path_buf();
        std::thread::spawn(move || {
            for stream in listener.incoming().flatten() {
                use std::io::{Read as _, Write as _};
                let mut stream = stream;
                let mut request = [0u8; 2048];
                let _ = stream.read(&mut request);
                let body = std::fs::read(root.join("index.html")).unwrap();
                let _ = write!(stream, "HTTP/1.1 200 OK\r\nContent-Type: text/html\r\nContent-Length: {}\r\nConnection: close\r\n\r\n", body.len());
                let _ = stream.write_all(&body);
            }
        });

        let url = page_url(&format!("http://127.0.0.1:{port}/")).unwrap();
        let steps = parse_steps(&json!([{"click": "#add"}, {"click": "#add"}, {"type_into": "#q", "text": "socks"}, {"click": "#missing"}])).unwrap();
        let checked = check_page(&url, &steps).expect("the page check runs");
        assert_eq!(checked.title, "Shop");
        assert!(checked.text.contains("Cart: 2"), "clicks happened: {}", checked.text);
        assert!(checked.text.contains("Searching socks"), "typing happened: {}", checked.text);
        assert_eq!(checked.steps.last().map(String::as_str), Some("click #missing: not found"));
        assert!(checked.blocked.is_empty());

        // A link off the site is stopped before the request leaves.
        let away = check_page(&url, &parse_steps(&json!([{"click": "#away"}, {"wait_ms": 300}])).unwrap()).expect("the check still reports");
        assert_eq!(away.blocked, vec!["elsewhere.invalid".to_string()]);
        use base64::Engine as _;
        let png = base64::engine::general_purpose::STANDARD.decode(&checked.screenshot).unwrap();
        assert_eq!(&png[..8], b"\x89PNG\r\n\x1a\n", "a real PNG screenshot");
        assert!(png.len() > 2_000);

        // Nothing listening: a clear message, not a hang.
        let closed = page_url("http://127.0.0.1:9/").unwrap();
        let error = check_page(&closed, &[]).unwrap_err().to_string();
        assert!(error.contains("is the app running") || error.contains("couldn't open"), "{error}");
    }
}
