//! Shared HTTP transport: URL resolution, auth headers, bounded reads and
//! timeout-aware streaming.

use anyhow::{anyhow, bail, Result};
use reqwest::header::{ACCEPT, CONTENT_TYPE};
use reqwest::{Client, Response, StatusCode, Url};
use serde_json::Value;
use tokio::time::{timeout_at, Instant};

use super::sse::{SseEvent, SseParser};
use super::{Protocol, MAX_RESPONSE_BYTES};

/// Known complete endpoint suffixes and the protocol each belongs to.
const FULL_ENDPOINTS: [(&str, Protocol); 3] = [
    ("/chat/completions", Protocol::OpenAiChat),
    ("/responses", Protocol::OpenAiResponses),
    ("/messages", Protocol::AnthropicMessages),
];

/// Build the HTTP client. Redirects, environment proxies and automatic retries
/// are disabled so credentials cannot be forwarded and paid requests are never
/// silently replayed.
pub(super) fn client() -> Result<Client> {
    Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .no_proxy()
        .user_agent("navo/0.3.0")
        .retry(reqwest::retry::never())
        .build()
        .map_err(|_| anyhow!("Cannot initialize the HTTP client"))
}

/// Build authentication headers for one request.
///
/// `none` sends no credentials and is only valid for loopback endpoints (the
/// loopback check happens during endpoint resolution). `bearer` sends
/// `Authorization: Bearer`. `api_key` sends `x-api-key`. The header always
/// matches `auth_mode`, independent of the selected protocol.
pub(super) fn auth_headers(
    auth_mode: &str,
    key: Option<&str>,
) -> Result<Vec<(&'static str, String)>> {
    match auth_mode {
        "none" => Ok(Vec::new()),
        "bearer" | "api_key" => {
            let key = key
                .filter(|value| !value.is_empty())
                .ok_or_else(|| anyhow!("Connection API key is missing"))?;
            if !key.bytes().all(|byte| byte.is_ascii_graphic()) {
                bail!("Connection API key is invalid");
            }
            if auth_mode == "bearer" {
                Ok(vec![("Authorization", format!("Bearer {key}"))])
            } else {
                Ok(vec![("x-api-key", key.to_string())])
            }
        }
        other => bail!("Unsupported auth mode '{other}'"),
    }
}

/// Resolve the final request URL for a connection and protocol.
///
/// When the connection has a pinned `endpoint`, that exact destination is
/// authoritative and is never replaced by a reconstructed URL. Otherwise a
/// host-only base URL gets `/v1/<endpoint>`, a custom path prefix is kept and
/// the endpoint path is appended, and a base URL that already ends with a
/// known full endpoint is used verbatim. A mismatch between the endpoint
/// suffix and the selected protocol is rejected before sending.
pub(super) fn resolve_endpoint(
    connection: &crate::connections::Connection,
    protocol: Protocol,
) -> Result<Url> {
    let endpoint = connection.endpoint.trim();
    if !endpoint.is_empty() {
        let url = Url::parse(endpoint).map_err(|_| anyhow!("Connection URL is invalid"))?;
        validate_url(&url)?;
        let path = url.path().trim_end_matches('/');
        let path = if path.is_empty() { "/" } else { path };
        if let Some(found) = detect_endpoint_suffix(path) {
            if found != protocol {
                bail!(
                    "Connection URL protocol conflict: the URL ends with the {} endpoint, not {}",
                    found.name(),
                    protocol.name()
                );
            }
        }
        if connection.auth_mode == "none" && !is_loopback(&url) {
            bail!("Connections without authentication are only allowed for loopback addresses");
        }
        return Ok(url);
    }

    let base = connection.base_url.trim();
    if base.is_empty() {
        bail!("Connection URL is empty");
    }
    let parsed = Url::parse(base).map_err(|_| anyhow!("Connection URL is invalid"))?;
    validate_url(&parsed)?;

    let path = parsed.path().trim_end_matches('/');
    let path = if path.is_empty() { "/" } else { path };
    let trimmed = base.trim_end_matches('/');
    let target = if let Some(found) = detect_endpoint_suffix(path) {
        if found != protocol {
            bail!(
                "Connection URL protocol conflict: the URL ends with the {} endpoint, not {}",
                found.name(),
                protocol.name()
            );
        }
        trimmed.to_string()
    } else if path == "/" {
        format!("{trimmed}/v1/{}", protocol.endpoint_suffix())
    } else {
        format!("{trimmed}/{}", protocol.endpoint_suffix())
    };

    let url = Url::parse(&target).map_err(|_| anyhow!("Connection URL is invalid"))?;
    validate_url(&url)?;
    if connection.auth_mode == "none" && !is_loopback(&url) {
        bail!("Connections without authentication are only allowed for loopback addresses");
    }
    Ok(url)
}

fn detect_endpoint_suffix(path: &str) -> Option<Protocol> {
    FULL_ENDPOINTS
        .iter()
        .find_map(|(suffix, protocol)| path.ends_with(suffix).then_some(*protocol))
}

fn validate_url(url: &Url) -> Result<()> {
    match url.scheme() {
        "https" => {}
        "http" if is_loopback(url) => {}
        "http" => bail!("Connection URL must use HTTPS except for loopback addresses"),
        _ => bail!("Connection URL must use HTTP or HTTPS"),
    }
    if !url.username().is_empty() || url.password().is_some() {
        bail!("Connection URL must not contain credentials");
    }
    if url.query().is_some() || url.fragment().is_some() {
        bail!("Connection URL must not contain a query string or fragment");
    }
    if url.host_str().unwrap_or_default().is_empty() {
        bail!("Connection URL has no host");
    }
    Ok(())
}

fn is_loopback(url: &Url) -> bool {
    let Some(host) = url.host_str() else {
        return false;
    };
    if host.eq_ignore_ascii_case("localhost") {
        return true;
    }
    let trimmed = host.trim_start_matches('[').trim_end_matches(']');
    trimmed
        .parse::<std::net::IpAddr>()
        .map(|ip| ip.is_loopback())
        .unwrap_or(false)
}

/// Send one POST request and classify transport failures.
pub(super) async fn send(
    client: &Client,
    url: &Url,
    headers: &[(&'static str, String)],
    body: &Value,
    stream: bool,
    deadline: Instant,
) -> Result<Response> {
    let payload =
        serde_json::to_vec(body).map_err(|_| anyhow!("Cannot serialize the request body"))?;
    let mut builder = client
        .post(url.clone())
        .header(CONTENT_TYPE, "application/json");
    if stream {
        builder = builder.header(ACCEPT, "text/event-stream");
    }
    for (name, value) in headers {
        builder = builder.header(*name, value.as_str());
    }
    let request = builder.body(payload);
    match timeout_at(deadline, request.send()).await {
        Ok(Ok(response)) => Ok(response),
        Ok(Err(err)) => Err(anyhow!("Network error: {}", err.without_url())),
        Err(_) => bail!("Provider request timed out"),
    }
}

/// Map a non-success HTTP status to a classified error without echoing the
/// response body or request headers.
pub(super) fn status_error(status: StatusCode) -> anyhow::Error {
    let code = status.as_u16();
    let message = match code {
        401 => format!("Authentication failed (HTTP {code}); check the API key for this connection"),
        403 => format!(
            "Permission denied (HTTP {code}); the API key cannot access this endpoint or model"
        ),
        404 => format!(
            "Endpoint or model not found (HTTP {code}); check the Base URL, protocol and model ID"
        ),
        429 => format!("Rate limited (HTTP {code}); the provider refused the request due to rate limits"),
        400 | 405 | 415 | 422 => format!(
            "Provider rejected the request (HTTP {code}); the protocol may be incompatible with this endpoint"
        ),
        500..=599 => format!("Provider server error (HTTP {code})"),
        _ => format!("Provider request failed (HTTP {code})"),
    };
    anyhow!(message)
}

/// Read a complete response body with a size cap and per-read timeout.
pub(super) async fn read_bounded(response: &mut Response, deadline: Instant) -> Result<Vec<u8>> {
    let mut body = Vec::new();
    loop {
        let chunk = match timeout_at(deadline, response.chunk()).await {
            Ok(Ok(Some(chunk))) => chunk,
            Ok(Ok(None)) => break,
            Ok(Err(err)) => {
                return Err(anyhow!(
                    "Network error while reading the provider response: {}",
                    err.without_url()
                ))
            }
            Err(_) => bail!("Provider response timed out"),
        };
        if body.len().saturating_add(chunk.len()) > MAX_RESPONSE_BYTES {
            bail!("Provider response exceeded the maximum size");
        }
        body.extend_from_slice(&chunk);
    }
    Ok(body)
}

/// Read a streaming response, dispatching SSE events until `on_event` reports
/// completion, the stream closes, or the deadline expires.
pub(super) async fn read_sse<F>(
    response: &mut Response,
    deadline: Instant,
    mut on_event: F,
) -> Result<()>
where
    F: FnMut(SseEvent) -> Result<bool>,
{
    let mut parser = SseParser::new();
    let mut events = Vec::new();
    let mut total = 0usize;
    let mut saw_bytes = false;
    loop {
        let chunk = match timeout_at(deadline, response.chunk()).await {
            Ok(Ok(Some(chunk))) => chunk,
            Ok(Ok(None)) => {
                parser.finish(&mut events)?;
                for event in events.drain(..) {
                    if on_event(event)? {
                        return Ok(());
                    }
                }
                return Ok(());
            }
            Ok(Err(err)) => {
                return Err(anyhow!(
                    "Provider stream interrupted: {}",
                    err.without_url()
                ))
            }
            Err(_) => {
                if saw_bytes {
                    bail!("Provider stream timed out while waiting for data");
                }
                bail!("Provider request timed out before response data arrived");
            }
        };
        if !chunk.is_empty() {
            saw_bytes = true;
        }
        total = total.saturating_add(chunk.len());
        if total > MAX_RESPONSE_BYTES {
            bail!("Provider response exceeded the maximum size");
        }
        parser.feed(&chunk, &mut events)?;
        for event in events.drain(..) {
            if on_event(event)? {
                return Ok(());
            }
        }
    }
}
