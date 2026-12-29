//! OpenAI Chat Completions adapter.

use anyhow::{anyhow, bail, Result};
use serde_json::{json, Value};

use super::sse::SseEvent;
use super::{Completion, RequestSpec, Usage};

/// Build the JSON request body for `/chat/completions`.
pub(super) fn build_body(spec: &RequestSpec<'_>) -> Value {
    let mut messages = Vec::new();
    if !spec.system.is_empty() {
        messages.push(json!({"role": "system", "content": spec.system}));
    }
    messages.push(json!({"role": "user", "content": spec.prompt}));
    let mut body = json!({
        "model": spec.model,
        "messages": messages,
        "stream": spec.stream,
    });
    if spec.stream {
        // Ask OpenAI-compatible gateways to send the trailing usage chunk.
        body["stream_options"] = json!({"include_usage": true});
    }
    body
}

/// Parse a non-streaming Chat Completions response.
pub(super) fn parse_response(value: &Value) -> Result<Completion> {
    if value.get("error").is_some_and(|error| !error.is_null()) {
        bail!("Provider returned an error response");
    }
    let choice = value.get("choices").and_then(|choices| choices.get(0));
    let text = choice
        .and_then(|choice| choice.get("message"))
        .map(|message| super::text_from_content(message.get("content")))
        .unwrap_or_default();
    let stop_reason = choice
        .and_then(|choice| choice.get("finish_reason"))
        .and_then(Value::as_str)
        .filter(|reason| !reason.is_empty())
        .map(str::to_string);
    let usage = parse_usage(value.get("usage"));
    super::complete_output(text, usage, stop_reason)
}

pub(super) fn parse_usage(value: Option<&Value>) -> Option<Usage> {
    let usage = value?;
    let input_tokens = usage.get("prompt_tokens")?.as_u64()?;
    let output_tokens = usage.get("completion_tokens")?.as_u64()?;
    let cache_read_tokens = usage
        .pointer("/prompt_tokens_details/cached_tokens")
        .and_then(Value::as_u64)
        .unwrap_or(0);
    Some(Usage {
        input_tokens,
        output_tokens,
        cache_read_tokens,
        cache_write_tokens: 0,
    })
}

/// Incremental state for a streamed Chat Completions response.
#[derive(Default)]
pub(super) struct StreamState {
    text: String,
    usage: Option<Usage>,
    stop_reason: Option<String>,
    done: bool,
}

impl StreamState {
    /// Apply one SSE event. Returns `true` after `[DONE]` so later duplicate
    /// terminal events are ignored.
    #[cfg(test)]
    pub(super) fn event(&mut self, event: &SseEvent) -> Result<bool> {
        self.event_with(event, &mut |_| {})
    }

    /// Apply one SSE event and forward each text delta to `on_delta` as soon
    /// as it arrives.
    pub(super) fn event_with(
        &mut self,
        event: &SseEvent,
        on_delta: &mut dyn FnMut(&str),
    ) -> Result<bool> {
        if self.done {
            return Ok(true);
        }
        let data = event.data.trim();
        if data.is_empty() {
            return Ok(false);
        }
        if data == "[DONE]" {
            self.done = true;
            return Ok(true);
        }
        let value: Value = serde_json::from_str(data)
            .map_err(|_| anyhow!("Provider stream contained invalid JSON"))?;
        // Capture usage even when the same event reports an error.
        if let Some(usage) = parse_usage(value.get("usage")) {
            self.usage = Some(usage);
        }
        if value.get("error").is_some_and(|error| !error.is_null()) {
            bail!("Provider stream returned an error event");
        }
        if let Some(choice) = value.get("choices").and_then(|choices| choices.get(0)) {
            if let Some(delta) = choice.get("delta") {
                let piece = super::text_from_content(delta.get("content"));
                if !piece.is_empty() {
                    self.text.push_str(&piece);
                    on_delta(&piece);
                }
            }
            if let Some(reason) = choice.get("finish_reason").and_then(Value::as_str) {
                if !reason.is_empty() {
                    self.stop_reason = Some(reason.to_string());
                }
            }
        }
        Ok(false)
    }

    pub(super) fn usage(&self) -> Option<Usage> {
        self.usage.clone()
    }

    pub(super) fn stop_reason(&self) -> Option<String> {
        self.stop_reason.clone()
    }

    pub(super) fn complete(self) -> Result<Completion> {
        if !self.done && self.stop_reason.is_none() {
            bail!("Provider stream ended before completion (incomplete stream)");
        }
        super::complete_output(self.text, self.usage, self.stop_reason)
    }
}
