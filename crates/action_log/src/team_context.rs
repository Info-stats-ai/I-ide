//! The team's shared picture, for agents that aren't part of the team session
//! themselves (the Agent panel): the collaboration panel registers a provider
//! while it's in a session, and an agent asks for it only when a question
//! needs it, so private chats stay private and pay nothing otherwise.

use gpui::{App, Global};
use std::sync::Arc;

type Provider = Arc<dyn Fn(&App) -> Option<String>>;

#[derive(Default)]
struct TeamContextProvider(Option<Provider>);

impl Global for TeamContextProvider {}

/// A short "what changed around you" note that the Agent panel adds to every
/// model request while it works, so team decisions and the other AI's progress
/// reach it between steps instead of only when it thinks to ask.
#[derive(Default)]
struct LiveBriefProvider(Option<Provider>);

impl Global for LiveBriefProvider {}

pub fn set_live_brief_provider(cx: &mut App, provider: impl Fn(&App) -> Option<String> + 'static) {
    cx.default_global::<LiveBriefProvider>().0 = Some(Arc::new(provider));
}

/// The live note, or `None` when there's nothing around this person's AI.
pub fn live_brief(cx: &App) -> Option<String> {
    let provider = cx.try_global::<LiveBriefProvider>()?.0.clone()?;
    provider(cx).filter(|text| !text.trim().is_empty())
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
