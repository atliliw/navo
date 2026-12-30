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
    // Chat Completions uses `prompt_tokens`/`completion_tokens`; accept the
    // Responses-style names when a compatible OpenAI endpoint reports those.
    // Missing required counters stay missing instead of becoming zero.
    let input_tokens = ["prompt_tokens", "input_tokens"]
        .iter()
        .find_map(|key| usage.get(*key).and_then(Value::as_u64))?;
    let output_tokens = ["completion_tokens", "output_tokens"]
        .iter()
        .find_map(|key| usage.get(*key).and_then(Value::as_u64))?;
    let cache_read_tokens = [
        "/prompt_tokens_details/cached_tokens",
        "/input_tokens_details/cached_tokens",
    ]
    .iter()
    .find_map(|path| usage.pointer(path).and_then(Value::as_u64))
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

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn event(data: &str) -> SseEvent {
        SseEvent {
            event: None,
            data: data.to_string(),
        }
    }

    #[test]
    fn parses_usage_field_variants_and_rejects_partial_reports() {
        let standard = parse_usage(Some(&json!({
            "prompt_tokens": 4,
            "completion_tokens": 2,
            "prompt_tokens_details": {"cached_tokens": 1}
        })))
        .unwrap();
        assert_eq!((standard.input_tokens, standard.output_tokens), (4, 2));
        assert_eq!(standard.cache_read_tokens, 1);

        let responses_style = parse_usage(Some(&json!({
            "input_tokens": 5,
            "output_tokens": 3,
            "input_tokens_details": {"cached_tokens": 2}
        })))
        .unwrap();
        assert_eq!(
            (responses_style.input_tokens, responses_style.output_tokens),
            (5, 3)
        );
        assert_eq!(responses_style.cache_read_tokens, 2);

        assert!(parse_usage(Some(&json!({"prompt_tokens": 4}))).is_none());
        assert!(parse_usage(Some(&json!({"completion_tokens": 2}))).is_none());
        assert!(parse_usage(Some(&json!({}))).is_none());
    }

    #[test]
    fn stream_captures_final_usage_from_split_chunks_exactly_once() {
        let mut state = StreamState::default();
        state
            .event(&event(r#"{"choices":[{"delta":{"content":"ok"}}]}"#))
            .unwrap();
        state
            .event(&event(
                r#"{"choices":[{"delta":{},"finish_reason":"stop"}]}"#,
            ))
            .unwrap();
        let usage_chunk = r#"{"choices":[],"usage":{"prompt_tokens":4,"completion_tokens":2}}"#;
        state.event(&event(usage_chunk)).unwrap();
        // Repeating the same usage report must not double-count it.
        state.event(&event(usage_chunk)).unwrap();
        assert!(state.event(&event("[DONE]")).unwrap());
        let completion = state.complete().unwrap();
        let usage = completion.usage.unwrap();
        assert_eq!((usage.input_tokens, usage.output_tokens), (4, 2));
    }

    #[test]
    fn stream_captures_usage_on_the_finish_chunk() {
        let mut state = StreamState::default();
        state
            .event(&event(
                r#"{"choices":[{"delta":{"content":"ok"},"finish_reason":"stop"}],"usage":{"prompt_tokens":7,"completion_tokens":3}}"#,
            ))
            .unwrap();
        let completion = state.complete().unwrap();
        assert_eq!(completion.text, "ok");
        let usage = completion.usage.unwrap();
        assert_eq!((usage.input_tokens, usage.output_tokens), (7, 3));
    }
}
