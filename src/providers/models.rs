//! Model listing for custom API connections.
//!
//! The adapter sends bounded GET requests to the canonical models endpoint
//! derived from the connection's protocol endpoint. It never generates content,
//! follows redirects, retries, or exposes provider error bodies, raw model IDs,
//! or credentials.

use std::collections::BTreeSet;
use std::time::Duration;

use reqwest::header::ACCEPT;
use reqwest::{Client, Url};
use serde_json::Value;
use tokio::time::{timeout_at, Instant};

use super::{anthropic, http, redact_secret, Protocol, MAX_RESPONSE_BYTES};
use crate::connections::Connection;

/// Maximum Anthropic pages fetched while following `has_more`.
const MAX_MODEL_PAGES: usize = 5;
/// Maximum distinct model IDs returned for one connection.
const MAX_MODELS: usize = 2000;
/// Maximum accepted length for an Anthropic pagination cursor.
const MAX_CURSOR_CHARS: usize = 200;
/// Maximum accepted length for a listed model ID; matches the frontend registry.
const MAX_MODEL_ID_CHARS: usize = 100;

/// Classified model listing failure for the API layer.
#[derive(Debug, Clone)]
pub(crate) struct ModelsError {
    message: String,
    upstream_status: Option<u16>,
    timeout: bool,
}

impl ModelsError {
    pub(crate) fn bad_gateway(message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
            upstream_status: None,
            timeout: false,
        }
    }

    pub(crate) fn timed_out(message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
            upstream_status: None,
            timeout: true,
        }
    }

    pub(crate) fn upstream(status: u16, message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
            upstream_status: Some(status),
            timeout: false,
        }
    }

    pub(crate) fn message(&self) -> &str {
        &self.message
    }

    pub(crate) fn upstream_status(&self) -> Option<u16> {
        self.upstream_status
    }

    pub(crate) fn is_timeout(&self) -> bool {
        self.timeout
    }

    fn redact_key(self, key: Option<&str>) -> Self {
        Self {
            message: redact_secret(&self.message, key),
            ..self
        }
    }
}

/// List model IDs offered by a connection, sorted and deduplicated.
pub(crate) async fn list_models(
    connection: &Connection,
    key: Option<&str>,
    timeout: Duration,
) -> Result<Vec<String>, ModelsError> {
    list_models_inner(connection, key, timeout)
        .await
        .map_err(|error| error.redact_key(key))
}

async fn list_models_inner(
    connection: &Connection,
    key: Option<&str>,
    timeout: Duration,
) -> Result<Vec<String>, ModelsError> {
    let protocol = Protocol::parse(&connection.protocol)
        .map_err(|_| ModelsError::bad_gateway("Unsupported connection protocol"))?;
    let mut headers = http::auth_headers(&connection.auth_mode, key)
        .map_err(|err| ModelsError::bad_gateway(err.to_string()))?;
    if protocol == Protocol::AnthropicMessages {
        headers.push(("anthropic-version", anthropic::VERSION.to_string()));
    }
    let base_url = resolve_models_url(connection, protocol)?;
    let client = http::client().map_err(|err| ModelsError::bad_gateway(err.to_string()))?;
    let deadline = Instant::now() + timeout;
    let mut models = BTreeSet::new();
    let mut after_id: Option<String> = None;

    for page in 0..MAX_MODEL_PAGES {
        let url = match after_id.as_deref() {
            Some(cursor) => with_after_id(&base_url, cursor),
            None => base_url.clone(),
        };
        let raw = fetch_page(&client, &url, &headers, deadline).await?;
        let value: Value = serde_json::from_slice(&raw)
            .map_err(|_| ModelsError::bad_gateway("Provider returned an invalid JSON response"))?;
        let next = collect_page(&value, protocol, key, &mut models)?;
        if protocol != Protocol::AnthropicMessages || !next.has_more {
            break;
        }
        let Some(cursor) = next.last_id else {
            return Err(ModelsError::bad_gateway(
                "Provider returned an invalid model list",
            ));
        };
        if cursor.chars().count() > MAX_CURSOR_CHARS || cursor.chars().any(char::is_control) {
            return Err(ModelsError::bad_gateway(
                "Provider returned an invalid model list",
            ));
        }
        if after_id.as_deref() == Some(cursor.as_str()) {
            return Err(ModelsError::bad_gateway(
                "Provider returned a repeating pagination cursor",
            ));
        }
        if page + 1 == MAX_MODEL_PAGES {
            return Err(ModelsError::bad_gateway(
                "Provider model list exceeded the pagination limit",
            ));
        }
        after_id = Some(cursor);
    }
    Ok(models.into_iter().collect())
}

/// Derive the models endpoint by replacing the protocol suffix while keeping
/// any gateway path prefix, including `/v1`.
pub(super) fn resolve_models_url(
    connection: &Connection,
    protocol: Protocol,
) -> Result<Url, ModelsError> {
    let mut url = http::resolve_endpoint(connection, protocol)
        .map_err(|err| ModelsError::bad_gateway(err.to_string()))?;
    let suffix = format!("/{}", protocol.endpoint_suffix());
    let path = url.path().trim_end_matches('/');
    if !path.to_ascii_lowercase().ends_with(&suffix) {
        return Err(ModelsError::bad_gateway(
            "Connection URL does not end with a known protocol endpoint",
        ));
    }
    let prefix = &path[..path.len() - suffix.len()];
    url.set_path(&format!("{prefix}/models"));
    Ok(url)
}

fn with_after_id(base: &Url, after_id: &str) -> Url {
    let mut url = base.clone();
    url.query_pairs_mut().append_pair("after_id", after_id);
    url
}

struct PageInfo {
    has_more: bool,
    last_id: Option<String>,
}

/// Validate and merge one models response page. Invalid IDs are dropped rather
/// than echoed back to the browser.
fn collect_page(
    value: &Value,
    protocol: Protocol,
    key: Option<&str>,
    models: &mut BTreeSet<String>,
) -> Result<PageInfo, ModelsError> {
    if value.get("type").and_then(Value::as_str) == Some("error")
        || value.get("error").is_some_and(|error| !error.is_null())
    {
        return Err(ModelsError::bad_gateway(
            "Provider returned an error response",
        ));
    }
    let data = value
        .get("data")
        .and_then(Value::as_array)
        .ok_or_else(|| ModelsError::bad_gateway("Provider returned an invalid model list"))?;
    for entry in data {
        if let Some(raw) = entry.get("id").and_then(Value::as_str) {
            if let Some(id) = sanitize_model_id(raw, key) {
                models.insert(id);
                if models.len() > MAX_MODELS {
                    return Err(ModelsError::bad_gateway(
                        "Provider returned too many models",
                    ));
                }
            }
        }
    }
    let has_more = protocol == Protocol::AnthropicMessages
        && value
            .get("has_more")
            .and_then(Value::as_bool)
            .unwrap_or(false);
    let last_id = value
        .get("last_id")
        .and_then(Value::as_str)
        .filter(|cursor| !cursor.is_empty())
        .map(str::to_owned)
        .or_else(|| {
            data.iter().rev().find_map(|entry| {
                entry
                    .get("id")
                    .and_then(Value::as_str)
                    .filter(|cursor| !cursor.is_empty())
                    .map(str::to_owned)
            })
        });
    Ok(PageInfo { has_more, last_id })
}

/// Keep only plausible model IDs and never return a value containing the secret.
fn sanitize_model_id(raw: &str, key: Option<&str>) -> Option<String> {
    if raw.is_empty()
        || raw.chars().count() > MAX_MODEL_ID_CHARS
        || raw.chars().any(char::is_control)
        || raw.trim() != raw
    {
        return None;
    }
    if let Some(secret) = key.filter(|secret| !secret.is_empty()) {
        if raw.contains(secret) {
            return None;
        }
    }
    Some(raw.to_owned())
}

async fn fetch_page(
    client: &Client,
    url: &Url,
    headers: &[(&'static str, String)],
    deadline: Instant,
) -> Result<Vec<u8>, ModelsError> {
    let mut builder = client.get(url.clone()).header(ACCEPT, "application/json");
    for (name, value) in headers {
        builder = builder.header(*name, value.as_str());
    }
    let mut response = match timeout_at(deadline, builder.send()).await {
        Ok(Ok(response)) => response,
        Ok(Err(err)) => {
            return Err(ModelsError::bad_gateway(format!(
                "Network error: {}",
                err.without_url()
            )))
        }
        Err(_) => return Err(ModelsError::timed_out("Provider request timed out")),
    };
    let status = response.status();
    if status.is_redirection() {
        return Err(ModelsError::bad_gateway(format!(
            "Provider returned a redirect (HTTP {}); automatic redirects are not followed",
            status.as_u16()
        )));
    }
    if !status.is_success() {
        return Err(ModelsError::upstream(
            status.as_u16(),
            http::status_error(status).to_string(),
        ));
    }
    read_bounded(&mut response, deadline).await
}

/// Read a complete response body with a size cap and shared deadline.
async fn read_bounded(
    response: &mut reqwest::Response,
    deadline: Instant,
) -> Result<Vec<u8>, ModelsError> {
    let mut body = Vec::new();
    loop {
        let chunk = match timeout_at(deadline, response.chunk()).await {
            Ok(Ok(Some(chunk))) => chunk,
            Ok(Ok(None)) => break,
            Ok(Err(err)) => {
                return Err(ModelsError::bad_gateway(format!(
                    "Network error while reading the provider response: {}",
                    err.without_url()
                )))
            }
            Err(_) => return Err(ModelsError::timed_out("Provider response timed out")),
        };
        if body.len().saturating_add(chunk.len()) > MAX_RESPONSE_BYTES {
            return Err(ModelsError::bad_gateway(
                "Provider response exceeded the maximum size",
            ));
        }
        body.extend_from_slice(&chunk);
    }
    Ok(body)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::connections::Connection;
    use serde_json::json;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;
    use tokio::sync::mpsc;

    const SECRET: &str = "models-test-secret";

    fn connection(base_url: &str, protocol: &str, auth_mode: &str) -> Connection {
        Connection {
            id: "conn-1".into(),
            name: "Models fixture".into(),
            base_url: base_url.into(),
            endpoint: String::new(),
            protocol: protocol.into(),
            auth_mode: auth_mode.into(),
            enabled: true,
            stream: false,
            has_key: auth_mode != "none",
            revision: 1,
        }
    }

    struct CapturedRequest {
        method: String,
        target: String,
        head: String,
    }

    fn header(head: &str, name: &str) -> Option<String> {
        head.lines().skip(1).find_map(|line| {
            let (key, value) = line.split_once(':')?;
            key.eq_ignore_ascii_case(name)
                .then(|| value.trim().to_owned())
        })
    }

    struct FixtureReply {
        status: u16,
        content_type: &'static str,
        body: Vec<u8>,
        delay: Duration,
    }

    impl FixtureReply {
        fn json(status: u16, value: Value) -> Self {
            Self {
                status,
                content_type: "application/json",
                body: serde_json::to_vec(&value).unwrap(),
                delay: Duration::ZERO,
            }
        }

        fn text(status: u16, body: &str) -> Self {
            Self {
                status,
                content_type: "text/plain",
                body: body.as_bytes().to_vec(),
                delay: Duration::ZERO,
            }
        }

        fn delayed(mut self, delay: Duration) -> Self {
            self.delay = delay;
            self
        }
    }

    async fn spawn_fixture(
        replies: Vec<FixtureReply>,
    ) -> (String, mpsc::UnboundedReceiver<CapturedRequest>) {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let (tx, rx) = mpsc::unbounded_channel();
        tokio::spawn(async move {
            for reply in replies {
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
                let mut parts = head.lines().next().unwrap_or_default().split_whitespace();
                let method = parts.next().unwrap_or_default().to_string();
                let target = parts.next().unwrap_or_default().to_string();
                let _ = tx.send(CapturedRequest {
                    method,
                    target,
                    head,
                });
                if !reply.delay.is_zero() {
                    tokio::time::sleep(reply.delay).await;
                }
                let reason = match reply.status {
                    200 => "OK",
                    302 => "Found",
                    401 => "Unauthorized",
                    403 => "Forbidden",
                    404 => "Not Found",
                    429 => "Too Many Requests",
                    500 => "Internal Server Error",
                    504 => "Gateway Timeout",
                    _ => "Status",
                };
                let response_head = format!(
                    "HTTP/1.1 {} {}\r\nContent-Type: {}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    reply.status,
                    reason,
                    reply.content_type,
                    reply.body.len()
                );
                if stream.write_all(response_head.as_bytes()).await.is_err() {
                    return;
                }
                if stream.write_all(&reply.body).await.is_err() {
                    return;
                }
                let _ = stream.shutdown().await;
            }
        });
        (format!("http://{addr}"), rx)
    }

    #[test]
    fn derives_canonical_models_urls_and_rejects_conflicts() {
        let cases = [
            (
                "https://gateway.example",
                "openai_chat",
                "https://gateway.example/v1/models",
            ),
            (
                "https://gateway.example/team/v1",
                "openai_chat",
                "https://gateway.example/team/v1/models",
            ),
            (
                "https://gateway.example/team/v1/",
                "openai_responses",
                "https://gateway.example/team/v1/models",
            ),
            (
                "https://gateway.example/team/v1/messages",
                "anthropic_messages",
                "https://gateway.example/team/v1/models",
            ),
            (
                "https://gateway.example/proxy/responses",
                "openai_responses",
                "https://gateway.example/proxy/models",
            ),
            (
                "http://127.0.0.1:11434/v1/chat/completions",
                "openai_chat",
                "http://127.0.0.1:11434/v1/models",
            ),
            (
                "https://gateway.example/custom/v1",
                "openai_responses",
                "https://gateway.example/custom/v1/models",
            ),
        ];
        for (base, protocol, expected) in cases {
            let conn = connection(base, protocol, "bearer");
            let parsed = Protocol::parse(protocol).unwrap();
            assert_eq!(
                resolve_models_url(&conn, parsed).unwrap().as_str(),
                expected,
                "base {base} protocol {protocol}"
            );
        }

        let mut pinned = connection("https://wrong.example/v1", "openai_chat", "bearer");
        pinned.endpoint = "https://gateway.example/pinned/v1/chat/completions".into();
        assert_eq!(
            resolve_models_url(&pinned, Protocol::OpenAiChat)
                .unwrap()
                .as_str(),
            "https://gateway.example/pinned/v1/models"
        );

        let mut conflicting = connection("https://gateway.example/v1", "openai_chat", "bearer");
        conflicting.endpoint = "https://gateway.example/v1/responses".into();
        assert!(resolve_models_url(&conflicting, Protocol::OpenAiChat).is_err());

        let mut custom = connection("https://gateway.example/v1", "openai_chat", "bearer");
        custom.endpoint = "https://gateway.example/custom".into();
        assert!(resolve_models_url(&custom, Protocol::OpenAiChat).is_err());
    }

    #[test]
    fn filters_invalid_and_secret_model_ids() {
        let mut models = BTreeSet::new();
        let value = json!({
            "data": [
                {"id": "zeta"},
                {"id": "alpha"},
                {"id": "zeta"},
                {"id": "bad\nid"},
                {"id": " leading"},
                {"id": " trailing "},
                {"id": ""},
                {"id": 7},
                {"id": format!("prefix-{SECRET}-suffix")},
                {"id": "x".repeat(MAX_MODEL_ID_CHARS + 1)}
            ]
        });
        let page = collect_page(&value, Protocol::OpenAiChat, Some(SECRET), &mut models).unwrap();
        assert!(!page.has_more);
        assert_eq!(
            models.into_iter().collect::<Vec<_>>(),
            vec!["alpha".to_string(), "zeta".to_string()]
        );

        let mut empty = BTreeSet::new();
        let error = collect_page(
            &json!({"error": {"message": format!("upstream leaked {SECRET}")}}),
            Protocol::OpenAiResponses,
            Some(SECRET),
            &mut empty,
        )
        .err()
        .expect("provider error response should be rejected");
        assert_eq!(error.upstream_status(), None);
        assert!(!error.message().contains(SECRET));
        assert!(!error.message().contains("upstream leaked"));

        let error = collect_page(
            &json!({"object": "list"}),
            Protocol::OpenAiChat,
            Some(SECRET),
            &mut empty,
        )
        .err()
        .expect("missing data should be rejected");
        assert!(error.message().contains("invalid model list"));
    }

    #[tokio::test]
    async fn lists_openai_models_with_bearer_auth_at_canonical_path() {
        let (base, mut requests) = spawn_fixture(vec![FixtureReply::json(
            200,
            json!({
                "object": "list",
                "data": [
                    {"id": "model-b"},
                    {"id": "model-a"},
                    {"id": "model-b"}
                ]
            }),
        )])
        .await;
        let conn = connection(&format!("{base}/team/v1"), "openai_responses", "bearer");
        let models = list_models(&conn, Some(SECRET), Duration::from_secs(5))
            .await
            .unwrap();
        assert_eq!(models, vec!["model-a", "model-b"]);
        let request = requests.recv().await.unwrap();
        assert_eq!(request.method, "GET");
        assert_eq!(request.target, "/team/v1/models");
        let expected = format!("Bearer {SECRET}");
        assert_eq!(
            header(&request.head, "authorization").as_deref(),
            Some(expected.as_str())
        );
        assert!(header(&request.head, "anthropic-version").is_none());
    }

    #[tokio::test]
    async fn lists_anthropic_models_with_pagination_and_version_header() {
        let (base, mut requests) = spawn_fixture(vec![
            FixtureReply::json(
                200,
                json!({
                    "data": [{"id": "claude-b"}, {"id": "claude-a"}],
                    "has_more": true,
                    "last_id": "claude-b"
                }),
            ),
            FixtureReply::json(
                200,
                json!({
                    "data": [{"id": "claude-a"}, {"id": "claude-c"}],
                    "has_more": false
                }),
            ),
        ])
        .await;
        let conn = connection(
            &format!("{base}/prefix/v1"),
            "anthropic_messages",
            "api_key",
        );
        let models = list_models(&conn, Some(SECRET), Duration::from_secs(5))
            .await
            .unwrap();
        assert_eq!(models, vec!["claude-a", "claude-b", "claude-c"]);

        let first = requests.recv().await.unwrap();
        assert_eq!(first.method, "GET");
        assert_eq!(first.target, "/prefix/v1/models");
        assert_eq!(header(&first.head, "x-api-key").as_deref(), Some(SECRET));
        assert_eq!(
            header(&first.head, "anthropic-version").as_deref(),
            Some(anthropic::VERSION)
        );
        assert!(header(&first.head, "authorization").is_none());

        let second = requests.recv().await.unwrap();
        assert_eq!(second.target, "/prefix/v1/models?after_id=claude-b");
        assert_eq!(header(&second.head, "x-api-key").as_deref(), Some(SECRET));
    }

    #[tokio::test]
    async fn sanitizes_upstream_errors_and_rejects_redirects_and_bad_bodies() {
        let (base, _) = spawn_fixture(vec![
            FixtureReply::json(
                401,
                json!({"error": {"message": format!("invalid key {SECRET}")}}),
            ),
            FixtureReply::text(200, "not json"),
            FixtureReply::text(302, "redirect"),
            FixtureReply::json(200, json!({"error": "provider failure"})),
        ])
        .await;
        let conn = connection(&format!("{base}/v1"), "openai_chat", "bearer");

        let auth = list_models(&conn, Some(SECRET), Duration::from_secs(5))
            .await
            .unwrap_err();
        assert_eq!(auth.upstream_status(), Some(401));
        assert!(!auth.is_timeout());
        assert!(!auth.message().contains(SECRET));
        assert!(!auth.message().contains("invalid key"));

        let invalid = list_models(&conn, Some(SECRET), Duration::from_secs(5))
            .await
            .unwrap_err();
        assert_eq!(invalid.upstream_status(), None);
        assert!(!invalid.message().contains("not json"));

        let redirect = list_models(&conn, Some(SECRET), Duration::from_secs(5))
            .await
            .unwrap_err();
        assert_eq!(redirect.upstream_status(), None);
        assert!(redirect.message().contains("redirect"));

        let error_body = list_models(&conn, Some(SECRET), Duration::from_secs(5))
            .await
            .unwrap_err();
        assert_eq!(error_body.upstream_status(), None);
        assert!(error_body.message().contains("error response"));
        assert!(!error_body.message().contains("provider failure"));
    }

    #[tokio::test]
    async fn reports_timeouts_as_timeout_errors() {
        let (base, _) = spawn_fixture(vec![
            FixtureReply::json(200, json!({"data": []})).delayed(Duration::from_millis(300))
        ])
        .await;
        let conn = connection(&format!("{base}/v1"), "openai_chat", "bearer");
        let started = std::time::Instant::now();
        let error = list_models(&conn, Some(SECRET), Duration::from_millis(30))
            .await
            .unwrap_err();
        assert!(error.is_timeout());
        assert_eq!(error.upstream_status(), None);
        assert!(error.message().contains("timed out"));
        assert!(started.elapsed() < Duration::from_secs(2));
    }

    #[tokio::test]
    async fn stops_bounded_anthropic_pagination_on_a_repeating_cursor() {
        let (base, mut requests) = spawn_fixture(vec![
            FixtureReply::json(
                200,
                json!({"data": [{"id": "m1"}], "has_more": true, "last_id": "m1"}),
            ),
            FixtureReply::json(
                200,
                json!({"data": [{"id": "m1"}], "has_more": true, "last_id": "m1"}),
            ),
        ])
        .await;
        let conn = connection(&format!("{base}/v1"), "anthropic_messages", "api_key");
        let error = list_models(&conn, Some(SECRET), Duration::from_secs(5))
            .await
            .unwrap_err();
        assert!(error.message().contains("pagination"));
        let _ = requests.recv().await.unwrap();
        let _ = requests.recv().await.unwrap();
        assert!(requests.try_recv().is_err());
    }
}
