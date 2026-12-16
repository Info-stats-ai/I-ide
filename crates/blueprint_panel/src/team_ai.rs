//! The team's AI on this person's own key, in sessions they own.
//!
//! Assigning tasks, discussion summaries, triage, the reference and "@agent"
//! are asked for by the team, not by one person's chat. The server writes the
//! prompt and asks the session owner's app to make the call. The key stays on
//! this computer; only the model's answer goes back (see `owner_ai.rs` on the
//! server).

use futures::StreamExt as _;
use gpui::{App, AsyncApp, Context, WeakEntity};
use language_model::{
    LanguageModel, LanguageModelCostInfo, LanguageModelProvider, LanguageModelRegistry, LanguageModelRequest,
    LanguageModelRequestMessage, Role, TokenUsage,
};
use serde::Deserialize;
use std::sync::Arc;
use util::ResultExt as _;

use crate::{BlueprintMessage, BlueprintPanel, NoticeTone, estimate_local_cost_usd};

/// Calls worked on at a time; the server never asks for more.
const CALLS_AT_ONCE: usize = 4;
/// More than the longest prompt the server writes (about 100,000).
const MAX_PROMPT_CHARS: usize = 400_000;
const MAX_ANSWER_TOKENS: u64 = 4096;

const USES_YOUR_KEY: &str = "In sessions you own, the team's AI (assigning tasks, summaries, triage and @agent) runs on your AI key, on its cheapest model. It stops at the session's daily limit.";

#[derive(Debug, Deserialize)]
pub(crate) struct CallMessage {
    role: String,
    content: String,
}

/// One call the server asked this app to make.
#[derive(Debug, Deserialize)]
pub(crate) struct TeamAiCall {
    pub(crate) call_id: u64,
    #[serde(default)]
    purpose: String,
    system: String,
    messages: Vec<CallMessage>,
    #[serde(default)]
    max_tokens: Option<u64>,
}

impl TeamAiCall {
    fn prompt_chars(&self) -> usize {
        self.system.len() + self.messages.iter().map(|message| message.content.len()).sum::<usize>()
    }

    /// A plain question: no tools, so whatever the team's words say, the
    /// model can only write an answer.
    fn into_request(self) -> LanguageModelRequest {
        let message = |role, text: String| LanguageModelRequestMessage {
            role,
            content: vec![text.into()],
            cache: false,
            reasoning_details: None,
        };
        let mut messages = vec![message(Role::System, self.system)];
        messages.extend(self.messages.into_iter().map(|said| {
            message(if said.role == "assistant" { Role::Assistant } else { Role::User }, said.content)
        }));
        LanguageModelRequest {
            messages,
            max_output_tokens: Some(self.max_tokens.unwrap_or(MAX_ANSWER_TOKENS).min(MAX_ANSWER_TOKENS)),
            ..Default::default()
        }
    }
}

/// What a model costs to use, to compare two; `None` when nobody says.
fn price(model: &LanguageModel) -> Option<f64> {
    match model.cost_info.as_ref()? {
        LanguageModelCostInfo::TokenCost { input_token_cost_per_1m, output_token_cost_per_1m } => {
            Some(input_token_cost_per_1m + output_token_cost_per_1m)
        }
        LanguageModelCostInfo::RequestCost { .. } => None,
    }
}

/// The model the team's AI runs on: the cheap one of this person's Claude
/// key, or else of the provider they use for their own AI. `chosen` is the
/// model they picked there, used when it's no dearer than the cheap one.
pub(crate) fn team_model(chosen: Option<&LanguageModel>, cx: &App) -> Option<(Arc<dyn LanguageModelProvider>, LanguageModel)> {
    let registry = LanguageModelRegistry::read_global(cx);
    if let Some(claude) = registry.provider(&language_model::ANTHROPIC_PROVIDER_ID)
        && claude.is_authenticated(cx)
        && let Some(model) = claude.default_fast_model(cx)
    {
        return Some((claude, model));
    }
    let chosen = chosen.cloned().or_else(|| registry.default_model())?;
    let provider = registry.provider(&chosen.provider_id).filter(|provider| provider.is_authenticated(cx))?;
    let model = match provider.default_fast_model(cx) {
        Some(fast) if price(&chosen).zip(price(&fast)).is_none_or(|(chosen, fast)| fast < chosen) => fast,
        Some(_) => chosen,
        None => return None,
    };
    Some((provider, model))
}

impl BlueprintPanel {
    /// Tells the server whether this app can make the team's AI calls: only
    /// in a session this person owns, and only with a key. Says it again when
    /// that changes, and nothing when it hasn't.
    pub(crate) fn offer_team_ai(&mut self, cx: &mut Context<Self>) {
        if !self.server_uses_owner_ai || self.outgoing.is_none() {
            return;
        }
        let ready = self.is_owner && team_model(self.selected_model.as_ref(), cx).is_some();
        if self.team_ai_offered == ready {
            return;
        }
        self.team_ai_offered = ready;
        self.send_wire_message(BlueprintMessage::AiReady { ready }, cx);
    }

    /// Makes one call for the team with this person's key and sends back
    /// what the model wrote.
    pub(crate) fn make_team_ai_call(&mut self, call: TeamAiCall, cx: &mut Context<Self>) {
        let call_id = call.call_id;
        let model = team_model(self.selected_model.as_ref(), cx);
        let refusal = if !self.is_owner {
            Some("this session isn't theirs")
        } else if self.team_ai_calls.len() >= CALLS_AT_ONCE {
            Some("it's busy with other calls")
        } else if call.prompt_chars() > MAX_PROMPT_CHARS {
            Some("the question is too long")
        } else {
            None
        };
        let (provider, model) = match (refusal, model) {
            (None, Some(model)) => model,
            (refusal, _) => {
                let error = refusal.unwrap_or("there's no AI key in their app").to_string();
                self.send_wire_message(BlueprintMessage::ai_failed(call_id, error), cx);
                return;
            }
        };
        self.send_wire_message(BlueprintMessage::AiTaken { call_id }, cx);
        if !self.team_ai_told {
            self.team_ai_told = true;
            self.push_notice(NoticeTone::Info, USES_YOUR_KEY.into(), cx);
        }
        log::info!("I-mode team AI: a {} call on {}", call.purpose, model.id.0);
        let request = call.into_request();
        let task = cx.spawn(async move |this, cx| {
            let answered = answer(&provider, &model, request, cx).await;
            finish(&this, call_id, &model, answered, cx);
        });
        self.team_ai_calls.insert(call_id, task);
    }
}

async fn answer(
    provider: &Arc<dyn LanguageModelProvider>,
    model: &LanguageModel,
    request: LanguageModelRequest,
    cx: &mut AsyncApp,
) -> Result<(String, TokenUsage), String> {
    let mut stream = provider.stream_completion_text(model, request, cx).await.map_err(|error| error.to_string())?;
    let mut text = String::new();
    while let Some(chunk) = stream.stream.next().await {
        text.push_str(&chunk.map_err(|error| error.to_string())?);
    }
    // Complete only once the stream has ended.
    let usage = *stream.last_token_usage.lock();
    Ok((text, usage))
}

fn finish(
    this: &WeakEntity<BlueprintPanel>,
    call_id: u64,
    model: &LanguageModel,
    answered: Result<(String, TokenUsage), String>,
    cx: &mut AsyncApp,
) {
    this.update(cx, |panel, cx| {
        panel.team_ai_calls.remove(&call_id);
        let message = match answered {
            Ok((text, usage)) => {
                let cost_usd = estimate_local_cost_usd(model, &usage);
                // It's this person's key, so it's part of what they used.
                panel.local_usage_tokens += usage.total_tokens();
                panel.local_usage_cost_usd += cost_usd.unwrap_or(0.0);
                BlueprintMessage::AiAnswer {
                    call_id,
                    text,
                    error: None,
                    model: model.id.0.to_string(),
                    input_tokens: usage.input_tokens + usage.cache_read_input_tokens + usage.cache_creation_input_tokens,
                    output_tokens: usage.output_tokens,
                    cost_usd,
                }
            }
            Err(error) => {
                log::warn!("I-mode team AI: the call failed: {error}");
                // Why stays in this person's log; the team only hears that
                // it failed.
                BlueprintMessage::ai_failed(call_id, "the AI service refused or failed".to_string())
            }
        };
        panel.send_wire_message(message, cx);
        cx.notify();
    })
    .log_err();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_servers_question_becomes_a_plain_request() {
        let call: TeamAiCall = serde_json::from_str(
            r#"{"type":"ai_call","call_id":3,"purpose":"tasks","system":"Plan it.","max_tokens":999999,
                "messages":[{"role":"user","content":"a"},{"role":"assistant","content":"b"},{"role":"user","content":"c"}]}"#,
        )
        .unwrap();
        assert_eq!(call.prompt_chars(), "Plan it.abc".len());
        let request = call.into_request();
        let roles: Vec<Role> = request.messages.iter().map(|message| message.role).collect();
        assert_eq!(roles, [Role::System, Role::User, Role::Assistant, Role::User]);
        assert!(request.tools.is_empty(), "the team's words can't make it do anything but answer");
        assert_eq!(request.max_output_tokens, Some(MAX_ANSWER_TOKENS), "never more than agreed");
    }
}
