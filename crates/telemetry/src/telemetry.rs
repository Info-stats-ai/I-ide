//! See [Telemetry in Zed](https://i-ide.dev/docs/telemetry) for additional information.
use futures::channel::mpsc;
pub use serde_json;
use std::sync::OnceLock;
pub use telemetry_events::FlexibleEvent as Event;

/// Macro to create telemetry events and send them to the telemetry queue.
///
/// By convention, the name should be "Noun Verbed", e.g. "Keymap Changed"
/// or "Project Diagnostics Opened".
///
/// The properties can be any value that implements serde::Serialize.
///
/// ```
/// # let url = "https://example.com";
/// telemetry::event!("Keymap Changed", version = "1.0.0");
/// telemetry::event!("Documentation Viewed", url, source = "Extension Upsell");
/// ```
///
/// If you want to debug logging in development, export `RUST_LOG=telemetry=trace`
#[macro_export]
macro_rules! event {
    ($name:expr) => {{
        let event = $crate::Event {
            event_type: $name.to_string(),
            event_properties: std::collections::HashMap::new(),
        };
        $crate::send_event(event);
    }};
    ($name:expr, $($key:ident $(= $value:expr)?),+ $(,)?) => {{
        let event = $crate::Event {
            event_type: $name.to_string(),
            event_properties: std::collections::HashMap::from([
                $(
                    (stringify!($key).to_string(),
                        $crate::serde_json::value::to_value(&$crate::serialize_property!($key $(= $value)?))
                            .unwrap_or_else(|_| $crate::serde_json::to_value(&()).unwrap())
                    ),
                )+
            ]),
        };
        $crate::send_event(event);
    }};
}

#[macro_export]
macro_rules! serialize_property {
    ($key:ident) => {
        $key
    };
    ($key:ident = $value:expr) => {
        $value
    };
}

/// I's own count of which parts of the app are used: a name for each kind of
/// thing done ("asked_their_ai") and how many times since it was last sent.
/// Names and counts only: nothing of what was typed, opened or said is kept.
static DONE: std::sync::Mutex<Option<std::collections::HashMap<&'static str, u64>>> = std::sync::Mutex::new(None);

/// Counts one more `name`: lower case words joined with underscores.
pub fn did(name: &'static str) {
    if let Ok(mut done) = DONE.lock() {
        *done.get_or_insert_with(Default::default).entry(name).or_insert(0) += 1;
    }
}

/// Everything counted since the last call; the count starts again.
pub fn take_done() -> std::collections::HashMap<&'static str, u64> {
    DONE.lock().ok().and_then(|mut done| done.take()).unwrap_or_default()
}

/// Puts back counts that couldn't be sent, to go with the next ones.
pub fn put_back(done: std::collections::HashMap<&'static str, u64>) {
    if let Ok(mut kept) = DONE.lock() {
        let kept = kept.get_or_insert_with(Default::default);
        for (name, times) in done {
            *kept.entry(name).or_insert(0) += times;
        }
    }
}

/// The few of the editor's own events that say which part of the app was
/// used, under the name I counts them by.
fn counted_as(event: &str) -> Option<&'static str> {
    Some(match event {
        "Project Opened" => "opened_a_project",
        "Git Committed" => "committed_with_git",
        "Git Pushed" => "pushed_with_git",
        "Git Pulled" => "pulled_with_git",
        "Git Commit Message Generated" => "had_ai_write_a_commit_message",
        "Extension Installed" => "installed_an_extension",
        "Settings Viewed" => "opened_settings",
        _ => return None,
    })
}

pub fn send_event(event: Event) {
    if let Some(name) = counted_as(&event.event_type) {
        did(name);
    }
    if let Some(queue) = TELEMETRY_QUEUE.get() {
        queue.unbounded_send(event).ok();
    }
}

pub fn init(tx: mpsc::UnboundedSender<Event>) {
    TELEMETRY_QUEUE.set(tx).ok();
}

static TELEMETRY_QUEUE: OnceLock<mpsc::UnboundedSender<Event>> = OnceLock::new();
