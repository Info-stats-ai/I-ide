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
//!
//! Browsing the web is the second use: the AI gets a browser window of its
//! own (see [`Browser`]), kept open from one step to the next, in which it
//! searches, follows links and reads like a person would. It has none of the
//! person's logins, only opens pages on the public web, and the person can
//! watch it.

use anyhow::{Context as _, Result, anyhow, bail};
use async_tungstenite::tungstenite::{self, Message};
use serde_json::{Value, json};
use std::collections::HashMap;
use std::io::{BufRead, BufReader};
use std::net::TcpStream;
use std::path::PathBuf;
use std::sync::{Arc, LazyLock, Mutex};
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
    /// Browsing the web rather than checking one site: any page may open,
    /// as long as it passes this test (the public web, outside of tests).
    browsing: Option<fn(&url::Url) -> bool>,
}

impl Devtools {
    fn connect(endpoint: &str, started: Instant) -> Result<Self> {
        let (socket, _) = tungstenite::connect(endpoint).context("couldn't reach the browser")?;
        if let tungstenite::stream::MaybeTlsStream::Plain(stream) = socket.get_ref() {
            stream.set_read_timeout(Some(Duration::from_secs(5))).ok();
        }
        Ok(Self { socket, next_id: 0, session: None, started, start: None, main_frame: None, blocked: Vec::new(), browsing: None })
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
        let allowed = match self.browsing {
            // Browsing: no page, framed or not, from this machine or a
            // private network.
            Some(may_open) => url::Url::parse(to).is_ok_and(|to| may_open(&to)),
            None => {
                !top_frame
                    || match (&self.start, url::Url::parse(to)) {
                        (Some(start), Ok(to)) => same_site(start, &to),
                        _ => false,
                    }
            }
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

/// The most text one browsing step may type.
pub const TYPE_LIMIT: usize = 300;
/// How many of a page's links go back to the AI.
const LINK_LIMIT: usize = 60;

/// One thing the AI does in its browser window.
#[derive(Clone, Debug, PartialEq)]
pub enum BrowseAction {
    /// Go to an address.
    Open(url::Url),
    /// Click the link or button with these words on it.
    ClickText(String),
    /// Click the first element matching a CSS selector.
    ClickSelector(String),
    /// Click a point of the screenshot.
    ClickAt(f64, f64),
    /// Type into the element matching `selector` (or whatever has the
    /// cursor), then press Enter if `enter`.
    Type { selector: Option<String>, text: String, enter: bool },
    /// Move most of a screen down, or up.
    Scroll { up: bool },
    /// The page before this one.
    Back,
    /// Just read: the page's text from character `from`.
    Look { from: usize },
}

/// What the window shows after a step.
#[derive(Debug)]
pub struct BrowseView {
    pub url: String,
    pub title: String,
    /// What the step did, in a few words.
    pub note: String,
    /// The page's visible text from character `text_from`, up to the limit.
    pub text: String,
    pub text_from: usize,
    pub text_total: usize,
    /// Links on the page: the words on each and where it goes.
    pub links: Vec<(String, String)>,
    /// Places the page tried to go that it may not, so it was stopped.
    pub blocked: Vec<String>,
    /// A PNG of the window, base64-encoded, one image pixel per page pixel,
    /// so a point in it is a point to click.
    pub screenshot: String,
}

/// Whether `url` is a page on the public web: http or https, and not this
/// machine or a private network. (A public name that points at a private
/// address isn't caught here.)
pub fn is_public(url: &url::Url) -> bool {
    if !matches!(url.scheme(), "http" | "https") {
        return false;
    }
    match url.host() {
        Some(url::Host::Domain(host)) => {
            let host = host.trim_end_matches('.').to_lowercase();
            host.contains('.')
                && host != "localhost"
                && ![".localhost", ".local", ".internal", ".lan", ".home", ".corp"].iter().any(|end| host.ends_with(end))
        }
        Some(url::Host::Ipv4(ip)) => {
            !(ip.is_loopback() || ip.is_private() || ip.is_link_local() || ip.is_unspecified() || ip.is_broadcast())
        }
        Some(url::Host::Ipv6(ip)) => {
            let first = ip.segments()[0];
            // Not loopback, unspecified, unique local (fc00::/7) or link local (fe80::/10).
            !(ip.is_loopback() || ip.is_unspecified() || (first & 0xfe00) == 0xfc00 || (first & 0xffc0) == 0xfe80)
        }
        None => false,
    }
}

/// The page of search results for `query`.
pub fn search_url(query: &str) -> url::Url {
    let mut url = url::Url::parse("https://duckduckgo.com/").expect("a fixed address");
    url.query_pairs_mut().append_pair("q", query.trim());
    url
}

/// Reads the step the AI asked for, refusing anything malformed rather than
/// guessing.
pub fn parse_browse(input: &Value) -> Result<BrowseAction> {
    let text = |key: &str| input[key].as_str().map(str::trim).filter(|value| !value.is_empty()).map(str::to_string);
    match input["action"].as_str().unwrap_or_default() {
        "open" => Ok(BrowseAction::Open(page_url(&text("url").context("open needs a url")?)?)),
        "search" => Ok(BrowseAction::Open(search_url(&text("query").context("search needs a query")?))),
        "click" => {
            if let Some(words) = text("text") {
                Ok(BrowseAction::ClickText(words))
            } else if let Some(selector) = text("selector") {
                Ok(BrowseAction::ClickSelector(selector))
            } else if let (Some(x), Some(y)) = (input["x"].as_f64(), input["y"].as_f64()) {
                Ok(BrowseAction::ClickAt(x, y))
            } else {
                Err(anyhow!("click needs text (the words on a link or button), a selector, or x and y from the screenshot"))
            }
        }
        "type" => {
            let typed = input["text"].as_str().filter(|typed| !typed.is_empty()).context("type needs text")?;
            if typed.chars().count() > TYPE_LIMIT {
                bail!("at most {TYPE_LIMIT} characters per step");
            }
            Ok(BrowseAction::Type { selector: text("selector"), text: typed.to_string(), enter: input["enter"].as_bool().unwrap_or(false) })
        }
        "scroll" => Ok(BrowseAction::Scroll { up: input["direction"].as_str() == Some("up") }),
        "back" => Ok(BrowseAction::Back),
        "look" => Ok(BrowseAction::Look { from: input["from"].as_u64().unwrap_or(0) as usize }),
        other => Err(anyhow!("action is one of open, search, click, type, scroll, back, look; got {other:?}")),
    }
}

/// Keeps a page in the one tab the AI is looking at: a link or a script
/// that would open a new tab opens here instead.
const KEEP_IN_ONE_TAB: &str = "window.open = (to) => { if (to) location.assign(to); return null; }; \
    document.addEventListener('click', (event) => { \
        const link = event.target && event.target.closest ? event.target.closest('a[target]') : null; \
        if (link) link.removeAttribute('target'); \
    }, true);";

/// Clicks the link or button whose words match, an exact match first.
const CLICK_TEXT: &str = "(want) => { \
    want = want.trim().replace(/\\s+/g, ' ').toLowerCase(); \
    const shown = (e) => { const r = e.getBoundingClientRect(); return r.width > 0 && r.height > 0; }; \
    const words = (e) => (e.innerText || e.value || e.getAttribute('aria-label') || e.getAttribute('title') || '').trim().replace(/\\s+/g, ' ').toLowerCase(); \
    const all = [...document.querySelectorAll('a, button, [role=button], [role=link], [role=tab], [role=menuitem], input[type=submit], input[type=button], summary, label')].filter(shown); \
    const found = all.find((e) => words(e) === want) || all.find((e) => words(e).startsWith(want)) || all.find((e) => words(e).includes(want)); \
    if (!found) return 'not found'; \
    if (found.tagName === 'A') found.removeAttribute('target'); \
    found.scrollIntoView({block: 'center'}); found.click(); return 'clicked'; }";

/// What the page shows: its text, its links and the window's size.
const VIEW: &str = "(() => { \
    const seen = new Set(); const links = []; \
    for (const a of document.querySelectorAll('a[href]')) { \
        const r = a.getBoundingClientRect(); \
        if (r.width < 1 || r.height < 1) continue; \
        const words = (a.innerText || a.getAttribute('aria-label') || a.getAttribute('title') || '').trim().replace(/\\s+/g, ' ').slice(0, 90); \
        const to = a.href; \
        if (!words || !/^https?:/.test(to) || seen.has(to)) continue; \
        seen.add(to); links.push([words, to]); \
        if (links.length >= LINK_LIMIT) break; \
    } \
    return { title: document.title, url: location.href, text: document.body ? document.body.innerText : '', links, \
        width: window.innerWidth, height: window.innerHeight, ratio: window.devicePixelRatio || 1, \
        left: window.scrollX, top: window.scrollY }; })()";

impl Devtools {
    /// Takes over the browser's first tab (or opens one), ready to browse.
    fn attach_tab(&mut self, may_open: fn(&url::Url) -> bool) -> Result<()> {
        let targets = self.call("Target.getTargets", json!({}))?;
        let open_tab = targets["targetInfos"]
            .as_array()
            .and_then(|infos| infos.iter().find(|info| info["type"].as_str() == Some("page")))
            .and_then(|info| info["targetId"].as_str())
            .map(str::to_string);
        let target_id = match open_tab {
            Some(target_id) => target_id,
            None => {
                let target = self.call("Target.createTarget", json!({"url": "about:blank"}))?;
                target["targetId"].as_str().context("no tab")?.to_string()
            }
        };
        let attached = self.call("Target.attachToTarget", json!({"targetId": target_id, "flatten": true}))?;
        self.session = Some(attached["sessionId"].as_str().context("no tab session")?.to_string());
        self.main_frame = Some(target_id);
        self.browsing = Some(may_open);
        self.call("Page.enable", json!({}))?;
        self.call("Fetch.enable", json!({"patterns": [{"urlPattern": "*", "resourceType": "Document", "requestStage": "Request"}]}))?;
        self.call("Page.addScriptToEvaluateOnNewDocument", json!({"source": KEEP_IN_ONE_TAB}))?;
        Ok(())
    }

    fn press_enter(&mut self) -> Result<()> {
        let key = json!({"key": "Enter", "code": "Enter", "windowsVirtualKeyCode": 13, "nativeVirtualKeyCode": 13});
        let mut down = key.clone();
        down["type"] = json!("keyDown");
        down["text"] = json!("\r");
        self.call("Input.dispatchKeyEvent", down)?;
        let mut up = key;
        up["type"] = json!("keyUp");
        self.call("Input.dispatchKeyEvent", up)?;
        Ok(())
    }

    fn browse(&mut self, action: &BrowseAction) -> Result<BrowseView> {
        // Each step has the time limit to itself.
        self.started = Instant::now();
        self.blocked.clear();
        let mut text_from = 0;
        let note = match action {
            BrowseAction::Open(url) => {
                if !self.browsing.is_some_and(|may_open| may_open(url)) {
                    bail!("{url} isn't a page on the web; for the app on this machine use check_page");
                }
                let navigation = self.call("Page.navigate", json!({"url": url.as_str()}))?;
                if let Some(error) = navigation["errorText"].as_str().filter(|error| !error.is_empty()) {
                    bail!("couldn't open {url}: {error}");
                }
                format!("opened {url}")
            }
            BrowseAction::ClickText(words) => {
                let outcome = self.evaluate(&format!("({CLICK_TEXT})({})", json!(words)))?;
                if outcome.as_str() != Some("clicked") {
                    bail!("nothing to click on this page says {words:?}; pick from the links listed, or click by x and y from the screenshot");
                }
                format!("clicked {words:?}")
            }
            BrowseAction::ClickSelector(selector) => {
                let outcome = self.evaluate(&format!(
                    "(() => {{ const e = document.querySelector({sel}); if (!e) return 'not found'; if (e.tagName === 'A') e.removeAttribute('target'); e.scrollIntoView({{block: 'center'}}); e.click(); return 'clicked'; }})()",
                    sel = json!(selector)
                ))?;
                if outcome.as_str() != Some("clicked") {
                    bail!("nothing on this page matches {selector}");
                }
                format!("clicked {selector}")
            }
            BrowseAction::ClickAt(x, y) => {
                self.call("Input.dispatchMouseEvent", json!({"type": "mouseMoved", "x": x, "y": y}))?;
                for kind in ["mousePressed", "mouseReleased"] {
                    self.call("Input.dispatchMouseEvent", json!({"type": kind, "x": x, "y": y, "button": "left", "clickCount": 1}))?;
                }
                format!("clicked at {x:.0}, {y:.0}")
            }
            BrowseAction::Type { selector, text, enter } => {
                if let Some(selector) = selector {
                    let outcome = self.evaluate(&format!(
                        "(() => {{ const e = document.querySelector({sel}); if (!e) return 'not found'; e.scrollIntoView({{block: 'center'}}); e.focus(); if (e.select) e.select(); return 'ready'; }})()",
                        sel = json!(selector)
                    ))?;
                    if outcome.as_str() != Some("ready") {
                        bail!("nothing on this page matches {selector}");
                    }
                }
                self.call("Input.insertText", json!({"text": text}))?;
                if *enter {
                    self.press_enter()?;
                }
                format!("typed {} character{}{}", text.chars().count(), if text.chars().count() == 1 { "" } else { "s" }, if *enter { " and pressed Enter" } else { "" })
            }
            BrowseAction::Scroll { up } => {
                self.evaluate(&format!("window.scrollBy(0, {}window.innerHeight * 0.85)", if *up { "-" } else { "" }))?;
                if *up { "scrolled up".to_string() } else { "scrolled down".to_string() }
            }
            BrowseAction::Back => {
                self.evaluate("history.back()")?;
                "went back".to_string()
            }
            BrowseAction::Look { from } => {
                text_from = *from;
                "looked".to_string()
            }
        };
        // Let the page react, then wait for whatever it started loading.
        if !matches!(action, BrowseAction::Look { .. }) {
            std::thread::sleep(Duration::from_millis(350));
            self.wait_for_load()?;
            std::thread::sleep(Duration::from_millis(250));
        }
        self.view(note, text_from)
    }

    fn view(&mut self, note: String, text_from: usize) -> Result<BrowseView> {
        let page = self.evaluate(&VIEW.replace("LINK_LIMIT", &LINK_LIMIT.to_string()))?;
        let whole = page["text"].as_str().unwrap_or_default();
        let text_total = whole.chars().count();
        let text_from = text_from.min(text_total);
        let text: String = whole.chars().skip(text_from).take(TEXT_LIMIT).collect();
        let links = page["links"]
            .as_array()
            .map(|links| {
                links
                    .iter()
                    .filter_map(|link| Some((link[0].as_str()?.to_string(), link[1].as_str()?.to_string())))
                    .collect()
            })
            .unwrap_or_default();
        let number = |key: &str, otherwise: f64| page[key].as_f64().filter(|value| *value > 0.).unwrap_or(otherwise);
        // One image pixel per page pixel, whatever the screen's sharpness.
        let shot = self.call(
            "Page.captureScreenshot",
            json!({"format": "png", "clip": {
                "x": page["left"].as_f64().unwrap_or(0.),
                "y": page["top"].as_f64().unwrap_or(0.),
                "width": number("width", 1180.),
                "height": number("height", 760.),
                "scale": 1. / number("ratio", 1.),
            }}),
        )?;
        Ok(BrowseView {
            url: page["url"].as_str().unwrap_or_default().to_string(),
            title: page["title"].as_str().unwrap_or_default().to_string(),
            note,
            text,
            text_from,
            text_total,
            links,
            blocked: std::mem::take(&mut self.blocked),
            screenshot: shot["data"].as_str().context("no screenshot")?.to_string(),
        })
    }
}

/// The AI's own browser window: a Chromium-based browser started with a
/// fresh profile (none of the person's logins), kept open from one step to
/// the next. Closing it, or dropping this, ends the browser and throws the
/// profile away.
pub struct Browser {
    child: std::process::Child,
    _profile: tempfile::TempDir,
    devtools: Devtools,
}

impl Browser {
    /// Opens the window. `visible`: on the person's screen, so they can
    /// watch; otherwise the same browser without a window. `place`: where
    /// on the screen its top left corner goes (beside the editor, say).
    pub fn start(visible: bool, place: Option<(i32, i32)>) -> Result<Self> {
        Self::start_for(visible, place, is_public)
    }

    fn start_for(visible: bool, place: Option<(i32, i32)>, may_open: fn(&url::Url) -> bool) -> Result<Self> {
        let browser = find_browser().context("no Chrome, Chromium, Edge or Brave on this machine to browse with")?;
        let profile = tempfile::tempdir().context("couldn't make a browser profile")?;
        let started = Instant::now();
        let mut command = util::command::new_std_command(&browser);
        if !visible {
            command.arg("--headless=new");
        }
        if let Some((x, y)) = place {
            command.arg(format!("--window-position={x},{y}"));
        }
        let mut child = command
            .args([
                "--remote-debugging-port=0",
                "--no-first-run",
                "--no-default-browser-check",
                "--disable-extensions",
                "--window-size=1180,860",
            ])
            .arg(format!("--user-data-dir={}", profile.path().display()))
            .arg("about:blank")
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::piped())
            .spawn()
            .context("couldn't start the browser")?;
        let devtools = (|| {
            let stderr = child.stderr.take().context("no browser output")?;
            // The browser keeps writing for as long as it runs: one thread
            // finds where to reach it, then lets the rest go.
            let (found, endpoint) = std::sync::mpsc::channel();
            std::thread::spawn(move || {
                let mut found = Some(found);
                for line in BufReader::new(stderr).lines() {
                    let Ok(line) = line else {
                        break;
                    };
                    if let Some(endpoint) = line.trim().strip_prefix("DevTools listening on ")
                        && let Some(found) = found.take()
                    {
                        found.send(endpoint.to_string()).ok();
                    }
                }
            });
            let endpoint = endpoint.recv_timeout(TIME_LIMIT).map_err(|_| anyhow!("the browser didn't start"))?;
            let mut devtools = Devtools::connect(&endpoint, started)?;
            devtools.attach_tab(may_open)?;
            Ok(devtools)
        })();
        match devtools {
            Ok(devtools) => Ok(Self { child, _profile: profile, devtools }),
            Err(error) => {
                child.kill().ok();
                child.wait().ok();
                Err(error)
            }
        }
    }

    /// Does one step and returns what the window shows. Blocking: call it
    /// off the main thread.
    pub fn act(&mut self, action: &BrowseAction) -> Result<BrowseView> {
        self.devtools.browse(action)
    }

    /// Whether the window is still there to work in (the person may have
    /// closed it).
    fn is_open(&mut self) -> bool {
        self.devtools.started = Instant::now();
        matches!(self.child.try_wait(), Ok(None)) && self.devtools.evaluate("1").is_ok()
    }
}

impl Drop for Browser {
    fn drop(&mut self) {
        self.child.kill().ok();
        self.child.wait().ok();
    }
}

type BrowserSlot = Arc<Mutex<Option<Browser>>>;

/// The browser windows that are open, one per AI task.
static BROWSERS: LazyLock<Mutex<HashMap<String, BrowserSlot>>> = LazyLock::new(|| Mutex::new(HashMap::new()));

/// Does one step in the browser window kept for `key` (one per AI task),
/// opening the window on the first step. Blocking: call it off the main
/// thread. Also says whether a window was just opened; `place` is where a
/// new window's top left corner goes.
pub fn browse(key: &str, visible: bool, place: Option<(i32, i32)>, action: &BrowseAction) -> Result<(BrowseView, bool)> {
    let slot = {
        let mut browsers = BROWSERS.lock().map_err(|_| anyhow!("the browser list is broken"))?;
        browsers.entry(key.to_string()).or_default().clone()
    };
    let mut slot = slot.lock().map_err(|_| anyhow!("the browser window is broken"))?;
    let mut opened = false;
    if slot.as_mut().is_none_or(|browser| !browser.is_open()) {
        // Never opened, or the person closed it: a new window.
        *slot = None;
        *slot = Some(Browser::start(visible, place)?);
        opened = true;
    }
    let browser = slot.as_mut().context("no browser window")?;
    browser.act(action).map(|view| (view, opened))
}

/// Closes the browser window kept for `key`, if there is one.
pub fn close_browser(key: &str) {
    let slot = BROWSERS.lock().ok().and_then(|mut browsers| browsers.remove(key));
    // Dropped outside the list's lock: ending a browser takes a moment.
    drop(slot);
}

/// Closes every browser window, when the app quits.
pub fn close_all_browsers() {
    let all: Vec<BrowserSlot> = BROWSERS.lock().map(|mut browsers| browsers.drain().map(|(_, slot)| slot).collect()).unwrap_or_default();
    drop(all);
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

    #[test]
    fn browsing_is_for_the_public_web_only() {
        let url = |raw: &str| url::Url::parse(raw).unwrap();
        for public in ["https://example.com/a", "http://docs.rs", "https://8.8.8.8/", "https://[2606:4700::1111]/"] {
            assert!(is_public(&url(public)), "{public}");
        }
        for private in [
            "http://localhost:3000/",
            "http://app.localhost/",
            "http://127.0.0.1:8080/",
            "http://10.0.0.5/",
            "http://192.168.1.1/admin",
            "http://172.16.4.4/",
            "http://169.254.169.254/latest/meta-data",
            "http://0.0.0.0/",
            "http://[::1]:9000/",
            "http://[fd00::1]/",
            "http://[fe80::1]/",
            "http://printer.local/",
            "http://intranet/",
            "http://build.corp/",
            "file:///etc/passwd",
            "chrome://settings",
        ] {
            assert!(!is_public(&url(private)), "{private}");
        }
        assert_eq!(search_url(" rust async & await ").as_str(), "https://duckduckgo.com/?q=rust+async+%26+await");
    }

    #[test]
    fn browsing_steps_are_read_exactly_or_refused() {
        assert_eq!(
            parse_browse(&json!({"action": "open", "url": "https://docs.rs/tokio"})).unwrap(),
            BrowseAction::Open(url::Url::parse("https://docs.rs/tokio").unwrap())
        );
        assert_eq!(
            parse_browse(&json!({"action": "search", "query": "tokio select"})).unwrap(),
            BrowseAction::Open(search_url("tokio select"))
        );
        assert_eq!(parse_browse(&json!({"action": "click", "text": " Pricing "})).unwrap(), BrowseAction::ClickText("Pricing".into()));
        assert_eq!(parse_browse(&json!({"action": "click", "selector": "#go"})).unwrap(), BrowseAction::ClickSelector("#go".into()));
        assert_eq!(parse_browse(&json!({"action": "click", "x": 120, "y": 40.5})).unwrap(), BrowseAction::ClickAt(120., 40.5));
        assert_eq!(
            parse_browse(&json!({"action": "type", "text": "socks", "enter": true})).unwrap(),
            BrowseAction::Type { selector: None, text: "socks".into(), enter: true }
        );
        assert_eq!(parse_browse(&json!({"action": "scroll", "direction": "up"})).unwrap(), BrowseAction::Scroll { up: true });
        assert_eq!(parse_browse(&json!({"action": "scroll"})).unwrap(), BrowseAction::Scroll { up: false });
        assert_eq!(parse_browse(&json!({"action": "back"})).unwrap(), BrowseAction::Back);
        assert_eq!(parse_browse(&json!({"action": "look", "from": 6000})).unwrap(), BrowseAction::Look { from: 6000 });
        for refused in [
            json!({"action": "open"}),
            json!({"action": "open", "url": "file:///etc/passwd"}),
            json!({"action": "click"}),
            json!({"action": "type", "text": ""}),
            json!({"action": "type", "text": "x".repeat(TYPE_LIMIT + 1)}),
            json!({"action": "download", "url": "https://example.com/a.zip"}),
            json!({}),
        ] {
            assert!(parse_browse(&refused).is_err(), "{refused}");
        }
    }

    /// A real browser kept open across steps: follow a link by its words,
    /// type and press Enter, read on, go back; a page on this machine stays
    /// out of reach of a browser that is for the web.
    #[test]
    fn browses_real_pages_step_by_step() {
        let Some(_) = find_browser() else {
            panic!("this test needs Chrome, Chromium, Edge or Brave installed");
        };
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        std::thread::spawn(move || {
            for stream in listener.incoming().flatten() {
                use std::io::{Read as _, Write as _};
                let mut stream = stream;
                let mut request = [0u8; 2048];
                let read = stream.read(&mut request).unwrap_or(0);
                let request = String::from_utf8_lossy(&request[..read]).to_string();
                let path = request.split_whitespace().nth(1).unwrap_or("/").to_string();
                let body = if path.starts_with("/docs") {
                    let long: String = (0..400).map(|line| format!("<p>Line {line} of the guide.</p>")).collect();
                    format!("<!doctype html><title>Guide</title><h1>The guide</h1>{long}")
                } else if path.starts_with("/find") {
                    format!("<!doctype html><title>Results</title><p>Results for {}</p>", path.split("q=").nth(1).unwrap_or(""))
                } else {
                    "<!doctype html><title>Home</title><h1>Home</h1>\
                     <a href=\"/docs\" target=\"_blank\">Read the guide</a> <a href=\"/find?q=old\">Old search</a>\
                     <form action=\"/find\"><input name=\"q\" id=\"q\"></form>"
                        .to_string()
                };
                let _ = write!(stream, "HTTP/1.1 200 OK\r\nContent-Type: text/html\r\nContent-Length: {}\r\nConnection: close\r\n\r\n", body.len());
                let _ = stream.write_all(body.as_bytes());
            }
        });
        let home = url::Url::parse(&format!("http://127.0.0.1:{port}/")).unwrap();

        // The test's own pages are on this machine, so it lets those open.
        let mut browser = Browser::start_for(false, None, |url| is_local(url)).expect("the browser starts");
        let view = browser.act(&BrowseAction::Open(home.clone())).expect("opens the page");
        assert_eq!(view.title, "Home");
        assert!(view.links.iter().any(|(words, to)| words == "Read the guide" && to.ends_with("/docs")), "{:?}", view.links);
        use base64::Engine as _;
        let png = base64::engine::general_purpose::STANDARD.decode(&view.screenshot).unwrap();
        assert_eq!(&png[..8], b"\x89PNG\r\n\x1a\n", "a real PNG screenshot");

        // A link that wants a new tab opens in the one being watched.
        let guide = browser.act(&BrowseAction::ClickText("read the guide".into())).expect("follows the link");
        assert_eq!(guide.title, "Guide");
        assert!(guide.text.starts_with("The guide"), "{}", &guide.text[..40]);
        assert!(guide.text_total > TEXT_LIMIT, "a long page: {}", guide.text_total);
        // Reading on from where the first part stopped.
        let more = browser.act(&BrowseAction::Look { from: TEXT_LIMIT }).expect("reads on");
        assert_eq!(more.text_from, TEXT_LIMIT);
        assert!(more.text.contains("of the guide") && !more.text.starts_with("The guide"));

        let back = browser.act(&BrowseAction::Back).expect("goes back");
        assert_eq!(back.title, "Home");
        let typed = browser
            .act(&BrowseAction::Type { selector: Some("#q".into()), text: "warm socks".into(), enter: true })
            .expect("types and sends");
        assert_eq!(typed.title, "Results");
        assert!(typed.text.contains("Results for warm+socks"), "{}", typed.text);
        assert!(browser.act(&BrowseAction::ClickText("no such words".into())).is_err());
        drop(browser);

        // The real thing is for the public web: this machine stays out of reach.
        let mut web_only = Browser::start_for(false, None, is_public).expect("the browser starts");
        let refused = web_only.act(&BrowseAction::Open(home)).unwrap_err().to_string();
        assert!(refused.contains("isn't a page on the web"), "{refused}");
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
