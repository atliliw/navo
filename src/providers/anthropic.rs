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
    /// Merge a usage object, overwriting each present field with the latest value.
    fn merge_from(&mut self, usage: &Value) {
        if let Some(value) = usage.get("input_tokens").and_then(Value::as_u64) {
            self.input_tokens = Some(value);
        }
        if let Some(value) = usage.get("output_tokens").and_then(Value::as_u64) {
            self.output_tokens = Some(value);
        }
        if let Some(value) = usage.get("cache_read_input_tokens").and_then(Value::as_u64) {
            self.cache_read_tokens = Some(value);
        }
        if let Some(value) = usage
            .get("cache_creation_input_tokens")
            .and_then(Value::as_u64)
        {
            self.cache_write_tokens = Some(value);
        }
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

/// Extract usage from a non-streaming Messages response value.
pub(super) fn parse_usage(value: &Value) -> Option<Usage> {
    let mut snapshot = UsageSnapshot::default();
    if let Some(usage) = value.get("usage") {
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
    let mut snapshot = UsageSnapshot::default();
    if let Some(usage) = value.get("usage") {
        snapshot.merge_from(usage);
    }
    let stop_reason = value
        .get("stop_reason")
        .and_then(Value::as_str)
        .map(str::to_string);
    super::complete_output(text, snapshot.into_usage(), stop_reason)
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
        match kind {
            "message_start" => {
                if let Some(usage) = value.pointer("/message/usage") {
                    self.usage.merge_from(usage);
                }
                Ok(false)
            }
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
                if let Some(usage) = value.get("usage") {
                    self.usage.merge_from(usage);
                }
                Ok(false)
            }
            "message_stop" => {
                self.stopped = true;
                Ok(true)
            }
            "error" => {
                if let Some(usage) = value.get("usage") {
                    self.usage.merge_from(usage);
                }
                bail!("Provider stream returned an error event")
            }
            "ping" => Ok(false),
            _ => {
                if value.get("error").is_some_and(|error| !error.is_null()) {
                    if let Some(usage) = value.get("usage") {
                        self.usage.merge_from(usage);
                    }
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
