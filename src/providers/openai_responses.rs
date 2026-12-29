//! OpenAI Responses adapter.

use anyhow::{anyhow, bail, Result};
use serde_json::{json, Value};

use super::sse::SseEvent;
use super::{Completion, RequestSpec, Usage};

/// Build the JSON request body for `/responses`.
pub(super) fn build_body(spec: &RequestSpec<'_>) -> Value {
    let mut body = json!({
        "model": spec.model,
        "input": spec.prompt,
        "stream": spec.stream,
        // Never persist remote conversation state between requests.
        "store": false,
    });
    if !spec.system.is_empty() {
        body["instructions"] = json!(spec.system);
    }
    body
}

fn output_text(value: &Value) -> String {
    let mut text = String::new();
    let Some(items) = value.get("output").and_then(Value::as_array) else {
        return text;
    };
    for item in items {
        if item.get("type").and_then(Value::as_str) != Some("message") {
            continue;
        }
        let Some(content) = item.get("content").and_then(Value::as_array) else {
            continue;
        };
        for block in content {
            if block.get("type").and_then(Value::as_str) == Some("output_text") {
                if let Some(piece) = block.get("text").and_then(Value::as_str) {
                    text.push_str(piece);
                }
            }
        }
    }
    text
}

pub(super) fn parse_usage(value: Option<&Value>) -> Option<Usage> {
    let usage = value?;
    let input_tokens = usage.get("input_tokens")?.as_u64()?;
    let output_tokens = usage.get("output_tokens")?.as_u64()?;
    let cache_read_tokens = usage
        .pointer("/input_tokens_details/cached_tokens")
        .and_then(Value::as_u64)
        .unwrap_or(0);
    Some(Usage {
        input_tokens,
        output_tokens,
        cache_read_tokens,
        cache_write_tokens: 0,
    })
}

fn check_terminal_status(value: &Value) -> Result<()> {
    if value.get("error").is_some_and(|error| !error.is_null()) {
        bail!("Provider returned an error response");
    }
    match value.get("status").and_then(Value::as_str) {
        Some("failed") => bail!("Provider reported a failed response"),
        Some("incomplete") => bail!("Provider returned an incomplete response"),
        Some("cancelled") | Some("canceled") => bail!("Provider response was cancelled"),
        _ => Ok(()),
    }
}

/// Parse a non-streaming Responses API reply.
pub(super) fn parse_response(value: &Value) -> Result<Completion> {
    check_terminal_status(value)?;
    let text = output_text(value);
    let stop_reason = value
        .get("status")
        .and_then(Value::as_str)
        .map(str::to_string);
    let usage = parse_usage(value.get("usage"));
    super::complete_output(text, usage, stop_reason)
}

/// Incremental state for a streamed Responses reply.
#[derive(Default)]
pub(super) struct StreamState {
    text: String,
    done_text: Option<String>,
    usage: Option<Usage>,
    stop_reason: Option<String>,
    completed: bool,
    /// Whether any visible text delta was already forwarded to progress.
    emitted: bool,
}

impl StreamState {
    /// Apply one SSE event. Returns `true` on `response.completed` so later
    /// duplicate terminal events are ignored.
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
        if self.completed {
            return Ok(true);
        }
        let data = event.data.trim();
        if data.is_empty() {
            return Ok(false);
        }
        if data == "[DONE]" {
            return Ok(self.completed);
        }
        let value: Value = serde_json::from_str(data)
            .map_err(|_| anyhow!("Provider stream contained invalid JSON"))?;
        let kind = value
            .get("type")
            .and_then(Value::as_str)
            .or(event.event.as_deref())
            .unwrap_or_default();
        match kind {
            "response.output_text.delta" => {
                if let Some(delta) = value.get("delta").and_then(Value::as_str) {
                    if !delta.is_empty() {
                        self.text.push_str(delta);
                        self.emitted = true;
                        on_delta(delta);
                    }
                }
                Ok(false)
            }
            "response.output_text.done" => {
                if let Some(text) = value.get("text").and_then(Value::as_str) {
                    self.done_text = Some(text.to_string());
                    if !self.emitted && !text.is_empty() {
                        self.emitted = true;
                        on_delta(text);
                    }
                }
                Ok(false)
            }
            "response.completed" => {
                if let Some(response) = value.get("response") {
                    if let Some(usage) = parse_usage(response.get("usage"))
                        .or_else(|| parse_usage(value.get("usage")))
                    {
                        self.usage = Some(usage);
                    }
                    if self.text.is_empty() && self.done_text.is_none() {
                        // Some gateways omit deltas and only send the final response.
                        let text = output_text(response);
                        if !text.is_empty() {
                            self.done_text = Some(text.clone());
                            if !self.emitted {
                                self.emitted = true;
                                on_delta(&text);
                            }
                        }
                    }
                    self.stop_reason = match response.get("status").and_then(Value::as_str) {
                        Some(status) if !status.is_empty() => Some(status.to_string()),
                        _ => Some("completed".to_string()),
                    };
                } else {
                    if let Some(usage) = parse_usage(value.get("usage")) {
                        self.usage = Some(usage);
                    }
                    self.stop_reason = Some("completed".to_string());
                }
                self.completed = true;
                Ok(true)
            }
            "response.failed" => {
                self.absorb_terminal(&value, "failed");
                bail!("Provider reported a failed response")
            }
            "response.incomplete" => {
                self.absorb_terminal(&value, "incomplete");
                bail!("Provider returned an incomplete response")
            }
            "response.cancelled" | "response.canceled" => {
                self.absorb_terminal(&value, "cancelled");
                bail!("Provider response was cancelled")
            }
            "error" => {
                self.absorb_terminal(&value, "error");
                bail!("Provider stream returned an error event")
            }
            _ => {
                if value.get("error").is_some_and(|error| !error.is_null()) {
                    self.absorb_terminal(&value, "error");
                    bail!("Provider stream returned an error event");
                }
                Ok(false)
            }
        }
    }

    /// Capture usage and a terminal reason from failed or interrupted events.
    fn absorb_terminal(&mut self, value: &Value, fallback_reason: &str) {
        if let Some(usage) = parse_usage(value.get("usage"))
            .or_else(|| parse_usage(value.pointer("/response/usage")))
        {
            self.usage = Some(usage);
        }
        let reason = value
            .pointer("/response/status")
            .and_then(Value::as_str)
            .or_else(|| value.get("status").and_then(Value::as_str))
            .filter(|status| !status.is_empty())
            .unwrap_or(fallback_reason);
        self.stop_reason = Some(reason.to_string());
    }

    pub(super) fn usage(&self) -> Option<Usage> {
        self.usage.clone()
    }

    pub(super) fn stop_reason(&self) -> Option<String> {
        self.stop_reason.clone()
    }

    pub(super) fn complete(self) -> Result<Completion> {
        if !self.completed {
            bail!("Provider stream ended before completion (incomplete stream)");
        }
        // Prefer deltas; the final message is only a fallback and is never
        // appended on top of streamed deltas.
        let text = if self.text.is_empty() {
            self.done_text.unwrap_or_default()
        } else {
            self.text
        };
        super::complete_output(text, self.usage, self.stop_reason)
    }
}
