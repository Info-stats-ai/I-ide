//! What the Agent panel's AI (the left panel) is doing, for the user's other
//! AI in the I-mode panel. Each Agent panel thread records its task, each tool
//! it uses and how its turn ended; the I-mode panel reads new entries and
//! decides, by the user's "Your two AIs" choice and their sharing level, who
//! gets to see them. Several threads can run at once, so every entry names
//! its thread. Nothing here leaves the machine on its own, and it's only
//! touched on the main thread (it lives in the `App`).

use gpui::{App, Global};
use std::collections::VecDeque;

// Enough for a long conversation's questions and answers to outlast its
// tool steps, so the I-mode panel's AI can be given the conversation.
const KEEP: usize = 400;

/// How an entry moves a thread's turn along.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    /// The user gave the thread a task: a turn starts.
    Task,
    /// The thread used a tool, e.g. "Edit src/main.rs".
    Action,
    /// The turn ended well; `text` is the agent's last answer.
    Done,
    /// The turn ended with an error; `text` says what.
    Failed,
    /// The user stopped the turn.
    Stopped,
    /// The thread is waiting for the user to approve something (`text`).
    Waiting,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Activity {
    pub thread: String,
    pub kind: Kind,
    pub text: String,
    /// For a finished turn, the tokens it used, when known.
    pub tokens: Option<u64>,
    /// Increases with every entry, so a reader can ask for what's new.
    pub seq: u64,
}

#[derive(Default)]
struct PartnerActivity {
    entries: VecDeque<Activity>,
    next_seq: u64,
    // Called (deferred) after every new entry, so readers react at once
    // instead of checking on a timer.
    listeners: Vec<std::rc::Rc<dyn Fn(&mut App)>>,
}

/// Runs `listener` soon after each new entry.
pub fn on_record(cx: &mut App, listener: impl Fn(&mut App) + 'static) {
    cx.default_global::<PartnerActivity>().listeners.push(std::rc::Rc::new(listener));
}

impl Global for PartnerActivity {}

pub fn record(cx: &mut App, thread: &str, kind: Kind, text: String) {
    record_with_tokens(cx, thread, kind, text, None);
}

/// Like `record`, for a finished turn whose token use is known.
pub fn record_with_tokens(cx: &mut App, thread: &str, kind: Kind, text: String, tokens: Option<u64>) {
    let text: String = text.trim().chars().take(1_500).collect();
    if text.is_empty() && matches!(kind, Kind::Task | Kind::Action | Kind::Waiting) {
        return;
    }
    let log = cx.default_global::<PartnerActivity>();
    log.next_seq += 1;
    let seq = log.next_seq;
    log.entries.push_back(Activity { thread: thread.to_string(), kind, text, tokens, seq });
    while log.entries.len() > KEEP {
        log.entries.pop_front();
    }
    let listeners = log.listeners.clone();
    if !listeners.is_empty() {
        cx.defer(move |cx| {
            for listener in &listeners {
                listener(cx);
            }
        });
    }
}

/// Entries recorded after `seq`, oldest first.
pub fn since(cx: &App, seq: u64) -> Vec<Activity> {
    cx.try_global::<PartnerActivity>()
        .map(|log| log.entries.iter().filter(|entry| entry.seq > seq).cloned().collect())
        .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[gpui::test]
    fn readers_get_only_what_is_new_and_each_thread_is_named(cx: &mut gpui::TestAppContext) {
        cx.update(|cx| {
            assert!(since(cx, 0).is_empty());
            record(cx, "a", Kind::Task, "Add a due date".into());
            record(cx, "b", Kind::Task, "Write docs".into());
            record(cx, "a", Kind::Action, "   ".into());
            record(cx, "a", Kind::Action, "Edit src/tasks.rs".into());
            record(cx, "b", Kind::Stopped, String::new());
            let all = since(cx, 0);
            assert_eq!(
                all.iter().map(|entry| (entry.thread.as_str(), entry.kind)).collect::<Vec<_>>(),
                [("a", Kind::Task), ("b", Kind::Task), ("a", Kind::Action), ("b", Kind::Stopped)]
            );
            assert_eq!(since(cx, all[2].seq), vec![all[3].clone()]);
            for index in 0..KEEP + 50 {
                record(cx, "a", Kind::Action, format!("step {index}"));
            }
            assert_eq!(since(cx, 0).len(), KEEP);
        });
    }
}
