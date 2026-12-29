//! Local connection management endpoints (P0-01).
//!
//! All routes are restricted to loopback browser origins with matching Host
//! and Origin headers and JSON request bodies. Only `/api/connections/test`
//! performs an outbound model request, and only after explicit validation.

use std::time::{Duration, Instant};

use axum::extract::rejection::JsonRejection;
use axum::extract::{Request, State};
use axum::http::{HeaderMap, Method, StatusCode};
use axum::middleware::{self, Next};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use serde::Deserialize;
use serde_json::json;

use super::{ApiError, DesktopState};
use crate::connections::{self, Connection, ConnectionError, SaveConnection, TestConnection};

const PROBE_SYSTEM: &str = "Connectivity test.";
const PROBE_PROMPT: &str = "Reply with the single word OK.";
const PROBE_TIMEOUT: Duration = Duration::from_secs(20);
const MAX_ERROR_CHARS: usize = 500;

/// Routes merged into the desktop router before `with_state`.
pub fn routes() -> Router<DesktopState> {
    Router::new()
        .route(
            "/api/connections",
            get(list_connections).post(save_connection),
        )
        .route("/api/connections/delete", post(delete_connection))
        .route("/api/connections/test", post(test_connection))
        .layer(middleware::from_fn(guard))
}

async fn guard(request: Request, next: Next) -> Response {
    match check_request(request.method(), request.headers()) {
        Ok(()) => next.run(request).await,
        Err(error) => error.into_response(),
    }
}

fn single_header<'a>(headers: &'a HeaderMap, name: &str) -> Result<Option<&'a str>, ApiError> {
    let mut values = headers.get_all(name).iter();
    let first = values.next();
    if values.next().is_some() {
        return Err(ApiError::bad_request(format!("Duplicate {name} header")));
    }
    match first {
        Some(value) => value
            .to_str()
            .map(Some)
            .map_err(|_| ApiError::bad_request(format!("Invalid {name} header"))),
        None => Ok(None),
    }
}

fn forbidden(message: impl Into<String>) -> ApiError {
    ApiError(StatusCode::FORBIDDEN, message.into())
}

fn validate_origin(raw: &str, host: &str, host_port: u16) -> Result<(), ApiError> {
    let separator = raw
        .find("://")
        .ok_or_else(|| forbidden("Invalid Origin header"))?;
    if !raw[..separator].eq_ignore_ascii_case("http") {
        return Err(forbidden("Origin must use http://"));
    }
    let rest = &raw[separator + 3..];
    if rest.is_empty() || rest.bytes().any(|byte| matches!(byte, b'/' | b'?' | b'#')) {
        return Err(forbidden("Invalid Origin header"));
    }
    let (origin_host, origin_port) =
        connections::parse_loopback_authority(rest).map_err(forbidden)?;
    let origin_port = origin_port.unwrap_or(80);
    if origin_host != host || origin_port != host_port {
        return Err(forbidden("Origin does not match this page"));
    }
    Ok(())
}

fn validate_content_type(headers: &HeaderMap) -> Result<(), ApiError> {
    let Some(raw) = single_header(headers, "content-type")? else {
        return Err(ApiError(
            StatusCode::UNSUPPORTED_MEDIA_TYPE,
            "Content-Type must be application/json".into(),
        ));
    };
    let media = raw.split(';').next().unwrap_or("").trim();
    if !media.eq_ignore_ascii_case("application/json") {
        return Err(ApiError(
            StatusCode::UNSUPPORTED_MEDIA_TYPE,
            "Content-Type must be application/json".into(),
        ));
    }
    Ok(())
}

fn check_request(method: &Method, headers: &HeaderMap) -> Result<(), ApiError> {
    let host_raw = single_header(headers, "host")?
        .ok_or_else(|| ApiError::bad_request("Missing Host header"))?;
    let (host, port) = connections::parse_loopback_authority(host_raw)
        .map_err(|message| forbidden(format!("Invalid Host header: {message}")))?;
    let host_port = port.unwrap_or(80);

    let is_read = matches!(method.as_str(), "GET" | "HEAD");
    if let Some(origin) = single_header(headers, "origin")? {
        validate_origin(origin, &host, host_port)?;
    } else if !is_read {
        return Err(forbidden("Origin header is required"));
    }
    if let Some(site) = single_header(headers, "sec-fetch-site")? {
        if site.trim().eq_ignore_ascii_case("cross-site") {
            return Err(forbidden("Cross-site requests are not allowed"));
        }
    }
    if !is_read {
        validate_content_type(headers)?;
    }
    Ok(())
}

fn map_connection_error(error: ConnectionError) -> ApiError {
    match error {
        ConnectionError::Invalid(message) => ApiError::bad_request(message),
        ConnectionError::NotFound(message) => ApiError::not_found(message),
        ConnectionError::Conflict(message) => ApiError::conflict(message),
        ConnectionError::Credential(message) => ApiError::bad_request(message),
        ConnectionError::Internal(message) => {
            eprintln!("navo: connection storage error: {message}");
            ApiError::internal("Connection storage operation failed.")
        }
    }
}

fn parse_json<T>(payload: Result<Json<T>, JsonRejection>) -> Result<T, ApiError> {
    payload
        .map(|Json(value)| value)
        .map_err(|_| ApiError::bad_request("Invalid JSON request body"))
}

fn sanitize_error(raw: &str, key: Option<&str>) -> String {
    let mut text = raw.to_owned();
    if let Some(key) = key.filter(|key| !key.is_empty()) {
        if text.contains(key) {
            text = text.replace(key, "[redacted]");
        }
    }
    let cleaned: String = text
        .chars()
        .map(|character| {
            if character.is_control() {
                ' '
            } else {
                character
            }
        })
        .collect();
    let trimmed = cleaned.trim();
    if trimmed.is_empty() {
        return "Connection test failed".into();
    }
    trimmed.chars().take(MAX_ERROR_CHARS).collect()
}

fn default_enabled() -> bool {
    true
}

#[derive(Debug, Deserialize)]
struct SaveBody {
    #[serde(default)]
    id: Option<String>,
    #[serde(default)]
    revision: Option<u64>,
    #[serde(default)]
    name: String,
    base_url: String,
    protocol: String,
    auth_mode: String,
    #[serde(default)]
    api_key: Option<String>,
    #[serde(default = "default_enabled")]
    enabled: bool,
    #[serde(default)]
    stream: bool,
}

impl SaveBody {
    fn into_input(self) -> SaveConnection {
        SaveConnection {
            id: self.id,
            revision: self.revision,
            name: self.name,
            base_url: self.base_url,
            protocol: self.protocol,
            auth_mode: self.auth_mode,
            api_key: self.api_key,
            enabled: self.enabled,
            stream: self.stream,
        }
    }
}

#[derive(Debug, Deserialize)]
struct DeleteBody {
    id: String,
    revision: u64,
}

#[derive(Debug, Deserialize)]
struct TestBody {
    #[serde(default)]
    id: Option<String>,
    #[serde(default)]
    revision: Option<u64>,
    #[serde(default)]
    name: String,
    base_url: String,
    protocol: String,
    auth_mode: String,
    #[serde(default)]
    api_key: Option<String>,
    #[serde(default = "default_enabled")]
    enabled: bool,
    #[serde(default)]
    stream: bool,
    model: String,
}

async fn list_connections(
    State(state): State<DesktopState>,
) -> Result<Json<Vec<Connection>>, ApiError> {
    connections::list(&state.data_dir)
        .map(Json)
        .map_err(|error| {
            eprintln!("navo: connection storage error: {error}");
            ApiError::internal("Connection storage operation failed.")
        })
}

async fn save_connection(
    State(state): State<DesktopState>,
    payload: Result<Json<SaveBody>, JsonRejection>,
) -> Result<Json<Connection>, ApiError> {
    let body = parse_json(payload)?;
    connections::save(&state.data_dir, body.into_input())
        .map(Json)
        .map_err(map_connection_error)
}

async fn delete_connection(
    State(state): State<DesktopState>,
    payload: Result<Json<DeleteBody>, JsonRejection>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let body = parse_json(payload)?;
    connections::delete(&state.data_dir, &body.id, body.revision).map_err(map_connection_error)?;
    Ok(Json(json!({ "ok": true })))
}

async fn test_connection(
    State(state): State<DesktopState>,
    payload: Result<Json<TestBody>, JsonRejection>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let body = parse_json(payload)?;
    let input = TestConnection {
        fields: SaveConnection {
            id: body.id,
            revision: body.revision,
            name: body.name,
            base_url: body.base_url,
            protocol: body.protocol,
            auth_mode: body.auth_mode,
            api_key: body.api_key,
            enabled: body.enabled,
            stream: body.stream,
        },
        model: body.model,
    };
    let call = connections::prepare_test(&state.data_dir, input).map_err(map_connection_error)?;
    let started = Instant::now();
    let result = crate::providers::request(
        &call.connection,
        call.key.as_deref(),
        &call.model,
        PROBE_SYSTEM,
        PROBE_PROMPT,
        PROBE_TIMEOUT,
    )
    .await;
    let elapsed_ms = started.elapsed().as_millis().min(u64::MAX as u128) as u64;
    match result {
        Ok(_) => Ok(Json(json!({
            "ok": true,
            "endpoint": call.connection.endpoint,
            "elapsed_ms": elapsed_ms,
            "model": call.model,
            "protocol": call.connection.protocol,
        }))),
        Err(error) => Err(ApiError(
            StatusCode::BAD_GATEWAY,
            sanitize_error(&error.to_string(), call.key.as_deref()),
        )),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::body::Body;

    fn request(method: Method, headers: &[(&str, &str)]) -> Request {
        let mut builder = Request::builder().method(method).uri("/api/connections");
        for (name, value) in headers {
            builder = builder.header(*name, *value);
        }
        builder.body(Body::empty()).unwrap()
    }

    fn status(err: ApiError) -> StatusCode {
        err.into_response().status()
    }

    #[test]
    fn accepts_same_origin_json_requests() {
        let get = request(Method::GET, &[("host", "127.0.0.1:8080")]);
        assert!(check_request(get.method(), get.headers()).is_ok());

        let post = request(
            Method::POST,
            &[
                ("host", "127.0.0.1:8080"),
                ("origin", "http://127.0.0.1:8080"),
                ("content-type", "application/json; charset=utf-8"),
            ],
        );
        assert!(check_request(post.method(), post.headers()).is_ok());
    }

    #[test]
    fn rejects_non_loopback_or_mismatched_hosts_and_origins() {
        let dns_rebinding = request(Method::GET, &[("host", "evil.example:8080")]);
        assert_eq!(
            status(check_request(dns_rebinding.method(), dns_rebinding.headers()).unwrap_err()),
            StatusCode::FORBIDDEN
        );

        let missing_host = request(Method::GET, &[]);
        assert_eq!(
            status(check_request(missing_host.method(), missing_host.headers()).unwrap_err()),
            StatusCode::BAD_REQUEST
        );

        let missing_origin = request(
            Method::POST,
            &[
                ("host", "127.0.0.1:8080"),
                ("content-type", "application/json"),
            ],
        );
        assert_eq!(
            status(check_request(missing_origin.method(), missing_origin.headers()).unwrap_err()),
            StatusCode::FORBIDDEN
        );

        for origin in [
            "http://evil.example:8080",
            "http://127.0.0.1:9999",
            "https://127.0.0.1:8080",
            "null",
        ] {
            let post = request(
                Method::POST,
                &[
                    ("host", "127.0.0.1:8080"),
                    ("origin", origin),
                    ("content-type", "application/json"),
                ],
            );
            assert_eq!(
                status(check_request(post.method(), post.headers()).unwrap_err()),
                StatusCode::FORBIDDEN,
                "origin {origin}"
            );
        }

        let cross_site = request(
            Method::GET,
            &[("host", "127.0.0.1:8080"), ("sec-fetch-site", "cross-site")],
        );
        assert_eq!(
            status(check_request(cross_site.method(), cross_site.headers()).unwrap_err()),
            StatusCode::FORBIDDEN
        );
    }

    #[test]
    fn post_requests_must_use_application_json() {
        for content_type in ["", "text/plain", "application/x-www-form-urlencoded"] {
            let headers = [
                ("host", "127.0.0.1:8080"),
                ("origin", "http://127.0.0.1:8080"),
            ];
            let mut all: Vec<(&str, &str)> = headers.to_vec();
            if !content_type.is_empty() {
                all.push(("content-type", content_type));
            }
            let post = request(Method::POST, &all);
            assert_eq!(
                status(check_request(post.method(), post.headers()).unwrap_err()),
                StatusCode::UNSUPPORTED_MEDIA_TYPE,
                "content type {content_type:?}"
            );
        }
    }

    #[test]
    fn sanitizes_provider_errors_and_redacts_the_key() {
        let message = sanitize_error(
            "request failed\ntoken test-secret-value rejected",
            Some("test-secret-value"),
        );
        assert!(!message.contains("test-secret-value"));
        assert!(!message.contains('\n'));
        assert!(message.contains("[redacted]"));
    }
}
