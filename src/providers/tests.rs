//! Unit and local HTTP tests for the protocol adapters.

use std::sync::Arc;
use std::time::Duration;

use serde_json::{json, Value};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;
use tokio::sync::{mpsc, oneshot};

use super::sse::SseEvent;
use super::*;
use crate::connections::Connection;
use crate::runtime::budget::{
    Budget, RunLimits, USAGE_REASON_INTERRUPTED, USAGE_REASON_PROVIDER_OMITTED,
    USAGE_REASON_REQUEST_FAILED, USAGE_REASON_TRANSPORT_ERROR,
};
use crate::runtime::{METER, PROGRESS};

const SECRET: &str = "sentinel-secret-key";

fn connection(base_url: &str, protocol: &str, auth_mode: &str, stream: bool) -> Connection {
    Connection {
        id: "conn-1".into(),
        name: "Test connection".into(),
        base_url: base_url.into(),
        endpoint: String::new(),
        protocol: protocol.into(),
        auth_mode: auth_mode.into(),
        enabled: true,
        stream,
        has_key: auth_mode != "none",
        revision: 1,
    }
}

struct Captured {
    head: String,
    body: String,
}

impl Captured {
    fn text(&self) -> String {
        self.head.to_ascii_lowercase()
    }

    fn json(&self) -> Value {
        serde_json::from_str(&self.body).expect("captured request body is JSON")
    }
}

struct Reply {
    status: u16,
    content_type: &'static str,
    headers: Vec<(&'static str, String)>,
    chunks: Vec<Vec<u8>>,
    delay_before: Duration,
    delay_between: Duration,
    /// Wait for this signal before sending chunk index 1, allowing tests to
    /// verify that progress arrives before the response completes.
    gate: Option<oneshot::Receiver<()>>,
}

impl Reply {
    fn json(status: u16, value: Value) -> Self {
        Self {
            status,
            content_type: "application/json",
            headers: Vec::new(),
            chunks: vec![serde_json::to_vec(&value).unwrap()],
            delay_before: Duration::ZERO,
            delay_between: Duration::ZERO,
            gate: None,
        }
    }

    fn sse(chunks: Vec<Vec<u8>>) -> Self {
        Self {
            status: 200,
            content_type: "text/event-stream",
            headers: Vec::new(),
            chunks,
            delay_before: Duration::ZERO,
            delay_between: Duration::ZERO,
            gate: None,
        }
    }

    fn status(status: u16) -> Self {
        Self {
            status,
            content_type: "text/plain",
            headers: Vec::new(),
            chunks: Vec::new(),
            delay_before: Duration::ZERO,
            delay_between: Duration::ZERO,
            gate: None,
        }
    }
}

/// Start a one-shot TCP server that captures one HTTP request and replies with
/// a chunked HTTP response.
async fn spawn_server(mut reply: Reply) -> (String, oneshot::Receiver<Captured>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let (tx, rx) = oneshot::channel();
    tokio::spawn(async move {
        let Ok((mut stream, _)) = listener.accept().await else {
            return;
        };
        let mut request = Vec::new();
        let mut buf = [0u8; 4096];
        let header_end = loop {
            match stream.read(&mut buf).await {
                Ok(0) | Err(_) => return,
                Ok(n) => {
                    request.extend_from_slice(&buf[..n]);
                    if let Some(pos) = request.windows(4).position(|w| w == b"\r\n\r\n") {
                        break pos + 4;
                    }
                }
            }
        };
        let head = String::from_utf8_lossy(&request[..header_end]).to_string();
        let content_length = head
            .lines()
            .find_map(|line| {
                let (name, value) = line.split_once(':')?;
                if name.eq_ignore_ascii_case("content-length") {
                    value.trim().parse::<usize>().ok()
                } else {
                    None
                }
            })
            .unwrap_or(0);
        while request.len() < header_end + content_length {
            match stream.read(&mut buf).await {
                Ok(0) | Err(_) => break,
                Ok(n) => request.extend_from_slice(&buf[..n]),
            }
        }
        let body_end = (header_end + content_length).min(request.len());
        let body = String::from_utf8_lossy(&request[header_end..body_end]).to_string();
        let _ = tx.send(Captured { head, body });

        if !reply.delay_before.is_zero() {
            tokio::time::sleep(reply.delay_before).await;
        }
        let reason = match reply.status {
            200 => "OK",
            302 => "Found",
            400 => "Bad Request",
            401 => "Unauthorized",
            403 => "Forbidden",
            404 => "Not Found",
            429 => "Too Many Requests",
            500 => "Internal Server Error",
            _ => "Status",
        };
        let mut response = format!(
            "HTTP/1.1 {} {}\r\nContent-Type: {}\r\nTransfer-Encoding: chunked\r\nConnection: close\r\n",
            reply.status, reason, reply.content_type
        );
        for (name, value) in &reply.headers {
            response.push_str(&format!("{name}: {value}\r\n"));
        }
        response.push_str("\r\n");
        if stream.write_all(response.as_bytes()).await.is_err() {
            return;
        }
        for (index, chunk) in reply.chunks.iter().enumerate() {
            if index == 1 {
                if let Some(gate) = reply.gate.take() {
                    let _ = gate.await;
                }
            }
            if !reply.delay_between.is_zero() {
                tokio::time::sleep(reply.delay_between).await;
            }
            let size = format!("{:x}\r\n", chunk.len());
            if stream.write_all(size.as_bytes()).await.is_err() {
                return;
            }
            if stream.write_all(chunk).await.is_err() {
                return;
            }
            if stream.write_all(b"\r\n").await.is_err() {
                return;
            }
        }
        let _ = stream.write_all(b"0\r\n\r\n").await;
        let _ = stream.shutdown().await;
    });
    (format!("http://{addr}"), rx)
}

#[test]
fn resolves_urls_and_rejects_invalid_or_conflicting_endpoints() {
    let resolve = |base: &str, protocol: &str, auth: &str| {
        let conn = connection(base, protocol, auth, false);
        let protocol = Protocol::parse(&conn.protocol).unwrap();
        http::resolve_endpoint(&conn, protocol).map(|url| url.to_string())
    };

    assert_eq!(
        resolve("https://gateway.example", "openai_chat", "bearer").unwrap(),
        "https://gateway.example/v1/chat/completions"
    );
    assert_eq!(
        resolve("https://gateway.example/", "openai_chat", "bearer").unwrap(),
        "https://gateway.example/v1/chat/completions"
    );
    assert_eq!(
        resolve(
            "https://gateway.example/team/v1",
            "openai_responses",
            "bearer"
        )
        .unwrap(),
        "https://gateway.example/team/v1/responses"
    );
    assert_eq!(
        resolve(
            "https://gateway.example/team/v1/",
            "anthropic_messages",
            "api_key"
        )
        .unwrap(),
        "https://gateway.example/team/v1/messages"
    );
    assert_eq!(
        resolve(
            "https://gateway.example/v1/chat/completions",
            "openai_chat",
            "bearer"
        )
        .unwrap(),
        "https://gateway.example/v1/chat/completions"
    );
    assert_eq!(
        resolve(
            "https://gateway.example/v1/responses/",
            "openai_responses",
            "bearer"
        )
        .unwrap(),
        "https://gateway.example/v1/responses"
    );
    assert_eq!(
        resolve("http://127.0.0.1:9000", "openai_chat", "none").unwrap(),
        "http://127.0.0.1:9000/v1/chat/completions"
    );
    assert_eq!(
        resolve("http://[::1]:9000/v1", "anthropic_messages", "none").unwrap(),
        "http://[::1]:9000/v1/messages"
    );

    let conflict = resolve(
        "https://gateway.example/v1/responses",
        "openai_chat",
        "bearer",
    )
    .unwrap_err()
    .to_string();
    assert!(conflict.contains("protocol conflict"), "{conflict}");
    assert!(resolve(
        "https://gateway.example/v1/messages",
        "openai_responses",
        "bearer"
    )
    .is_err());
    assert!(resolve("http://gateway.example/v1", "openai_chat", "bearer").is_err());
    assert!(resolve("ftp://127.0.0.1/v1", "openai_chat", "bearer").is_err());
    assert!(resolve("http://user:pass@127.0.0.1:9000", "openai_chat", "bearer").is_err());
    assert!(resolve("https://gateway.example/v1?key=1", "openai_chat", "bearer").is_err());
    assert!(resolve("https://gateway.example/v1#frag", "openai_chat", "bearer").is_err());
    let unauth = resolve("https://gateway.example/v1", "openai_chat", "none")
        .unwrap_err()
        .to_string();
    assert!(unauth.contains("loopback"), "{unauth}");

    // `endpoint` is used when `base_url` is empty.
    let mut conn = connection("", "openai_chat", "bearer", false);
    conn.endpoint = "https://gateway.example/custom/v1/chat/completions".into();
    let url = http::resolve_endpoint(&conn, Protocol::OpenAiChat).unwrap();
    assert_eq!(
        url.as_str(),
        "https://gateway.example/custom/v1/chat/completions"
    );

    // A pinned endpoint is authoritative even when base_url differs, and a
    // conflicting pinned endpoint is rejected rather than reconstructed.
    let mut pinned = connection("https://wrong.example/v1", "openai_chat", "bearer", false);
    pinned.endpoint = "https://gateway.example/pinned/v1/chat/completions".into();
    let url = http::resolve_endpoint(&pinned, Protocol::OpenAiChat).unwrap();
    assert_eq!(
        url.as_str(),
        "https://gateway.example/pinned/v1/chat/completions"
    );
    let mut conflicting = connection("https://gateway.example/v1", "openai_chat", "bearer", false);
    conflicting.endpoint = "https://gateway.example/v1/responses".into();
    let error = http::resolve_endpoint(&conflicting, Protocol::OpenAiChat)
        .unwrap_err()
        .to_string();
    assert!(error.contains("protocol conflict"), "{error}");

    // Auth headers follow auth_mode exactly for every mode.
    assert_eq!(
        http::auth_headers("bearer", Some(SECRET)).unwrap(),
        vec![("Authorization", format!("Bearer {SECRET}"))]
    );
    assert_eq!(
        http::auth_headers("api_key", Some(SECRET)).unwrap(),
        vec![("x-api-key", SECRET.to_string())]
    );
    assert!(http::auth_headers("none", Some(SECRET)).unwrap().is_empty());
    assert!(http::auth_headers("bearer", None).is_err());

    // Unknown protocols and invalid models are rejected before any request.
    assert!(Protocol::parse("gemini").is_err());
    assert!(validate_model("bad\nmodel").is_err());
    assert!(validate_model("").is_err());
    assert!(validate_model(&"x".repeat(201)).is_err());
    assert!(validate_model("model-1/v2:latest").is_ok());
}

#[test]
fn parses_non_streaming_responses_for_all_protocols() {
    let chat = openai_chat::parse_response(&json!({
        "choices": [{"message": {"content": "Hello"}, "finish_reason": "stop"}],
        "usage": {
            "prompt_tokens": 12,
            "completion_tokens": 5,
            "prompt_tokens_details": {"cached_tokens": 3}
        }
    }))
    .unwrap();
    assert_eq!(chat.text, "Hello");
    assert_eq!(chat.stop_reason.as_deref(), Some("stop"));
    let usage = chat.usage.unwrap();
    assert_eq!((usage.input_tokens, usage.output_tokens), (12, 5));
    assert_eq!((usage.cache_read_tokens, usage.cache_write_tokens), (3, 0));

    let no_usage = openai_chat::parse_response(&json!({
        "choices": [{"message": {"content": "Hi"}, "finish_reason": "stop"}]
    }))
    .unwrap();
    assert!(no_usage.usage.is_none());
    assert!(openai_chat::parse_response(&json!({
        "choices": [{"message": {"content": "   "}}]
    }))
    .is_err());
    assert!(openai_chat::parse_response(&json!({"error": {"message": "nope"}})).is_err());

    let responses = openai_responses::parse_response(&json!({
        "status": "completed",
        "output": [
            {"type": "reasoning", "summary": []},
            {"type": "message", "content": [
                {"type": "output_text", "text": "Part one "},
                {"type": "output_text", "text": "part two"}
            ]}
        ],
        "usage": {
            "input_tokens": 20,
            "output_tokens": 7,
            "input_tokens_details": {"cached_tokens": 4}
        }
    }))
    .unwrap();
    assert_eq!(responses.text, "Part one part two");
    let usage = responses.usage.unwrap();
    assert_eq!((usage.input_tokens, usage.output_tokens), (20, 7));
    assert_eq!(usage.cache_read_tokens, 4);
    assert!(openai_responses::parse_response(&json!({"status": "failed", "output": []})).is_err());
    assert!(openai_responses::parse_response(&json!({
        "status": "incomplete",
        "output": [{"type": "message", "content": [{"type": "output_text", "text": "cut"}]}]
    }))
    .is_err());

    let anthropic = anthropic::parse_response(&json!({
        "content": [
            {"type": "thinking", "thinking": "hidden"},
            {"type": "text", "text": "Answer "},
            {"type": "text", "text": "text"}
        ],
        "stop_reason": "end_turn",
        "usage": {
            "input_tokens": 30,
            "output_tokens": 9,
            "cache_read_input_tokens": 6,
            "cache_creation_input_tokens": 2
        }
    }))
    .unwrap();
    assert_eq!(anthropic.text, "Answer text");
    let usage = anthropic.usage.unwrap();
    assert_eq!((usage.input_tokens, usage.output_tokens), (30, 9));
    assert_eq!((usage.cache_read_tokens, usage.cache_write_tokens), (6, 2));
    assert!(anthropic::parse_response(&json!({
        "type": "error",
        "error": {"type": "invalid_request_error", "message": "bad"}
    }))
    .is_err());
}

#[test]
fn complete_output_reports_output_limit_for_empty_text() {
    for stop_reason in ["max_tokens", "length"] {
        let error = complete_output(String::new(), None, Some(stop_reason.into()))
            .unwrap_err()
            .to_string();
        assert!(
            error.contains("output limit") && error.contains("shorten the task"),
            "{stop_reason}: {error}"
        );
        assert!(!error.contains("Provider returned an empty response"));
    }

    // Empty replies without an output-limit stop reason keep the normal error.
    for stop_reason in [None, Some("stop".to_string())] {
        let error = complete_output("  \n".into(), None, stop_reason)
            .unwrap_err()
            .to_string();
        assert_eq!(error, "Provider returned an empty response");
    }

    // Non-empty replies are returned unchanged regardless of the stop reason.
    let completion = complete_output("text".into(), None, Some("max_tokens".into())).unwrap();
    assert_eq!(completion.text, "text");
}

fn event(data: &str) -> SseEvent {
    SseEvent {
        event: None,
        data: data.to_string(),
    }
}

#[test]
fn stream_decoders_handle_deltas_terminals_usage_and_errors() {
    let mut chat = openai_chat::StreamState::default();
    assert!(!chat
        .event(&event(r#"{"choices":[{"delta":{"content":"Hé"}}]}"#))
        .unwrap());
    assert!(!chat
        .event(&event(
            r#"{"choices":[{"delta":{"content":"llo"},"finish_reason":"stop"}]}"#
        ))
        .unwrap());
    assert!(!chat
        .event(&event(
            r#"{"choices":[],"usage":{"prompt_tokens":4,"completion_tokens":2}}"#
        ))
        .unwrap());
    assert!(chat.event(&event("[DONE]")).unwrap());
    let chat = chat.complete().unwrap();
    assert_eq!(chat.text, "Héllo");
    assert_eq!(chat.stop_reason.as_deref(), Some("stop"));
    let usage = chat.usage.unwrap();
    assert_eq!((usage.input_tokens, usage.output_tokens), (4, 2));

    let mut truncated = openai_chat::StreamState::default();
    truncated
        .event(&event(r#"{"choices":[{"delta":{"content":"cut"}}]}"#))
        .unwrap();
    assert!(truncated.complete().is_err());
    let mut error = openai_chat::StreamState::default();
    assert!(error
        .event(&event(r#"{"error":{"message":"bad"}}"#))
        .is_err());
    let mut invalid = openai_chat::StreamState::default();
    assert!(invalid.event(&event("not json")).is_err());

    let mut responses = openai_responses::StreamState::default();
    assert!(!responses
        .event(&event(
            r#"{"type":"response.output_text.delta","delta":"One "}"#
        ))
        .unwrap());
    assert!(!responses
        .event(&event(
            r#"{"type":"response.output_text.delta","delta":"two"}"#
        ))
        .unwrap());
    assert!(!responses
        .event(&event(
            r#"{"type":"response.output_text.done","text":"One two"}"#
        ))
        .unwrap());
    assert!(responses
        .event(&event(
            r#"{"type":"response.completed","response":{"status":"completed","usage":{"input_tokens":8,"output_tokens":3}}}"#
        ))
        .unwrap());
    let responses = responses.complete().unwrap();
    assert_eq!(responses.text, "One two");
    let usage = responses.usage.unwrap();
    assert_eq!((usage.input_tokens, usage.output_tokens), (8, 3));
    assert!(openai_responses::StreamState::default()
        .event(&event(r#"{"type":"response.failed"}"#))
        .is_err());
    assert!(openai_responses::StreamState::default()
        .event(&event(r#"{"type":"response.incomplete"}"#))
        .is_err());
    assert!(openai_responses::StreamState::default().complete().is_err());

    let mut fallback = openai_responses::StreamState::default();
    fallback
        .event(&event(
            r#"{"type":"response.completed","response":{"status":"completed","output":[{"type":"message","content":[{"type":"output_text","text":"final"}]}]}}"#,
        ))
        .unwrap();
    assert_eq!(fallback.complete().unwrap().text, "final");

    let mut anthropic = anthropic::StreamState::default();
    assert!(!anthropic
        .event(&event(
            r#"{"type":"message_start","message":{"usage":{"input_tokens":10,"output_tokens":1,"cache_read_input_tokens":2,"cache_creation_input_tokens":3}}}"#
        ))
        .unwrap());
    assert!(!anthropic
        .event(&event(
            r#"{"type":"content_block_delta","delta":{"type":"text_delta","text":"Hi"}}"#
        ))
        .unwrap());
    assert!(!anthropic
        .event(&event(
            r#"{"type":"content_block_delta","delta":{"type":"thinking_delta","thinking":"no"}}"#
        ))
        .unwrap());
    assert!(!anthropic
        .event(&event(
            r#"{"type":"message_delta","delta":{"stop_reason":"end_turn"},"usage":{"output_tokens":7}}"#
        ))
        .unwrap());
    assert!(anthropic
        .event(&event(r#"{"type":"message_stop"}"#))
        .unwrap());
    let anthropic = anthropic.complete().unwrap();
    assert_eq!(anthropic.text, "Hi");
    assert_eq!(anthropic.stop_reason.as_deref(), Some("end_turn"));
    let usage = anthropic.usage.unwrap();
    assert_eq!((usage.input_tokens, usage.output_tokens), (10, 7));
    assert_eq!((usage.cache_read_tokens, usage.cache_write_tokens), (2, 3));
    assert!(anthropic::StreamState::default()
        .event(&event(
            r#"{"type":"error","error":{"type":"overloaded_error","message":"busy"}}"#
        ))
        .is_err());
    assert!(anthropic::StreamState::default().complete().is_err());
}

#[tokio::test]
async fn chat_request_sends_expected_request_and_returns_text() {
    let (base, captured) = spawn_server(Reply::json(
        200,
        json!({
            "choices": [{"message": {"content": "Hello back"}, "finish_reason": "stop"}],
            "usage": {"prompt_tokens": 12, "completion_tokens": 5}
        }),
    ))
    .await;
    let conn = connection(&base, "openai_chat", "bearer", false);
    let text = request(
        &conn,
        Some(SECRET),
        "model-a",
        "System text",
        "User text",
        Duration::from_secs(5),
    )
    .await
    .unwrap();
    assert_eq!(text, "Hello back");

    let captured = captured.await.unwrap();
    let head = captured.text();
    assert!(head.contains("post /v1/chat/completions"), "{head}");
    assert!(
        head.contains(&format!("authorization: bearer {SECRET}")),
        "{head}"
    );
    let body = captured.json();
    assert_eq!(body["model"], "model-a");
    assert_eq!(body["stream"], false);
    assert_eq!(body["messages"][0]["role"], "system");
    assert_eq!(body["messages"][0]["content"], "System text");
    assert_eq!(body["messages"][1]["role"], "user");
    assert_eq!(body["messages"][1]["content"], "User text");
}

#[tokio::test]
async fn chat_streaming_handles_split_utf8_and_records_budget_usage() {
    let event1 = "data: {\"choices\":[{\"delta\":{\"content\":\"caf\u{e9} \"}}]}\n\n";
    let event2 =
        "data: {\"choices\":[{\"delta\":{\"content\":\"\u{4e16}\u{754c}\"},\"finish_reason\":\"stop\"}]}\n\n";
    let event3 = "data: {\"choices\":[],\"usage\":{\"prompt_tokens\":9,\"completion_tokens\":4,\"prompt_tokens_details\":{\"cached_tokens\":2}}}\n\n";
    let event4 = "data: [DONE]\n\n";
    let raw = format!("{event1}{event2}{event3}{event4}");
    let bytes = raw.into_bytes();
    // Split into chunks that cut through multibyte characters and lines.
    let chunks: Vec<Vec<u8>> = bytes.chunks(11).map(|chunk| chunk.to_vec()).collect();
    let (base, captured) = spawn_server(Reply::sse(chunks)).await;
    let conn = connection(&base, "openai_chat", "bearer", true);

    let budget = Budget::new(
        RunLimits {
            max_agent_calls: Some(2),
            max_reported_tokens: Some(1_000),
            ..RunLimits::default()
        },
        None,
    )
    .unwrap();
    let text = budget
        .scope(async {
            let text = request(
                &conn,
                Some(SECRET),
                "model-a",
                "sys",
                "prompt text",
                Duration::from_secs(5),
            )
            .await?;
            Ok::<_, anyhow::Error>(text)
        })
        .await
        .unwrap();
    assert_eq!(text, "caf\u{e9} \u{4e16}\u{754c}");

    let report = budget.report();
    assert_eq!(report.calls, 1);
    assert_eq!(report.missing_usage, 0);
    assert_eq!(report.prompt_bytes, 3 + 11);
    assert_eq!(report.reported_tokens, 13);
    assert_eq!(report.cache_read_tokens, 2);
    let call = &report.ledger[0];
    assert_eq!((call.input_tokens, call.output_tokens), (9, 4));
    assert_eq!(call.stop_reason.as_deref(), Some("stop"));
    assert!(!call.missing_usage);

    let captured = captured.await.unwrap();
    let body = captured.json();
    assert_eq!(body["stream"], true);
    assert_eq!(body["stream_options"]["include_usage"], true);
}

#[tokio::test]
async fn anthropic_uses_api_key_header_version_and_streaming() {
    let events = [
        "event: message_start\ndata: {\"type\":\"message_start\",\"message\":{\"usage\":{\"input_tokens\":10,\"output_tokens\":1,\"cache_read_input_tokens\":2,\"cache_creation_input_tokens\":3}}}\n\n",
        "event: content_block_delta\ndata: {\"type\":\"content_block_delta\",\"delta\":{\"type\":\"text_delta\",\"text\":\"Réponse\"}}\n\n",
        "event: message_delta\ndata: {\"type\":\"message_delta\",\"delta\":{\"stop_reason\":\"end_turn\"},\"usage\":{\"output_tokens\":7}}\n\n",
        "event: message_stop\ndata: {\"type\":\"message_stop\"}\n\n",
    ]
    .iter()
    .map(|event| event.as_bytes().to_vec())
    .collect();
    let (base, captured) = spawn_server(Reply::sse(events)).await;
    let conn = connection(&base, "anthropic_messages", "api_key", true);
    let budget = Budget::new(RunLimits::default(), None).unwrap();
    let text = budget
        .scope(async {
            let text = request(
                &conn,
                Some(SECRET),
                "claude-test",
                "Be brief",
                "Hello",
                Duration::from_secs(5),
            )
            .await?;
            Ok::<_, anyhow::Error>(text)
        })
        .await
        .unwrap();
    assert_eq!(text, "Réponse");

    let report = budget.report();
    assert_eq!(report.reported_tokens, 17);
    assert_eq!(report.cache_read_tokens, 2);
    assert_eq!(report.cache_write_tokens, 3);
    assert_eq!(report.ledger[0].stop_reason.as_deref(), Some("end_turn"));

    let captured = captured.await.unwrap();
    let head = captured.text();
    assert!(head.contains("post /v1/messages"), "{head}");
    assert!(head.contains(&format!("x-api-key: {SECRET}")), "{head}");
    assert!(head.contains("anthropic-version: 2023-06-01"), "{head}");
    assert!(!head.contains("authorization:"), "{head}");
    let body = captured.json();
    assert_eq!(body["model"], "claude-test");
    assert_eq!(body["system"], "Be brief");
    assert_eq!(body["messages"][0]["content"], "Hello");
    assert_eq!(body["max_tokens"], 4096);
    assert_eq!(body["stream"], true);
}

#[tokio::test]
async fn anthropic_edit_scope_raises_ceiling_and_restores_default() {
    let reply = || {
        Reply::json(
            200,
            json!({
                "content": [{"type": "text", "text": "ok"}],
                "stop_reason": "end_turn",
                "usage": {"input_tokens": 1, "output_tokens": 1}
            }),
        )
    };

    // Outside the edit scope the default output ceiling stays unchanged.
    let (base, captured) = spawn_server(reply()).await;
    let conn = connection(&base, "anthropic_messages", "api_key", false);
    request(
        &conn,
        Some(SECRET),
        "claude-test",
        "",
        "Default call",
        Duration::from_secs(5),
    )
    .await
    .unwrap();
    assert_eq!(captured.await.unwrap().json()["max_tokens"], 4096);

    // Project worker edit generation opts into the larger ceiling.
    let (base, captured) = spawn_server(reply()).await;
    let conn = connection(&base, "anthropic_messages", "api_key", false);
    with_extended_anthropic_output(request(
        &conn,
        Some(SECRET),
        "claude-test",
        "",
        "Edit call",
        Duration::from_secs(5),
    ))
    .await
    .unwrap();
    assert_eq!(captured.await.unwrap().json()["max_tokens"], 16384);

    // Leaving the scope restores the default for later calls.
    let (base, captured) = spawn_server(reply()).await;
    let conn = connection(&base, "anthropic_messages", "api_key", false);
    request(
        &conn,
        Some(SECRET),
        "claude-test",
        "",
        "Follow-up call",
        Duration::from_secs(5),
    )
    .await
    .unwrap();
    assert_eq!(captured.await.unwrap().json()["max_tokens"], 4096);
}

#[tokio::test]
async fn anthropic_edit_scope_clamps_to_remaining_reported_tokens() {
    let reply = || {
        Reply::json(
            200,
            json!({
                "content": [{"type": "text", "text": "ok"}],
                "stop_reason": "end_turn",
                "usage": {"input_tokens": 0, "output_tokens": 0}
            }),
        )
    };

    // 5000 total limit minus 1200 reported tokens leaves a 3800-token ceiling.
    let (base, captured) = spawn_server(reply()).await;
    let conn = connection(&base, "anthropic_messages", "api_key", false);
    let budget = Budget::new(
        RunLimits {
            max_reported_tokens: Some(5_000),
            ..RunLimits::default()
        },
        Some(crate::runtime::budget::BudgetReport {
            reported_tokens: 1_200,
            ..Default::default()
        }),
    )
    .unwrap();
    budget
        .scope(with_extended_anthropic_output(request(
            &conn,
            Some(SECRET),
            "claude-test",
            "",
            "Clamped call",
            Duration::from_secs(5),
        )))
        .await
        .unwrap();
    assert_eq!(captured.await.unwrap().json()["max_tokens"], 3800);

    // A remaining allowance below one is clamped to a positive minimum.
    let (base, captured) = spawn_server(reply()).await;
    let conn = connection(&base, "anthropic_messages", "api_key", false);
    let budget = Budget::new(
        RunLimits {
            max_reported_tokens: Some(5_000),
            ..RunLimits::default()
        },
        Some(crate::runtime::budget::BudgetReport {
            reported_tokens: 4_999,
            ..Default::default()
        }),
    )
    .unwrap();
    budget
        .scope(with_extended_anthropic_output(request(
            &conn,
            Some(SECRET),
            "claude-test",
            "",
            "Minimum call",
            Duration::from_secs(5),
        )))
        .await
        .unwrap();
    assert_eq!(captured.await.unwrap().json()["max_tokens"], 1);
}

#[tokio::test]
async fn responses_uses_store_false_and_streams_completed_event() {
    let events = [
        "event: response.output_text.delta\ndata: {\"type\":\"response.output_text.delta\",\"delta\":\"Part \"}\n\n",
        "event: response.output_text.delta\ndata: {\"type\":\"response.output_text.delta\",\"delta\":\"two\"}\n\n",
        "event: response.completed\ndata: {\"type\":\"response.completed\",\"response\":{\"status\":\"completed\",\"usage\":{\"input_tokens\":6,\"output_tokens\":2}}}\n\n",
    ]
    .iter()
    .map(|event| event.as_bytes().to_vec())
    .collect();
    let (base, captured) = spawn_server(Reply::sse(events)).await;
    let conn = connection(&base, "openai_responses", "bearer", true);
    let text = request(
        &conn,
        Some(SECRET),
        "gpt-test",
        "Instructions",
        "Question",
        Duration::from_secs(5),
    )
    .await
    .unwrap();
    assert_eq!(text, "Part two");

    let captured = captured.await.unwrap();
    let head = captured.text();
    assert!(head.contains("post /v1/responses"), "{head}");
    assert!(
        head.contains(&format!("authorization: bearer {SECRET}")),
        "{head}"
    );
    let body = captured.json();
    assert_eq!(body["model"], "gpt-test");
    assert_eq!(body["instructions"], "Instructions");
    assert_eq!(body["input"], "Question");
    assert_eq!(body["store"], false);
    assert_eq!(body["stream"], true);

    // Non-streaming Responses request omits `instructions` when system is empty.
    let (base, captured) = spawn_server(Reply::json(
        200,
        json!({
            "status": "completed",
            "output": [{"type": "message", "content": [{"type": "output_text", "text": "Done"}]}],
            "usage": {"input_tokens": 2, "output_tokens": 1}
        }),
    ))
    .await;
    let conn = connection(&base, "openai_responses", "bearer", false);
    let text = request(
        &conn,
        Some(SECRET),
        "gpt-test",
        "",
        "Only input",
        Duration::from_secs(5),
    )
    .await
    .unwrap();
    assert_eq!(text, "Done");
    let captured = captured.await.unwrap();
    let body = captured.json();
    assert!(body.get("instructions").is_none());
    assert_eq!(body["stream"], false);
}

#[tokio::test]
async fn loopback_without_auth_sends_no_credentials() {
    let (base, captured) = spawn_server(Reply::json(
        200,
        json!({
            "choices": [{"message": {"content": "local"}, "finish_reason": "stop"}],
            "usage": {"prompt_tokens": 1, "completion_tokens": 1}
        }),
    ))
    .await;
    let conn = connection(&base, "openai_chat", "none", false);
    let text = request(
        &conn,
        Some(SECRET),
        "local-model",
        "",
        "Hi",
        Duration::from_secs(5),
    )
    .await
    .unwrap();
    assert_eq!(text, "local");
    let head = captured.await.unwrap().text();
    assert!(!head.contains("authorization:"), "{head}");
    assert!(!head.contains("x-api-key:"), "{head}");
}

#[tokio::test]
async fn classifies_status_errors_without_echoing_bodies_or_following_redirects() {
    for (status, expected) in [
        (401, "Authentication failed"),
        (403, "Permission denied"),
        (404, "not found"),
        (429, "Rate limited"),
        (500, "server error"),
        (400, "rejected"),
    ] {
        let mut reply = Reply::status(status);
        reply
            .chunks
            .push(b"echoed payload that must not leak".to_vec());
        let (base, _captured) = spawn_server(reply).await;
        let conn = connection(&base, "openai_chat", "bearer", false);
        let error = request(
            &conn,
            Some(SECRET),
            "model-a",
            "",
            "Hi",
            Duration::from_secs(5),
        )
        .await
        .unwrap_err()
        .to_string();
        assert!(error.contains(expected), "{status}: {error}");
        assert!(!error.contains("echoed payload"), "{error}");
        assert!(!error.contains(SECRET), "{error}");
    }

    let mut redirect = Reply::status(302);
    redirect
        .headers
        .push(("Location", "http://127.0.0.1:1/other".to_string()));
    let (base, _captured) = spawn_server(redirect).await;
    let conn = connection(&base, "openai_chat", "bearer", false);
    let error = request(
        &conn,
        Some(SECRET),
        "model-a",
        "",
        "Hi",
        Duration::from_secs(5),
    )
    .await
    .unwrap_err()
    .to_string();
    assert!(error.contains("redirect"), "{error}");
}

#[tokio::test]
async fn times_out_and_redacts_echoed_secret_in_content() {
    let mut slow = Reply::json(200, json!({"choices": [{"message": {"content": "late"}}]}));
    slow.delay_before = Duration::from_millis(400);
    let (base, _captured) = spawn_server(slow).await;
    let conn = connection(&base, "openai_chat", "bearer", false);
    let error = request(
        &conn,
        Some(SECRET),
        "model-a",
        "",
        "Hi",
        Duration::from_millis(50),
    )
    .await
    .unwrap_err()
    .to_string();
    assert!(error.contains("timed out"), "{error}");

    let (base, _captured) = spawn_server(Reply::json(
        200,
        json!({
            "choices": [{"message": {"content": format!("key is {SECRET}")}, "finish_reason": "stop"}],
            "usage": {"prompt_tokens": 1, "completion_tokens": 1}
        }),
    ))
    .await;
    let conn = connection(&base, "openai_chat", "bearer", false);
    let text = request(
        &conn,
        Some(SECRET),
        "model-a",
        "",
        "Hi",
        Duration::from_secs(5),
    )
    .await
    .unwrap();
    assert_eq!(text, "key is [REDACTED]");
    assert!(!text.contains(SECRET));
}

#[tokio::test]
async fn missing_usage_and_incomplete_streams_are_reported() {
    let (base, _captured) = spawn_server(Reply::json(
        200,
        json!({"choices": [{"message": {"content": "no usage"}, "finish_reason": "stop"}]}),
    ))
    .await;
    let conn = connection(&base, "openai_chat", "bearer", false);
    let budget = Budget::new(RunLimits::default(), None).unwrap();
    budget
        .scope(async {
            let text = request(
                &conn,
                Some(SECRET),
                "model-a",
                "",
                "Hi",
                Duration::from_secs(5),
            )
            .await?;
            assert_eq!(text, "no usage");
            Ok::<_, anyhow::Error>(())
        })
        .await
        .unwrap();
    let report = budget.report();
    assert_eq!(report.calls, 1);
    assert_eq!(report.missing_usage, 1);
    assert_eq!(report.reported_tokens, 0);
    assert!(report.ledger[0].missing_usage);
    assert_eq!(
        report.ledger[0].usage_reason.as_deref(),
        Some(USAGE_REASON_PROVIDER_OMITTED)
    );

    let (base, _captured) = spawn_server(Reply::sse(vec![
        b"data: {\"choices\":[{\"delta\":{\"content\":\"cut\"}}]}\n\n".to_vec(),
    ]))
    .await;
    let conn = connection(&base, "openai_chat", "bearer", true);
    let error = request(
        &conn,
        Some(SECRET),
        "model-a",
        "",
        "Hi",
        Duration::from_secs(5),
    )
    .await
    .unwrap_err()
    .to_string();
    assert!(error.contains("before completion"), "{error}");
}

#[tokio::test]
async fn transient_failure_followed_by_successful_retry_preserves_attempt_details() {
    let (failed_base, _failed_captured) = spawn_server(Reply::status(500)).await;
    let failed_conn = connection(&failed_base, "openai_chat", "bearer", false);
    let (ok_base, _ok_captured) = spawn_server(Reply::json(
        200,
        json!({
            "choices": [{"message": {"content": "retry ok"}, "finish_reason": "stop"}],
            "usage": {"prompt_tokens": 4, "completion_tokens": 6}
        }),
    ))
    .await;
    let ok_conn = connection(&ok_base, "openai_chat", "bearer", false);
    let budget = Budget::new(RunLimits::default(), None).unwrap();
    let text = budget
        .scope(async {
            let error = request(
                &failed_conn,
                Some(SECRET),
                "model-a",
                "",
                "Hi",
                Duration::from_secs(5),
            )
            .await
            .unwrap_err();
            assert!(is_transient_network_error(&error), "{error:#}");
            request(
                &ok_conn,
                Some(SECRET),
                "model-a",
                "",
                "Hi",
                Duration::from_secs(5),
            )
            .await
        })
        .await
        .unwrap();
    assert_eq!(text, "retry ok");
    let report = budget.report();
    assert_eq!(report.calls, 2);
    assert_eq!(report.reported_tokens, 10);
    assert_eq!(report.missing_usage, 1);
    let failed = &report.ledger[0];
    assert!(failed.missing_usage);
    assert_eq!(
        failed.usage_reason.as_deref(),
        Some(USAGE_REASON_TRANSPORT_ERROR)
    );
    assert_eq!((failed.input_tokens, failed.output_tokens), (0, 0));
    let succeeded = &report.ledger[1];
    assert!(!succeeded.missing_usage);
    assert!(succeeded.usage_reason.is_none());
    assert_eq!((succeeded.input_tokens, succeeded.output_tokens), (4, 6));
}

#[tokio::test]
async fn request_failed_without_usage_is_not_mistaken_for_provider_omission() {
    let (base, _captured) = spawn_server(Reply::status(400)).await;
    let conn = connection(&base, "openai_chat", "bearer", false);
    let budget = Budget::new(RunLimits::default(), None).unwrap();
    let result = budget
        .scope(request(
            &conn,
            Some(SECRET),
            "model-a",
            "",
            "Hi",
            Duration::from_secs(5),
        ))
        .await;
    assert!(result.is_err());
    let report = budget.report();
    assert_eq!(report.calls, 1);
    assert_eq!(report.missing_usage, 1);
    let call = &report.ledger[0];
    assert!(call.missing_usage);
    assert_eq!(
        call.usage_reason.as_deref(),
        Some(USAGE_REASON_REQUEST_FAILED)
    );
}

#[tokio::test]
async fn explicit_zero_usage_is_reported_and_not_missing() {
    let (base, _captured) = spawn_server(Reply::json(
        200,
        json!({
            "choices": [{"message": {"content": "zero"}, "finish_reason": "stop"}],
            "usage": {"prompt_tokens": 0, "completion_tokens": 0}
        }),
    ))
    .await;
    let conn = connection(&base, "openai_chat", "bearer", false);
    let budget = Budget::new(RunLimits::default(), None).unwrap();
    let text = budget
        .scope(request(
            &conn,
            Some(SECRET),
            "model-a",
            "",
            "Hi",
            Duration::from_secs(5),
        ))
        .await
        .unwrap();
    assert_eq!(text, "zero");
    let report = budget.report();
    assert_eq!(report.calls, 1);
    assert_eq!(report.reported_tokens, 0);
    assert_eq!(report.missing_usage, 0);
    let call = &report.ledger[0];
    assert!(!call.missing_usage);
    assert!(call.usage_reason.is_none());
    assert_eq!((call.input_tokens, call.output_tokens), (0, 0));
}

#[tokio::test]
async fn cancelled_in_flight_api_attempt_is_recorded_as_interrupted() {
    let mut slow = Reply::json(
        200,
        json!({
            "choices": [{"message": {"content": "late"}, "finish_reason": "stop"}],
            "usage": {"prompt_tokens": 3, "completion_tokens": 2}
        }),
    );
    slow.delay_before = Duration::from_millis(400);
    let (base, _captured) = spawn_server(slow).await;
    let conn = connection(&base, "openai_chat", "bearer", false);
    let budget = Budget::new(RunLimits::default(), None).unwrap();
    budget
        .scope(async {
            let call = request(
                &conn,
                Some(SECRET),
                "model-a",
                "",
                "Hi",
                Duration::from_secs(5),
            );
            let timed = tokio::time::timeout(Duration::from_millis(20), call).await;
            assert!(timed.is_err());
            Ok::<_, anyhow::Error>(())
        })
        .await
        .unwrap();
    let report = budget.report();
    assert_eq!(report.calls, 1);
    assert_eq!(report.reported_tokens, 0);
    assert_eq!(report.missing_usage, 1);
    let call = &report.ledger[0];
    assert!(call.missing_usage);
    assert_eq!(call.usage_reason.as_deref(), Some(USAGE_REASON_INTERRUPTED));
    assert_eq!((call.input_tokens, call.output_tokens), (0, 0));
}

fn protocol_stream_chunks(protocol: &str, first: &str, second: &str) -> Vec<Vec<u8>> {
    let first_chunk = match protocol {
        "openai_chat" => format!(
            "data: {}\n\n",
            json!({"choices": [{"delta": {"content": first}}]})
        ),
        "openai_responses" => format!(
            "data: {}\n\n",
            json!({"type": "response.output_text.delta", "delta": first})
        ),
        _ => format!(
            "event: message_start\ndata: {}\n\nevent: content_block_delta\ndata: {}\n\n",
            json!({"type": "message_start", "message": {"usage": {"input_tokens": 9, "output_tokens": 1}}}),
            json!({"type": "content_block_delta", "delta": {"type": "text_delta", "text": first}})
        ),
    };
    let second_chunk = match protocol {
        "openai_chat" => format!(
            "data: {}\n\ndata: {}\n\ndata: [DONE]\n\n",
            json!({"choices": [{"delta": {"content": second}, "finish_reason": "stop"}]}),
            json!({"choices": [], "usage": {"prompt_tokens": 9, "completion_tokens": 4}})
        ),
        "openai_responses" => format!(
            "data: {}\n\ndata: {}\n\n",
            json!({"type": "response.output_text.delta", "delta": second}),
            json!({
                "type": "response.completed",
                "response": {
                    "status": "completed",
                    "usage": {"input_tokens": 9, "output_tokens": 4}
                }
            })
        ),
        _ => format!(
            "event: content_block_delta\ndata: {}\n\nevent: message_delta\ndata: {}\n\nevent: message_stop\ndata: {}\n\n",
            json!({"type": "content_block_delta", "delta": {"type": "text_delta", "text": second}}),
            json!({"type": "message_delta", "delta": {"stop_reason": "end_turn"}, "usage": {"output_tokens": 4}}),
            json!({"type": "message_stop"})
        ),
    };
    vec![first_chunk.into_bytes(), second_chunk.into_bytes()]
}

#[tokio::test]
async fn reports_incremental_redacted_progress_for_all_protocols() {
    // Split the real secret across two chunks so the redactor must buffer a
    // partial secret and still redact the completed value.
    let split = SECRET.len() / 2;
    let (secret_head, secret_tail) = SECRET.split_at(split);
    let first = format!("key {secret_head}");
    let second = format!("{secret_tail} done");
    let expected = "key [REDACTED] done";
    for protocol in ["openai_chat", "openai_responses", "anthropic_messages"] {
        let (gate_tx, gate_rx) = oneshot::channel();
        let mut reply = Reply::sse(protocol_stream_chunks(protocol, &first, &second));
        reply.gate = Some(gate_rx);
        let (base, _captured) = spawn_server(reply).await;
        let auth_mode = if protocol == "anthropic_messages" {
            "api_key"
        } else {
            "bearer"
        };
        let conn = connection(&base, protocol, auth_mode, true);
        let (progress_tx, mut progress_rx) = mpsc::unbounded_channel::<String>();
        let sink = Arc::new(progress_tx);
        let progress: crate::runtime::Progress = Arc::new(move |text: &str| {
            let _ = sink.send(text.to_string());
        });
        let handle = tokio::spawn(crate::runtime::PROGRESS.scope(progress, async move {
            request(
                &conn,
                Some(SECRET),
                "model-a",
                "",
                "Hi",
                Duration::from_secs(5),
            )
            .await
        }));

        // The first delta must arrive while the server is still gated.
        let first_delta = tokio::time::timeout(Duration::from_secs(5), progress_rx.recv())
            .await
            .unwrap_or_else(|_| panic!("{protocol}: first progress timed out"))
            .unwrap();
        assert_eq!(
            first_delta, "key ",
            "{protocol}: partial secret must be buffered, not emitted"
        );
        assert!(!first_delta.contains(SECRET), "{protocol}");
        gate_tx.send(()).unwrap();

        let text = handle.await.unwrap().unwrap();
        assert_eq!(text, expected, "{protocol}");
        let mut collected = vec![first_delta];
        while let Ok(item) = progress_rx.try_recv() {
            collected.push(item);
        }
        for item in &collected {
            assert!(
                !item.contains(SECRET),
                "{protocol}: leaked progress {item:?}"
            );
        }
        assert_eq!(collected.concat(), expected, "{protocol}");
    }
}

#[tokio::test]
async fn stream_redactor_buffers_possible_secret_prefix_across_chunks() {
    let collected = Arc::new(std::sync::Mutex::new(Vec::new()));
    let sink = collected.clone();
    let progress: crate::runtime::Progress = Arc::new(move |text: &str| {
        sink.lock().unwrap().push(text.to_string());
    });
    PROGRESS
        .scope(progress, async {
            let mut redactor = StreamRedactor::new(Some("abcdef"));
            redactor.push("xab");
            assert_eq!(collected.lock().unwrap().concat(), "x");
            redactor.push("cd");
            assert_eq!(collected.lock().unwrap().concat(), "x");
            redactor.push("ef!");
            redactor.finish();
        })
        .await;
    let text = collected.lock().unwrap().concat();
    assert_eq!(text, "x[REDACTED]!");
    assert!(!text.contains("abcdef"));
}

#[tokio::test]
async fn meter_reports_once_without_budget_and_records_truncated_usage() {
    let events = vec![
        format!(
            "data: {}\n\n",
            json!({"choices": [{"delta": {"content": "ok"}}]})
        )
        .into_bytes(),
        format!(
            "data: {}\n\ndata: [DONE]\n\n",
            json!({"choices": [], "usage": {"prompt_tokens": 3, "completion_tokens": 2}})
        )
        .into_bytes(),
    ];
    let (base, _captured) = spawn_server(Reply::sse(events)).await;
    let conn = connection(&base, "openai_chat", "bearer", true);
    let calls = Arc::new(std::sync::Mutex::new(Vec::new()));
    let sink = calls.clone();
    let meter: crate::runtime::Meter =
        Arc::new(move |input, output| sink.lock().unwrap().push((input, output)));
    let text = METER
        .scope(
            meter,
            request(
                &conn,
                Some(SECRET),
                "model-a",
                "",
                "Hi",
                Duration::from_secs(5),
            ),
        )
        .await
        .unwrap();
    assert_eq!(text, "ok");
    assert_eq!(*calls.lock().unwrap(), vec![(3, 2)]);

    // Truncated stream: usage arrived but the terminal event did not. The
    // partial text is not applied, yet usage is still metered and budgeted.
    let usage_chunk = format!(
        "data: {}\n\ndata: {}\n\n",
        json!({"choices": [], "usage": {"prompt_tokens": 9, "completion_tokens": 4}}),
        json!({"choices": [], "usage": {"prompt_tokens": 9, "completion_tokens": 4}})
    );
    let events = vec![
        format!(
            "data: {}\n\n",
            json!({"choices": [{"delta": {"content": "partial"}}]})
        )
        .into_bytes(),
        usage_chunk.into_bytes(),
    ];
    let (base, _captured) = spawn_server(Reply::sse(events)).await;
    let conn = connection(&base, "openai_chat", "bearer", true);
    let budget = Budget::new(RunLimits::default(), None).unwrap();
    let calls = Arc::new(std::sync::Mutex::new(Vec::new()));
    let sink = calls.clone();
    let meter: crate::runtime::Meter =
        Arc::new(move |input, output| sink.lock().unwrap().push((input, output)));
    let result = budget
        .scope(async {
            METER
                .scope(
                    meter,
                    request(
                        &conn,
                        Some(SECRET),
                        "model-a",
                        "",
                        "Hi",
                        Duration::from_secs(5),
                    ),
                )
                .await
        })
        .await;
    let error = result.unwrap_err().to_string();
    assert!(error.contains("before completion"), "{error}");
    assert_eq!(*calls.lock().unwrap(), vec![(9, 4)]);
    let report = budget.report();
    assert_eq!(report.calls, 1);
    assert_eq!(report.reported_tokens, 13);
    assert_eq!(report.missing_usage, 0);
}

#[tokio::test]
async fn records_usage_from_failed_and_duplicate_terminal_responses() {
    let (base, _captured) = spawn_server(Reply::json(
        200,
        json!({
            "status": "incomplete",
            "output": [{"type": "message", "content": [{"type": "output_text", "text": "cut"}]}],
            "usage": {"input_tokens": 7, "output_tokens": 2}
        }),
    ))
    .await;
    let conn = connection(&base, "openai_responses", "bearer", false);
    let budget = Budget::new(RunLimits::default(), None).unwrap();
    let calls = Arc::new(std::sync::Mutex::new(Vec::new()));
    let sink = calls.clone();
    let meter: crate::runtime::Meter =
        Arc::new(move |input, output| sink.lock().unwrap().push((input, output)));
    let result = budget
        .scope(async {
            METER
                .scope(
                    meter,
                    request(
                        &conn,
                        Some(SECRET),
                        "model-a",
                        "",
                        "Hi",
                        Duration::from_secs(5),
                    ),
                )
                .await
        })
        .await;
    let error = result.unwrap_err().to_string();
    assert!(error.contains("incomplete"), "{error}");
    assert_eq!(*calls.lock().unwrap(), vec![(7, 2)]);
    let report = budget.report();
    assert_eq!(report.reported_tokens, 9);
    assert_eq!(report.missing_usage, 0);
    assert_eq!(report.ledger[0].stop_reason.as_deref(), Some("incomplete"));

    // Duplicate terminal events after the first response.completed are ignored.
    let completed = json!({
        "type": "response.completed",
        "response": {
            "status": "completed",
            "usage": {"input_tokens": 6, "output_tokens": 2}
        }
    });
    let duplicate = json!({
        "type": "response.completed",
        "response": {
            "status": "completed",
            "usage": {"input_tokens": 90, "output_tokens": 90}
        }
    });
    let chunk = format!(
        "data: {}\n\ndata: {completed}\n\ndata: {duplicate}\n\n",
        json!({"type": "response.output_text.delta", "delta": "ok"})
    );
    let (base, _captured) = spawn_server(Reply::sse(vec![chunk.into_bytes()])).await;
    let conn = connection(&base, "openai_responses", "bearer", true);
    let calls = Arc::new(std::sync::Mutex::new(Vec::new()));
    let sink = calls.clone();
    let meter: crate::runtime::Meter =
        Arc::new(move |input, output| sink.lock().unwrap().push((input, output)));
    let text = METER
        .scope(
            meter,
            request(
                &conn,
                Some(SECRET),
                "model-a",
                "",
                "Hi",
                Duration::from_secs(5),
            ),
        )
        .await
        .unwrap();
    assert_eq!(text, "ok");
    assert_eq!(*calls.lock().unwrap(), vec![(6, 2)]);
}

#[tokio::test]
async fn endpoint_is_authoritative_and_auth_headers_match_auth_mode() {
    let (base, captured) = spawn_server(Reply::json(
        200,
        json!({
            "choices": [{"message": {"content": "pinned"}, "finish_reason": "stop"}],
            "usage": {"prompt_tokens": 1, "completion_tokens": 1}
        }),
    ))
    .await;
    let mut conn = connection(&format!("{base}/wrong/v1"), "openai_chat", "api_key", false);
    conn.endpoint = format!("{base}/pinned/v1/chat/completions");
    let text = request(
        &conn,
        Some(SECRET),
        "model-a",
        "",
        "Hi",
        Duration::from_secs(5),
    )
    .await
    .unwrap();
    assert_eq!(text, "pinned");
    let captured = captured.await.unwrap();
    let head = captured.text();
    assert!(head.contains("post /pinned/v1/chat/completions"), "{head}");
    assert!(!head.contains("/wrong/"), "{head}");
    assert!(head.contains(&format!("x-api-key: {SECRET}")), "{head}");
    assert!(!head.contains("authorization:"), "{head}");

    let (base, captured) = spawn_server(Reply::json(
        200,
        json!({
            "content": [{"type": "text", "text": "anthropic"}],
            "stop_reason": "end_turn",
            "usage": {"input_tokens": 1, "output_tokens": 1}
        }),
    ))
    .await;
    let mut conn = connection(&base, "anthropic_messages", "bearer", false);
    conn.endpoint = format!("{base}/v1/messages");
    let text = request(
        &conn,
        Some(SECRET),
        "model-a",
        "",
        "Hi",
        Duration::from_secs(5),
    )
    .await
    .unwrap();
    assert_eq!(text, "anthropic");
    let head = captured.await.unwrap().text();
    assert!(
        head.contains(&format!("authorization: bearer {SECRET}")),
        "{head}"
    );
    assert!(!head.contains("x-api-key:"), "{head}");
    assert!(head.contains("anthropic-version: 2023-06-01"), "{head}");
}

#[tokio::test]
async fn invoke_rejects_unknown_or_unpinned_api_agents() {
    let dir = tempfile::tempdir().unwrap();
    let mut hub = HubConfig::new(dir.path());
    hub.data_dir = dir.path().to_path_buf();

    let error = invoke(&hub, "missing", "Hi").await.unwrap_err().to_string();
    assert!(error.contains("Unknown API agent"), "{error}");

    let profile: crate::registry::Profile = serde_json::from_value(json!({
        "id": "agent-1",
        "name": "Custom agent",
        "engine": "api",
        "model": "model-a",
        "instructions": "",
        "enabled": true,
        "connection_id": "conn-1",
        "allow_edits": false
    }))
    .unwrap();
    hub.api_profiles.insert("agent-1".into(), profile.clone());

    let error = invoke(&hub, "agent-1", "Hi").await.unwrap_err().to_string();
    assert!(error.contains("not pinned"), "{error}");

    hub.connection_revisions.insert("conn-1".into(), 1);
    let error = invoke(&hub, "agent-1", "Hi").await.unwrap_err().to_string();
    assert!(!error.is_empty());

    let mut disabled = profile;
    disabled.enabled = false;
    hub.api_profiles.insert("agent-1".into(), disabled);
    let error = invoke(&hub, "agent-1", "Hi").await.unwrap_err().to_string();
    assert!(error.contains("disabled"), "{error}");
}
