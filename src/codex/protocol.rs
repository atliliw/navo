//! Pure JSON-RPC and Codex app-server payload helpers.
//!
//! Keeping parsing here makes the stdio runner's state machine small and lets
//! the protocol fixtures exercise the same field names used by real Codex.

use serde_json::{json, Value};

/// A line read from the app-server stdout stream.
#[derive(Debug, Clone, PartialEq)]
pub(crate) enum Incoming {
    Response {
        id: u64,
        result: Option<Value>,
        error: Option<String>,
    },
    Request {
        id: Value,
        method: String,
        params: Value,
    },
    Notification {
        method: String,
        params: Value,
    },
    Ignore,
}

/// Bound the text included in API responses and session failure events.
pub(crate) fn truncate_error(text: &str) -> String {
    const MAX_CHARS: usize = 500;
    let mut clipped: String = text.chars().take(MAX_CHARS).collect();
    if text.chars().count() > MAX_CHARS {
        clipped.push('…');
    }
    clipped
}

/// Extract a readable message from a JSON-RPC error object.
pub(crate) fn error_text(error: &Value) -> String {
    let message = error
        .get("message")
        .and_then(Value::as_str)
        .or_else(|| error.as_str())
        .map(str::to_string)
        .unwrap_or_else(|| error.to_string());
    truncate_error(message.trim())
}

/// Parse one JSON-RPC line. Non-JSON or unrelated lines are ignored.
pub(crate) fn parse_line(line: &str) -> Incoming {
    let Ok(value) = serde_json::from_str::<Value>(line) else {
        return Incoming::Ignore;
    };
    let id = value.get("id").filter(|id| !id.is_null()).cloned();
    let method = value
        .get("method")
        .and_then(Value::as_str)
        .filter(|method| !method.is_empty())
        .map(str::to_string);
    let params = value.get("params").cloned().unwrap_or(Value::Null);
    match (id, method) {
        (Some(id), Some(method)) => Incoming::Request { id, method, params },
        (None, Some(method)) => Incoming::Notification { method, params },
        (Some(id), None) => {
            let Some(numeric) = id
                .as_u64()
                .or_else(|| id.as_str().and_then(|text| text.parse().ok()))
            else {
                return Incoming::Ignore;
            };
            let error = value
                .get("error")
                .filter(|error| !error.is_null())
                .map(error_text);
            Incoming::Response {
                id: numeric,
                result: value.get("result").cloned(),
                error,
            }
        }
        (None, None) => Incoming::Ignore,
    }
}

/// Read the thread id from a `thread/start` response.
pub(crate) fn thread_id(result: &Value) -> Option<String> {
    result
        .pointer("/thread/id")
        .or_else(|| result.get("threadId"))
        .or_else(|| result.get("id"))
        .and_then(Value::as_str)
        .filter(|id| !id.is_empty())
        .map(str::to_string)
}

/// Read the turn id from a `turn/start` response.
pub(crate) fn turn_id(result: &Value) -> Option<String> {
    result
        .pointer("/turn/id")
        .or_else(|| result.get("turnId"))
        .or_else(|| result.get("id"))
        .and_then(Value::as_str)
        .filter(|id| !id.is_empty())
        .map(str::to_string)
}

/// Read the confirmed turn id from a `turn/steer` response.
pub(crate) fn steered_turn_id(result: &Value) -> Option<String> {
    result
        .get("turnId")
        .or_else(|| result.pointer("/turn/id"))
        .or_else(|| result.get("id"))
        .and_then(Value::as_str)
        .filter(|id| !id.is_empty())
        .map(str::to_string)
}

/// Map app-server approval requests to an explicit decline result.
///
/// Navo never grants interactive approvals. Unknown server requests receive a
/// JSON-RPC error instead of an empty or accepting result.
pub(crate) fn approval_decline(method: &str) -> Option<Value> {
    match method {
        "item/commandExecution/requestApproval" | "item/fileChange/requestApproval" => {
            Some(json!({ "decision": "decline" }))
        }
        "execCommandApproval" | "applyPatchApproval" => Some(json!({ "decision": "denied" })),
        _ => None,
    }
}

fn scalar_u64(value: &Value, keys: &[&str]) -> Option<u64> {
    keys.iter()
        .find_map(|key| value.get(*key).and_then(Value::as_u64))
}

/// Parse input, output and cached token counts from a token usage notification.
pub(crate) fn token_usage(params: &Value) -> Option<(u64, u64, u64)> {
    let usage = params
        .get("tokenUsage")
        .or_else(|| params.get("usage"))
        .or_else(|| params.get("info"));
    let usage = usage?;
    let bucket = usage
        .get("last")
        .filter(|value| value.is_object())
        .or_else(|| usage.get("total"))
        .unwrap_or(usage);
    let input = scalar_u64(bucket, &["inputTokens", "input_tokens"])?;
    let output = scalar_u64(bucket, &["outputTokens", "output_tokens"])?;
    let cached = scalar_u64(bucket, &["cachedInputTokens", "cached_input_tokens"]).unwrap_or(0);
    Some((input, output, cached))
}

/// Return text from a completed assistant message item.
pub(crate) fn agent_message_text(item: &Value) -> Option<&str> {
    let kind = item.get("type").and_then(Value::as_str)?;
    if kind == "agentMessage" || kind == "agent_message" {
        item.get("text").and_then(Value::as_str)
    } else {
        None
    }
}

/// Whether a notification is a streamed assistant text delta.
pub(crate) fn is_agent_delta(method: &str) -> bool {
    method == "item/agentMessage/delta" || method == "item/agent_message/delta"
}

/// Build a `turn/steer` request payload with the expected running turn id.
pub(crate) fn steer_params(thread_id: &str, turn_id: &str, text: &str) -> Value {
    json!({
        "threadId": thread_id,
        "expectedTurnId": turn_id,
        "input": [{ "type": "text", "text": text }],
    })
}

/// Build a `turn/start` request payload containing one text input.
pub(crate) fn turn_start_params(thread_id: &str, text: &str) -> Value {
    json!({
        "threadId": thread_id,
        "input": [{ "type": "text", "text": text }],
    })
}

/// Build `thread/start` parameters that preserve sandbox isolation and never
/// ask for interactive approvals.
pub(crate) fn thread_start_params(workspace: &str, model: Option<&str>) -> Value {
    let mut params = json!({
        "cwd": workspace,
        "approvalPolicy": "never",
        "sandbox": "workspace-write",
        "experimentalRawEvents": false,
        "persistExtendedHistory": false,
    });
    if let Some(model) = model.filter(|model| !model.trim().is_empty()) {
        params["model"] = json!(model.trim());
    }
    params
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_responses_requests_and_notifications() {
        let response = parse_line(r#"{"jsonrpc":"2.0","id":3,"result":{"turnId":"t-1"}}"#);
        assert_eq!(
            response,
            Incoming::Response {
                id: 3,
                result: Some(json!({ "turnId": "t-1" })),
                error: None
            }
        );
        let request = parse_line(
            r#"{"jsonrpc":"2.0","id":"req-1","method":"item/commandExecution/requestApproval","params":{}}"#,
        );
        assert_eq!(
            request,
            Incoming::Request {
                id: json!("req-1"),
                method: "item/commandExecution/requestApproval".into(),
                params: json!({})
            }
        );
        let notification =
            parse_line(r#"{"jsonrpc":"2.0","method":"turn/completed","params":{"turn":{}}}"#);
        assert_eq!(
            notification,
            Incoming::Notification {
                method: "turn/completed".into(),
                params: json!({ "turn": {} })
            }
        );
        assert_eq!(parse_line("not json"), Incoming::Ignore);
    }

    #[test]
    fn extracts_ids_usage_and_fail_closed_approvals() {
        assert_eq!(
            thread_id(&json!({ "thread": { "id": "thr-1" } })).as_deref(),
            Some("thr-1")
        );
        assert_eq!(
            turn_id(&json!({ "turn": { "id": "turn-1" } })).as_deref(),
            Some("turn-1")
        );
        assert_eq!(
            steered_turn_id(&json!({ "turnId": "turn-1" })).as_deref(),
            Some("turn-1")
        );
        assert_eq!(
            token_usage(&json!({
                "tokenUsage": {
                    "last": {
                        "inputTokens": 10,
                        "outputTokens": 4,
                        "cachedInputTokens": 2
                    }
                }
            })),
            Some((10, 4, 2))
        );
        assert_eq!(
            approval_decline("item/commandExecution/requestApproval"),
            Some(json!({ "decision": "decline" }))
        );
        assert_eq!(
            approval_decline("execCommandApproval"),
            Some(json!({ "decision": "denied" }))
        );
        assert_eq!(approval_decline("item/tool/call"), None);
        assert_eq!(
            agent_message_text(&json!({ "type": "agentMessage", "text": "hello" })),
            Some("hello")
        );
    }
}
