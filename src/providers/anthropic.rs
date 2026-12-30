//! Anthropic Messages adapter.

use anyhow::{anyhow, bail, Result};
use serde_json::{json, Value};

use super::sse::SseEvent;
use super::{Completion, RequestSpec, Usage};

/// Anthropic API version header sent with every request.
pub(super) const VERSION: &str = "2023-06-01";
/// Required `max_tokens` value; responses are bounded by the request timeout
/// and response size limits as well.
const DEFAULT_MAX_TOKENS: u64 = 4096;
/// Larger output ceiling used only for project-scope coding generation
/// (worker edit patches, lead planning, integration review and conflict
/// resolution), which can be too large to fit in the default output allowance.
pub(super) const EXTENDED_MAX_TOKENS: u64 = 16384;

/// Build the JSON request body for `/messages`.
pub(super) fn build_body(spec: &RequestSpec<'_>) -> Value {
    let max_tokens = spec.max_tokens.unwrap_or(DEFAULT_MAX_TOKENS);
    let mut body = json!({
        "model": spec.model,
        "max_tokens": max_tokens,
        "messages": [{"role": "user", "content": spec.prompt}],
        "stream": spec.stream,
    });
    if !spec.system.is_empty() {
        body["system"] = json!(spec.system);
    }
    body
}

/// Usage fields observed across `message_start` and `message_delta`. Missing
/// fields stay `None` so partial reports are recorded as missing usage.
#[derive(Default, Clone, Copy, Debug)]
struct UsageSnapshot {
    input_tokens: Option<u64>,
    output_tokens: Option<u64>,
    cache_read_tokens: Option<u64>,
    cache_write_tokens: Option<u64>,
}

impl UsageSnapshot {
    /// Merge one cumulative counter. Streaming deltas may serialize counters
    /// that were not updated by that event as zero; a zero never replaces a
    /// previously reported positive count.
    fn merge_counter(slot: &mut Option<u64>, value: Option<u64>) {
        if let Some(value) = value {
            if value > 0 || slot.is_none() || *slot == Some(0) {
                *slot = Some(value);
            }
        }
    }

    /// Merge a usage object, overwriting each present field with the latest value.
    fn merge_from(&mut self, usage: &Value) {
        let field = |name: &str| usage.get(name).and_then(Value::as_u64);
        Self::merge_counter(&mut self.input_tokens, field("input_tokens"));
        Self::merge_counter(&mut self.output_tokens, field("output_tokens"));
        Self::merge_counter(
            &mut self.cache_read_tokens,
            field("cache_read_input_tokens"),
        );
        let cache_write =
            field("cache_creation_input_tokens").or_else(|| cache_creation_total(usage));
        Self::merge_counter(&mut self.cache_write_tokens, cache_write);
    }

    fn into_usage(self) -> Option<Usage> {
        Some(Usage {
            input_tokens: self.input_tokens?,
            output_tokens: self.output_tokens?,
            cache_read_tokens: self.cache_read_tokens.unwrap_or(0),
            cache_write_tokens: self.cache_write_tokens.unwrap_or(0),
        })
    }
}

/// Some API versions report the cache-write breakdown in a nested
/// `cache_creation` object instead of the flat `cache_creation_input_tokens`.
fn cache_creation_total(usage: &Value) -> Option<u64> {
    let creation = usage.get("cache_creation")?.as_object()?;
    let mut found = false;
    let mut total = 0u64;
    for value in creation.values() {
        if let Some(value) = value.as_u64() {
            found = true;
            total = total.saturating_add(value);
        }
    }
    found.then_some(total)
}

/// Extract usage from a non-streaming Messages response value.
pub(super) fn parse_usage(value: &Value) -> Option<Usage> {
    let mut snapshot = UsageSnapshot::default();
    if let Some(usage) = value
        .get("usage")
        .or_else(|| value.pointer("/message/usage"))
    {
        snapshot.merge_from(usage);
    }
    snapshot.into_usage()
}

/// Parse a non-streaming Messages reply.
pub(super) fn parse_response(value: &Value) -> Result<Completion> {
    if value.get("type").and_then(Value::as_str) == Some("error")
        || value.get("error").is_some_and(|error| !error.is_null())
    {
        bail!("Provider returned an error response");
    }
    let mut text = String::new();
    if let Some(content) = value.get("content").and_then(Value::as_array) {
        for block in content {
            if block.get("type").and_then(Value::as_str) == Some("text") {
                if let Some(piece) = block.get("text").and_then(Value::as_str) {
                    text.push_str(piece);
                }
            }
        }
    }
    let stop_reason = value
        .get("stop_reason")
        .and_then(Value::as_str)
        .map(str::to_string);
    super::complete_output(text, parse_usage(value), stop_reason)
}

/// Incremental state for a streamed Messages reply.
#[derive(Default)]
pub(super) struct StreamState {
    text: String,
    usage: UsageSnapshot,
    stop_reason: Option<String>,
    stopped: bool,
}

impl StreamState {
    /// Apply one SSE event. Returns `true` on `message_stop` so later duplicate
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
        if self.stopped {
            return Ok(true);
        }
        let data = event.data.trim();
        if data.is_empty() {
            return Ok(false);
        }
        let value: Value = serde_json::from_str(data)
            .map_err(|_| anyhow!("Provider stream contained invalid JSON"))?;
        let kind = value
            .get("type")
            .and_then(Value::as_str)
            .or(event.event.as_deref())
            .unwrap_or_default();
        // Usage can be split across events and nested in `message` on
        // `message_start`; capture any usage-bearing event before dispatch so
        // the final counters are merged exactly once.
        if let Some(usage) = value.get("usage") {
            self.usage.merge_from(usage);
        }
        if let Some(usage) = value.pointer("/message/usage") {
            self.usage.merge_from(usage);
        }
        match kind {
            "message_start" => Ok(false),
            "content_block_delta" => {
                if let Some(delta) = value.get("delta") {
                    if delta.get("type").and_then(Value::as_str) == Some("text_delta") {
                        if let Some(text) = delta.get("text").and_then(Value::as_str) {
                            if !text.is_empty() {
                                self.text.push_str(text);
                                on_delta(text);
                            }
                        }
                    }
                }
                Ok(false)
            }
            "message_delta" => {
                if let Some(delta) = value.get("delta") {
                    if let Some(reason) = delta.get("stop_reason").and_then(Value::as_str) {
                        if !reason.is_empty() {
                            self.stop_reason = Some(reason.to_string());
                        }
                    }
                }
                Ok(false)
            }
            "message_stop" => {
                self.stopped = true;
                Ok(true)
            }
            "error" => bail!("Provider stream returned an error event"),
            "ping" => Ok(false),
            _ => {
                if value.get("error").is_some_and(|error| !error.is_null()) {
                    bail!("Provider stream returned an error event");
                }
                Ok(false)
            }
        }
    }

    pub(super) fn usage(&self) -> Option<Usage> {
        let snapshot = self.usage;
        snapshot.into_usage()
    }

    pub(super) fn stop_reason(&self) -> Option<String> {
        self.stop_reason.clone()
    }

    pub(super) fn complete(self) -> Result<Completion> {
        if !self.stopped {
            bail!("Provider stream ended before completion (incomplete stream)");
        }
        super::complete_output(self.text, self.usage.into_usage(), self.stop_reason)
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
    fn merges_split_stream_usage_counters_without_inventing_zeroes() {
        let mut state = StreamState::default();
        // `message_start` may omit output tokens and only report input/cache
        // counters; they must be combined with the final `message_delta`.
        state
            .event(&event(
                r#"{"type":"message_start","message":{"usage":{"input_tokens":10,"cache_read_input_tokens":2,"cache_creation_input_tokens":3}}}"#,
            ))
            .unwrap();
        state
            .event(&event(
                r#"{"type":"content_block_delta","delta":{"type":"text_delta","text":"ok"}}"#,
            ))
            .unwrap();
        state
            .event(&event(
                r#"{"type":"message_delta","delta":{"stop_reason":"end_turn"},"usage":{"output_tokens":7}}"#,
            ))
            .unwrap();
        state.event(&event(r#"{"type":"message_stop"}"#)).unwrap();
        let usage = state.complete().unwrap().usage.unwrap();
        assert_eq!((usage.input_tokens, usage.output_tokens), (10, 7));
        assert_eq!((usage.cache_read_tokens, usage.cache_write_tokens), (2, 3));

        // A partial report with only one required counter stays missing rather
        // than synthesizing a zero for the absent counter.
        assert!(parse_usage(&json!({"usage": {"input_tokens": 10}})).is_none());
        let mut partial = StreamState::default();
        partial
            .event(&event(
                r#"{"type":"message_start","message":{"usage":{"input_tokens":10}}}"#,
            ))
            .unwrap();
        assert!(partial.usage().is_none());
    }

    #[test]
    fn zero_placeholder_delta_preserves_earlier_stream_counters() {
        let mut state = StreamState::default();
        state
            .event(&event(
                r#"{"type":"message_start","message":{"usage":{"input_tokens":10,"output_tokens":1,"cache_read_input_tokens":2,"cache_creation_input_tokens":3}}}"#,
            ))
            .unwrap();
        state
            .event(&event(
                r#"{"type":"content_block_delta","delta":{"type":"text_delta","text":"ok"}}"#,
            ))
            .unwrap();
        state
            .event(&event(
                r#"{"type":"message_delta","delta":{"stop_reason":"end_turn"},"usage":{"input_tokens":0,"output_tokens":7,"cache_read_input_tokens":0,"cache_creation_input_tokens":0}}"#,
            ))
            .unwrap();
        state.event(&event(r#"{"type":"message_stop"}"#)).unwrap();
        let usage = state.complete().unwrap().usage.unwrap();
        assert_eq!((usage.input_tokens, usage.output_tokens), (10, 7));
        assert_eq!((usage.cache_read_tokens, usage.cache_write_tokens), (2, 3));
    }

    #[test]
    fn parses_nested_cache_creation_and_late_usage_events() {
        let usage = parse_usage(&json!({
            "usage": {
                "input_tokens": 1,
                "output_tokens": 2,
                "cache_creation": {
                    "ephemeral_5m_input_tokens": 4,
                    "ephemeral_1h_input_tokens": 2
                }
            }
        }))
        .unwrap();
        assert_eq!(usage.cache_write_tokens, 6);

        let mut state = StreamState::default();
        state
            .event(&event(
                r#"{"type":"message_start","message":{"usage":{"input_tokens":4}}}"#,
            ))
            .unwrap();
        state
            .event(&event(
                r#"{"type":"content_block_delta","delta":{"type":"text_delta","text":"ok"}}"#,
            ))
            .unwrap();
        state
            .event(&event(
                r#"{"type":"message_stop","usage":{"output_tokens":9}}"#,
            ))
            .unwrap();
        let usage = state.complete().unwrap().usage.unwrap();
        assert_eq!((usage.input_tokens, usage.output_tokens), (4, 9));
    }
}
