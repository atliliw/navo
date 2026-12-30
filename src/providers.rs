//! HTTP protocol adapters for custom API agents.
//!
//! Three protocols are supported: OpenAI Chat Completions, OpenAI Responses and
//! Anthropic Messages. The connection's `protocol` field selects the adapter;
//! the model ID is never used to guess a protocol. Every request is a single
//! HTTP call with automatic redirects disabled and no retries.

mod anthropic;
mod http;
mod models;
mod openai_chat;
mod openai_responses;
mod sse;
#[cfg(test)]
mod tests;

pub(crate) use models::{list_models, ModelsError};

use std::time::Duration;

use anyhow::{anyhow, bail, Result};
use serde_json::Value;

use crate::config::HubConfig;
use crate::connections::{self, Connection};
use crate::runtime::budget::{
    self, USAGE_REASON_PROVIDER_OMITTED, USAGE_REASON_REQUEST_FAILED, USAGE_REASON_TRANSPORT_ERROR,
};
use crate::runtime::{METER, PROGRESS};

use sse::SseEvent;

/// Marker used whenever a secret is removed from text returned to callers.
const REDACTED: &str = "[REDACTED]";

/// Marker type attached to transient transport or provider-availability
/// failures that may be retried by project-scope API callers inside the
/// original request budget.
#[derive(Debug)]
pub(crate) struct TransientNetworkError;

impl std::fmt::Display for TransientNetworkError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("transient network failure")
    }
}

impl std::error::Error for TransientNetworkError {}

/// Build an error marked as transient while keeping a safe user-facing message.
pub(crate) fn transient_network_error(message: impl Into<String>) -> anyhow::Error {
    anyhow::Error::new(TransientNetworkError).context(message.into())
}

/// Whether any cause in the error chain is a transient network failure.
pub(crate) fn is_transient_network_error(err: &anyhow::Error) -> bool {
    err.chain()
        .any(|cause| cause.downcast_ref::<TransientNetworkError>().is_some())
}
/// Maximum accepted model ID length in Unicode scalar values.
const MAX_MODEL_CHARS: usize = 200;
/// Upper bound for a complete HTTP response body and a complete stream.
pub(super) const MAX_RESPONSE_BYTES: usize = 8 * 1024 * 1024;
/// Upper bound for one buffered SSE line or event.
pub(super) const MAX_SSE_LINE_BYTES: usize = 1024 * 1024;

/// Protocol identifier stored on a connection.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Protocol {
    OpenAiChat,
    OpenAiResponses,
    AnthropicMessages,
}

impl Protocol {
    fn parse(name: &str) -> Result<Self> {
        match name {
            "openai_chat" => Ok(Self::OpenAiChat),
            "openai_responses" => Ok(Self::OpenAiResponses),
            "anthropic_messages" => Ok(Self::AnthropicMessages),
            other => bail!("Unsupported connection protocol '{other}'"),
        }
    }

    pub(super) fn name(self) -> &'static str {
        match self {
            Self::OpenAiChat => "openai_chat",
            Self::OpenAiResponses => "openai_responses",
            Self::AnthropicMessages => "anthropic_messages",
        }
    }

    /// Path appended to a base URL that is not already a full endpoint.
    pub(super) fn endpoint_suffix(self) -> &'static str {
        match self {
            Self::OpenAiChat => "chat/completions",
            Self::OpenAiResponses => "responses",
            Self::AnthropicMessages => "messages",
        }
    }
}

/// Token usage reported by a provider. A missing usage block is represented by
/// `None` on `Completion`, never by synthetic zeros.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Usage {
    pub input_tokens: u64,
    pub output_tokens: u64,
    pub cache_read_tokens: u64,
    pub cache_write_tokens: u64,
}

/// Result of one non-streaming response or one completed stream.
#[derive(Debug)]
pub(super) struct Completion {
    pub text: String,
    pub usage: Option<Usage>,
    pub stop_reason: Option<String>,
}

/// Inputs shared by all protocol request builders.
pub(super) struct RequestSpec<'a> {
    pub model: &'a str,
    pub system: &'a str,
    pub prompt: &'a str,
    pub stream: bool,
    /// Optional Anthropic output ceiling for a large project-scope coding request.
    pub max_tokens: Option<u64>,
}

tokio::task_local! {
    /// Marks the current task as project-scope coding generation (worker edits,
    /// lead planning, integration review or conflict resolution), which may
    /// need a larger Anthropic output allowance.
    static EXTENDED_ANTHROPIC_OUTPUT: bool;
}

/// Run `future` with the larger Anthropic output ceiling enabled.
///
/// Project-scope coding generation wraps its provider calls with this scope:
/// worker edit patches, lead planning, integration review/synthesis and
/// conflict resolution. Exploration, manual-mode synthesis and other requests
/// keep the default output allowance. The scope is task-local and restored
/// when the future ends.
pub(crate) async fn with_extended_anthropic_output<F>(future: F) -> F::Output
where
    F: std::future::Future,
{
    EXTENDED_ANTHROPIC_OUTPUT.scope(true, future).await
}

/// Output ceiling for a project-scope coding Anthropic request, clamped to the
/// active reported token budget when one is configured. Returns `None` outside
/// the extended scope so builders keep their default behavior.
fn extended_anthropic_max_tokens() -> Option<u64> {
    if !EXTENDED_ANTHROPIC_OUTPUT
        .try_with(|enabled| *enabled)
        .unwrap_or(false)
    {
        return None;
    }
    let ceiling = anthropic::EXTENDED_MAX_TOKENS;
    let remaining = budget::current().and_then(|budget| {
        let report = budget.report();
        report
            .limits
            .max_reported_tokens
            .map(|max| max.saturating_sub(report.reported_tokens).max(1))
    });
    Some(match remaining {
        Some(remaining) => ceiling.min(remaining),
        None => ceiling,
    })
}

/// Send one request using `connection` and return the model's text.
///
/// The function enforces the active execution budget, streams or buffers the
/// response according to `connection.stream`, records reported usage, and
/// redacts `key` from both returned text and error messages.
pub async fn request(
    connection: &Connection,
    key: Option<&str>,
    model: &str,
    system: &str,
    prompt: &str,
    timeout: Duration,
) -> Result<String> {
    let result = request_inner(connection, key, model, system, prompt, timeout).await;
    match result {
        Ok(text) => Ok(redact_secret(&text, key)),
        Err(err) => {
            // Redaction rebuilds the message, so preserve the transient marker
            // explicitly for retry classification by the caller.
            let transient = is_transient_network_error(&err);
            let message = redact_secret(&format!("{err:#}"), key);
            if transient {
                Err(transient_network_error(message))
            } else {
                Err(anyhow!("{message}"))
            }
        }
    }
}

async fn request_inner(
    connection: &Connection,
    key: Option<&str>,
    model: &str,
    system: &str,
    prompt: &str,
    timeout: Duration,
) -> Result<String> {
    // Validate everything before reserving a budget call so malformed local
    // configuration never consumes the call or token allowance.
    validate_model(model)?;
    let protocol = Protocol::parse(&connection.protocol)?;
    let mut headers = http::auth_headers(&connection.auth_mode, key)?;
    if protocol == Protocol::AnthropicMessages {
        headers.push(("anthropic-version", anthropic::VERSION.to_string()));
    }
    let url = http::resolve_endpoint(connection, protocol)?;

    let mut guard = budget::reserve_call()?;
    if let Some(call) = guard.as_mut() {
        // Mark the call as started before recording prompt bytes so the
        // elapsed time covers the whole request lifecycle.
        call.mark_started();
        let bytes = (system.len() as u64).saturating_add(prompt.len() as u64);
        call.mark_prompt_bytes(bytes);
        // Only API provider attempts receive a reason when usage is missing.
        call.mark_api_attempt();
    }

    // Stay inside the remaining execution time when a budget is active.
    let effective_timeout = match budget::remaining() {
        Some(remaining) => timeout.min(remaining),
        None => timeout,
    };
    let spec = RequestSpec {
        model,
        system,
        prompt,
        stream: connection.stream,
        max_tokens: extended_anthropic_max_tokens(),
    };
    let mut progress = StreamRedactor::new(key);
    let mut capture = UsageCapture::default();
    let outcome = execute(
        protocol,
        &url,
        &headers,
        &spec,
        effective_timeout,
        &mut progress,
        &mut capture,
    )
    .await;
    // Flush any buffered safe stream tail only for a successful reply. The
    // redactor only reports redacted output, so the secret cannot leak here.
    let outcome = outcome.inspect(|_| progress.finish());

    // Report usage exactly once per request, whether the call succeeded or
    // failed after the provider reported usage. The meter is independent of
    // the active budget so callers without a budget still observe usage.
    let mut usage_limit_error = None;
    let usage = capture.usage.take();
    if let Some(usage) = usage {
        let _ = METER.try_with(|meter| meter(usage.input_tokens, usage.output_tokens));
        if let Some(call) = guard.as_mut() {
            call.record_usage(
                usage.input_tokens,
                usage.output_tokens,
                usage.cache_read_tokens,
                usage.cache_write_tokens,
                capture.stop_reason.as_deref(),
            );
        }
        if let Some(budget) = budget::current() {
            if let Err(err) = budget.finish_usage_check() {
                usage_limit_error = Some(err);
            }
        }
    } else {
        // Preserve non-terminal details such as cache counters or a stop reason
        // without inventing token counts. The guard records the missing-usage
        // reason before it drops, so failed retries and provider omissions stay
        // distinguishable without fabricating zero usage.
        if let Some(call) = guard.as_mut() {
            if capture.stop_reason.is_some() {
                call.record_usage_details(0, 0, capture.stop_reason.as_deref());
            }
        }
        let reason = match &outcome {
            Ok(_) => USAGE_REASON_PROVIDER_OMITTED,
            Err(err) if is_transient_network_error(err) => USAGE_REASON_TRANSPORT_ERROR,
            Err(_) => USAGE_REASON_REQUEST_FAILED,
        };
        if let Some(call) = guard.as_mut() {
            call.mark_usage_reason(reason);
        }
    }

    match outcome {
        Ok(completion) => match usage_limit_error {
            Some(err) => Err(err),
            None => Ok(completion.text),
        },
        Err(err) => Err(err),
    }
}

/// Invoke a configured API agent by its runtime ID.
///
/// The profile is looked up in `hub.api_profiles`, the pinned connection
/// revision is verified, and the connection secret is loaded from the
/// encrypted store. The caller must already include the agent instructions in
/// `prompt`; `system` is intentionally empty.
pub async fn invoke(hub: &HubConfig, name: &str, prompt: &str) -> Result<String> {
    let profile = hub
        .api_profiles
        .get(name)
        .ok_or_else(|| anyhow!("Unknown API agent '{name}'"))?;
    if profile.engine != "api" {
        bail!("Agent '{name}' is not an API agent");
    }
    if !profile.enabled {
        bail!("Agent '{name}' is disabled");
    }
    let connection_id = profile.connection_id.as_str();
    if connection_id.is_empty() {
        bail!("Agent '{name}' has no connection");
    }
    let pinned = hub
        .connection_revisions
        .get(connection_id)
        .copied()
        .ok_or_else(|| anyhow!("Connection revision is not pinned for agent '{name}'"))?;
    let connection = connections::get(&hub.data_dir, connection_id)?;
    if connection.revision != pinned {
        bail!(
            "Connection '{}' changed after confirmation; refresh the preview and confirm again",
            connection.name
        );
    }
    if !connection.enabled {
        bail!("Connection '{}' is disabled", connection.name);
    }
    let secret = connections::secret(&hub.data_dir, &connection)?;
    request(
        &connection,
        secret.as_deref(),
        &profile.model,
        "",
        prompt,
        hub.turn_timeout,
    )
    .await
}

fn validate_model(model: &str) -> Result<()> {
    if model.is_empty()
        || model.chars().count() > MAX_MODEL_CHARS
        || model.chars().any(char::is_control)
        || model.trim() != model
    {
        bail!("Invalid model ID");
    }
    Ok(())
}

/// Replace every occurrence of the connection secret in `text`.
pub(super) fn redact_secret(text: &str, key: Option<&str>) -> String {
    match key {
        Some(secret) if !secret.is_empty() => text.replace(secret, REDACTED),
        _ => text.to_string(),
    }
}

/// Send a safe progress delta to the active UI sink, when present.
fn report_progress(text: &str) {
    if text.is_empty() {
        return;
    }
    let _ = PROGRESS.try_with(|progress| progress(text));
}

/// Return the length of the longest suffix of `text` that is a proper prefix
/// of `secret`, so a secret split across stream chunks can be held back.
fn partial_secret_suffix_len(text: &str, secret: &str) -> usize {
    if secret.len() <= 1 || text.is_empty() {
        return 0;
    }
    let max = secret.len().saturating_sub(1).min(text.len());
    (1..=max)
        .rev()
        .find(|&len| secret.is_char_boundary(len) && text.ends_with(&secret[..len]))
        .unwrap_or(0)
}

/// Streaming redactor that never emits a complete secret, even when the
/// secret is split across multiple text deltas. A trailing partial prefix is
/// buffered until more text arrives or the reply finishes.
struct StreamRedactor<'a> {
    secret: Option<&'a str>,
    pending: String,
}

impl<'a> StreamRedactor<'a> {
    fn new(key: Option<&'a str>) -> Self {
        Self {
            secret: key.filter(|secret| !secret.is_empty()),
            pending: String::new(),
        }
    }

    fn push(&mut self, chunk: &str) {
        if chunk.is_empty() {
            return;
        }
        let Some(secret) = self.secret else {
            report_progress(chunk);
            return;
        };
        self.pending.push_str(chunk);
        let mut safe = String::new();
        while let Some(pos) = self.pending.find(secret) {
            safe.push_str(&self.pending[..pos]);
            safe.push_str(REDACTED);
            self.pending.drain(..pos + secret.len());
        }
        let keep = partial_secret_suffix_len(&self.pending, secret);
        let flush = self.pending.len() - keep;
        if flush > 0 {
            safe.push_str(&self.pending[..flush]);
            self.pending.drain(..flush);
        }
        report_progress(&safe);
    }

    fn finish(&mut self) {
        if self.pending.is_empty() {
            return;
        }
        // Any pending bytes are only a partial secret prefix, never a full
        // secret, because complete occurrences were replaced in `push`.
        let tail = std::mem::take(&mut self.pending);
        report_progress(&tail);
    }
}

/// Latest usage snapshot captured from a reply, including failed or truncated
/// replies that still reported usage before the error.
#[derive(Default)]
struct UsageCapture {
    usage: Option<Usage>,
    stop_reason: Option<String>,
}

impl UsageCapture {
    fn update(&mut self, usage: Option<Usage>, stop_reason: Option<String>) {
        if usage.is_some() {
            self.usage = usage;
        }
        if stop_reason.is_some() {
            self.stop_reason = stop_reason;
        }
    }
}

/// Build a completion after verifying that the model produced visible text.
pub(super) fn complete_output(
    text: String,
    usage: Option<Usage>,
    stop_reason: Option<String>,
) -> Result<Completion> {
    if text.trim().is_empty() {
        // Distinguish a model that exhausted its output allowance before
        // producing visible text from an unexplained empty reply.
        if matches!(stop_reason.as_deref(), Some("max_tokens" | "length")) {
            bail!(
                "The model reached its output limit before returning any text; select another model or shorten the task."
            );
        }
        bail!("Provider returned an empty response");
    }
    Ok(Completion {
        text,
        usage,
        stop_reason,
    })
}

/// Extract plain text from an OpenAI-style content value (string or parts).
pub(super) fn text_from_content(value: Option<&Value>) -> String {
    let Some(value) = value else {
        return String::new();
    };
    match value {
        Value::String(text) => text.clone(),
        Value::Array(items) => {
            let mut text = String::new();
            for item in items {
                match item {
                    Value::String(piece) => text.push_str(piece),
                    Value::Object(map) => {
                        let kind = map.get("type").and_then(Value::as_str).unwrap_or_default();
                        if matches!(kind, "" | "text" | "output_text" | "input_text") {
                            let piece = map.get("text").and_then(Value::as_str).unwrap_or("");
                            text.push_str(piece);
                        }
                    }
                    _ => {}
                }
            }
            text
        }
        _ => String::new(),
    }
}

/// Per-protocol streaming decoder selected by the connection protocol.
enum StreamDecoder {
    Chat(openai_chat::StreamState),
    Responses(openai_responses::StreamState),
    Anthropic(anthropic::StreamState),
}

impl StreamDecoder {
    fn new(protocol: Protocol) -> Self {
        match protocol {
            Protocol::OpenAiChat => Self::Chat(Default::default()),
            Protocol::OpenAiResponses => Self::Responses(Default::default()),
            Protocol::AnthropicMessages => Self::Anthropic(Default::default()),
        }
    }

    fn event(&mut self, event: &SseEvent, on_delta: &mut dyn FnMut(&str)) -> Result<bool> {
        match self {
            Self::Chat(state) => state.event_with(event, on_delta),
            Self::Responses(state) => state.event_with(event, on_delta),
            Self::Anthropic(state) => state.event_with(event, on_delta),
        }
    }

    fn usage(&self) -> Option<Usage> {
        match self {
            Self::Chat(state) => state.usage(),
            Self::Responses(state) => state.usage(),
            Self::Anthropic(state) => state.usage(),
        }
    }

    fn stop_reason(&self) -> Option<String> {
        match self {
            Self::Chat(state) => state.stop_reason(),
            Self::Responses(state) => state.stop_reason(),
            Self::Anthropic(state) => state.stop_reason(),
        }
    }

    fn complete(self) -> Result<Completion> {
        match self {
            Self::Chat(state) => state.complete(),
            Self::Responses(state) => state.complete(),
            Self::Anthropic(state) => state.complete(),
        }
    }
}

/// Decode one SSE event, emit safe text progress and capture the latest usage
/// snapshot even when the event is itself an error.
fn decode_event(
    decoder: &mut StreamDecoder,
    event: &SseEvent,
    progress: &mut StreamRedactor<'_>,
    capture: &mut UsageCapture,
) -> Result<bool> {
    let result = {
        let mut on_delta = |delta: &str| progress.push(delta);
        decoder.event(event, &mut on_delta)
    };
    capture.update(decoder.usage(), decoder.stop_reason());
    result
}

fn extract_usage(protocol: Protocol, value: &Value) -> Option<Usage> {
    match protocol {
        Protocol::OpenAiChat => openai_chat::parse_usage(value.get("usage")),
        Protocol::OpenAiResponses => openai_responses::parse_usage(value.get("usage"))
            .or_else(|| openai_responses::parse_usage(value.pointer("/response/usage"))),
        Protocol::AnthropicMessages => anthropic::parse_usage(value),
    }
}

fn extract_stop_reason(protocol: Protocol, value: &Value) -> Option<String> {
    let reason = match protocol {
        Protocol::OpenAiChat => value
            .pointer("/choices/0/finish_reason")
            .and_then(Value::as_str),
        Protocol::OpenAiResponses => value
            .get("status")
            .and_then(Value::as_str)
            .or_else(|| value.pointer("/response/status").and_then(Value::as_str)),
        Protocol::AnthropicMessages => value.get("stop_reason").and_then(Value::as_str),
    };
    reason
        .filter(|reason| !reason.is_empty())
        .map(str::to_string)
}

async fn execute(
    protocol: Protocol,
    url: &reqwest::Url,
    headers: &[(&'static str, String)],
    spec: &RequestSpec<'_>,
    timeout: Duration,
    progress: &mut StreamRedactor<'_>,
    capture: &mut UsageCapture,
) -> Result<Completion> {
    let deadline = tokio::time::Instant::now() + timeout;
    let client = http::client()?;
    let body = match protocol {
        Protocol::OpenAiChat => openai_chat::build_body(spec),
        Protocol::OpenAiResponses => openai_responses::build_body(spec),
        Protocol::AnthropicMessages => anthropic::build_body(spec),
    };
    let mut response = http::send(&client, url, headers, &body, spec.stream, deadline).await?;

    let status = response.status();
    if status.is_redirection() {
        bail!(
            "Provider returned a redirect (HTTP {}); automatic redirects are not followed",
            status.as_u16()
        );
    }
    if !status.is_success() {
        return Err(http::status_error(status));
    }

    let is_sse = response
        .headers()
        .get(reqwest::header::CONTENT_TYPE)
        .and_then(|value| value.to_str().ok())
        .is_some_and(|value| value.to_ascii_lowercase().contains("text/event-stream"));

    if is_sse {
        let mut decoder = StreamDecoder::new(protocol);
        let read_result = http::read_sse(&mut response, deadline, |event| {
            decode_event(&mut decoder, &event, progress, capture)
        })
        .await;
        capture.update(decoder.usage(), decoder.stop_reason());
        read_result?;
        let result = decoder.complete();
        if let Ok(ref completion) = result {
            capture.update(completion.usage.clone(), completion.stop_reason.clone());
        }
        return result;
    }

    let raw = http::read_bounded(&mut response, deadline).await?;
    if looks_like_sse(&raw) {
        let mut parser = sse::SseParser::new();
        let mut events = Vec::new();
        parser.feed(&raw, &mut events)?;
        parser.finish(&mut events)?;
        let mut decoder = StreamDecoder::new(protocol);
        let mut failure = None;
        for event in &events {
            match decode_event(&mut decoder, event, progress, capture) {
                Ok(true) => break,
                Ok(false) => {}
                Err(err) => {
                    failure = Some(err);
                    break;
                }
            }
        }
        capture.update(decoder.usage(), decoder.stop_reason());
        if let Some(err) = failure {
            return Err(err);
        }
        let result = decoder.complete();
        if let Ok(ref completion) = result {
            capture.update(completion.usage.clone(), completion.stop_reason.clone());
        }
        return result;
    }

    let value: Value = serde_json::from_slice(&raw)
        .map_err(|_| anyhow!("Provider returned an invalid JSON response"))?;
    let parsed = match protocol {
        Protocol::OpenAiChat => openai_chat::parse_response(&value),
        Protocol::OpenAiResponses => openai_responses::parse_response(&value),
        Protocol::AnthropicMessages => anthropic::parse_response(&value),
    };
    match &parsed {
        Ok(completion) => {
            capture.update(completion.usage.clone(), completion.stop_reason.clone());
            progress.push(&completion.text);
        }
        Err(_) => {
            capture.update(
                extract_usage(protocol, &value),
                extract_stop_reason(protocol, &value),
            );
        }
    }
    parsed
}

fn looks_like_sse(body: &[u8]) -> bool {
    let text = String::from_utf8_lossy(body);
    let trimmed = text.trim_start_matches('\u{feff}').trim_start();
    trimmed.starts_with("data:") || trimmed.starts_with("event:") || trimmed.starts_with(':')
}
