//! Local connection management endpoints (P0-01).
//!
//! All routes are restricted to loopback browser origins with matching Host
//! and Origin headers and JSON request bodies. Only `/api/connections/test`
//! performs an outbound model request and `/api/connections/models` lists model
//! metadata, both only after explicit validation.

use std::path::Path;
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
use crate::connections::{
    self, Connection, ConnectionError, SaveConnection, TestCall, TestConnection,
};
use crate::providers::ModelsError;

const PROBE_SYSTEM: &str = "Connectivity test.";
const PROBE_PROMPT: &str = "Reply with the single word OK.";
const PROBE_TIMEOUT: Duration = Duration::from_secs(20);
/// Placeholder model accepted by `prepare_test` for model listing. It is never
/// sent anywhere; `providers::list_models` only issues metadata GET requests.
const MODELS_SENTINEL_MODEL: &str = "navo-models";
const MODELS_TIMEOUT: Duration = Duration::from_secs(20);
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
        .route("/api/connections/models", post(list_models))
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

/// Request body for model listing: either `{id, revision}` referencing a saved
/// connection, or flat draft fields like `/api/connections/test` without
/// `model`. `name` is optional for drafts.
#[derive(Debug, Deserialize)]
struct ModelsBody {
    #[serde(default)]
    id: Option<String>,
    #[serde(default)]
    revision: Option<u64>,
    #[serde(default)]
    name: Option<String>,
    #[serde(default)]
    base_url: Option<String>,
    #[serde(default)]
    protocol: Option<String>,
    #[serde(default)]
    auth_mode: Option<String>,
    #[serde(default)]
    api_key: Option<String>,
    #[serde(default)]
    enabled: Option<bool>,
    #[serde(default)]
    stream: Option<bool>,
}

impl ModelsBody {
    /// A body carrying any flat connection field is treated as a draft; a body
    /// with only `id` and/or `revision` references a saved connection.
    fn is_draft(&self) -> bool {
        self.name.is_some()
            || self.base_url.is_some()
            || self.protocol.is_some()
            || self.auth_mode.is_some()
            || self.api_key.is_some()
            || self.enabled.is_some()
            || self.stream.is_some()
    }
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

fn map_connection_lookup_error(error: anyhow::Error) -> ApiError {
    match error.downcast_ref::<ConnectionError>() {
        Some(ConnectionError::Invalid(message)) => ApiError::bad_request(message.clone()),
        Some(ConnectionError::NotFound(message)) => ApiError::not_found(message.clone()),
        Some(ConnectionError::Conflict(message)) => ApiError::conflict(message.clone()),
        Some(ConnectionError::Credential(message)) => ApiError::bad_request(message.clone()),
        Some(ConnectionError::Internal(message)) => {
            eprintln!("navo: connection storage error: {message}");
            ApiError::internal("Connection storage operation failed.")
        }
        None => {
            eprintln!("navo: connection lookup failed: {error}");
            ApiError::internal("Connection storage operation failed.")
        }
    }
}

/// Resolve a saved reference or draft into the validated connection and key
/// used for model listing. Saved references must match their pinned revision
/// and enabled state; draft edits must not reuse credentials across revisions.
fn resolve_models_call(data_dir: &Path, body: ModelsBody) -> Result<TestCall, ApiError> {
    if !body.is_draft() {
        let id = body
            .id
            .ok_or_else(|| ApiError::bad_request("id and revision are required"))?;
        let revision = body
            .revision
            .ok_or_else(|| ApiError::bad_request("id and revision are required"))?;
        let saved = connections::get(data_dir, &id).map_err(map_connection_lookup_error)?;
        if saved.revision != revision {
            return Err(ApiError::conflict(
                "Connection changed. Reload before listing models.",
            ));
        }
        if !saved.enabled {
            return Err(ApiError::bad_request("Connection is disabled"));
        }
        let input = TestConnection {
            fields: SaveConnection {
                id: Some(saved.id.clone()),
                revision: Some(saved.revision),
                name: saved.name.clone(),
                base_url: saved.base_url.clone(),
                protocol: saved.protocol.clone(),
                auth_mode: saved.auth_mode.clone(),
                api_key: None,
                enabled: saved.enabled,
                stream: saved.stream,
            },
            model: MODELS_SENTINEL_MODEL.to_owned(),
        };
        let call = connections::prepare_test(data_dir, input).map_err(map_connection_error)?;
        if call.connection.revision != revision {
            return Err(ApiError::conflict(
                "Connection changed. Reload before listing models.",
            ));
        }
        return Ok(call);
    }

    let base_url = body
        .base_url
        .ok_or_else(|| ApiError::bad_request("base_url is required"))?;
    let protocol = body
        .protocol
        .ok_or_else(|| ApiError::bad_request("protocol is required"))?;
    let auth_mode = body
        .auth_mode
        .ok_or_else(|| ApiError::bad_request("auth_mode is required"))?;
    let enabled = body.enabled.unwrap_or(true);
    if !enabled {
        return Err(ApiError::bad_request("Connection is disabled"));
    }
    if let Some(id) = body.id.as_deref() {
        match connections::get(data_dir, id) {
            Ok(saved) => {
                if body.revision != Some(saved.revision) {
                    return Err(ApiError::conflict(
                        "Connection changed. Reload before listing models.",
                    ));
                }
                if !saved.enabled {
                    return Err(ApiError::bad_request("Connection is disabled"));
                }
            }
            Err(error)
                if matches!(
                    error.downcast_ref::<ConnectionError>(),
                    Some(ConnectionError::NotFound(_))
                ) => {}
            Err(error) => return Err(map_connection_lookup_error(error)),
        }
    }
    let pinned_revision = body.revision;
    let input = TestConnection {
        fields: SaveConnection {
            id: body.id,
            revision: body.revision,
            name: body.name.unwrap_or_default(),
            base_url,
            protocol,
            auth_mode,
            api_key: body.api_key,
            enabled,
            stream: body.stream.unwrap_or(false),
        },
        model: MODELS_SENTINEL_MODEL.to_owned(),
    };
    let call = connections::prepare_test(data_dir, input).map_err(map_connection_error)?;
    if let Some(revision) = pinned_revision {
        if call.connection.revision != revision {
            return Err(ApiError::conflict(
                "Connection changed. Reload before listing models.",
            ));
        }
    }
    Ok(call)
}

fn models_error_status(error: &ModelsError) -> StatusCode {
    if error.is_timeout() {
        return StatusCode::GATEWAY_TIMEOUT;
    }
    match error.upstream_status() {
        Some(401) => StatusCode::UNAUTHORIZED,
        Some(403) => StatusCode::FORBIDDEN,
        Some(404) => StatusCode::NOT_FOUND,
        Some(408) => StatusCode::GATEWAY_TIMEOUT,
        Some(429) => StatusCode::TOO_MANY_REQUESTS,
        Some(504) => StatusCode::GATEWAY_TIMEOUT,
        _ => StatusCode::BAD_GATEWAY,
    }
}

fn map_models_error(error: ModelsError, key: Option<&str>) -> ApiError {
    let status = models_error_status(&error);
    ApiError(status, sanitize_error(error.message(), key))
}

async fn list_models(
    State(state): State<DesktopState>,
    payload: Result<Json<ModelsBody>, JsonRejection>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let body = parse_json(payload)?;
    let call = resolve_models_call(&state.data_dir, body)?;
    let models =
        crate::providers::list_models(&call.connection, call.key.as_deref(), MODELS_TIMEOUT)
            .await
            .map_err(|error| map_models_error(error, call.key.as_deref()))?;
    Ok(Json(json!({ "models": models })))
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

    fn draft_body(base_url: &str, protocol: &str, auth_mode: &str) -> ModelsBody {
        ModelsBody {
            id: None,
            revision: None,
            name: None,
            base_url: Some(base_url.into()),
            protocol: Some(protocol.into()),
            auth_mode: Some(auth_mode.into()),
            api_key: None,
            enabled: None,
            stream: None,
        }
    }

    fn saved_body(id: &str, revision: u64) -> ModelsBody {
        ModelsBody {
            id: Some(id.into()),
            revision: Some(revision),
            name: None,
            base_url: None,
            protocol: None,
            auth_mode: None,
            api_key: None,
            enabled: None,
            stream: None,
        }
    }

    fn save_local(dir: &Path, enabled: bool) -> Connection {
        connections::save(
            dir,
            SaveConnection {
                id: None,
                revision: None,
                name: "Local gateway".into(),
                base_url: "http://127.0.0.1:11434".into(),
                protocol: "openai_chat".into(),
                auth_mode: "none".into(),
                api_key: None,
                enabled,
                stream: false,
            },
        )
        .unwrap()
    }

    #[test]
    fn resolves_saved_and_draft_model_listing_calls() {
        let folder = tempfile::tempdir().unwrap();
        let saved = save_local(folder.path(), true);
        let call =
            resolve_models_call(folder.path(), saved_body(&saved.id, saved.revision)).unwrap();
        assert_eq!(call.model, MODELS_SENTINEL_MODEL);
        assert_eq!(call.connection.endpoint, saved.endpoint);
        assert!(call.key.is_none());

        let draft = draft_body("http://127.0.0.1:11434/v1", "openai_chat", "none");
        let call = resolve_models_call(folder.path(), draft).unwrap();
        assert_eq!(
            call.connection.endpoint,
            "http://127.0.0.1:11434/v1/chat/completions"
        );
        assert_eq!(call.model, MODELS_SENTINEL_MODEL);
        assert!(call.connection.name.is_empty());

        // Editing a saved connection as a draft requires its pinned revision.
        let mut edit = draft_body("http://127.0.0.1:11434", "openai_chat", "none");
        edit.id = Some(saved.id.clone());
        edit.revision = Some(saved.revision);
        let call = resolve_models_call(folder.path(), edit).unwrap();
        assert_eq!(call.connection.id, saved.id);
    }

    #[test]
    fn rejects_stale_disabled_and_invalid_model_listing_requests() {
        let folder = tempfile::tempdir().unwrap();
        let saved = save_local(folder.path(), true);

        let stale = resolve_models_call(folder.path(), saved_body(&saved.id, saved.revision + 1))
            .err()
            .expect("stale revision should be rejected");
        assert_eq!(status(stale), StatusCode::CONFLICT);

        let missing = resolve_models_call(folder.path(), saved_body("missing", 1))
            .err()
            .expect("missing connection should be rejected");
        assert_eq!(status(missing), StatusCode::NOT_FOUND);

        let empty = resolve_models_call(
            folder.path(),
            ModelsBody {
                id: None,
                revision: None,
                name: None,
                base_url: None,
                protocol: None,
                auth_mode: None,
                api_key: None,
                enabled: None,
                stream: None,
            },
        )
        .err()
        .expect("empty request should be rejected");
        assert_eq!(status(empty), StatusCode::BAD_REQUEST);

        let mut missing_field = draft_body("http://127.0.0.1:11434", "openai_chat", "none");
        missing_field.protocol = None;
        let missing_field = resolve_models_call(folder.path(), missing_field)
            .err()
            .expect("missing protocol should be rejected");
        assert_eq!(status(missing_field), StatusCode::BAD_REQUEST);

        let key_required = resolve_models_call(
            folder.path(),
            draft_body("http://127.0.0.1:11434", "openai_chat", "bearer"),
        )
        .err()
        .expect("missing API key should be rejected");
        assert_eq!(status(key_required), StatusCode::BAD_REQUEST);

        let mut disabled_draft = draft_body("http://127.0.0.1:11434", "openai_chat", "none");
        disabled_draft.enabled = Some(false);
        let disabled_draft = resolve_models_call(folder.path(), disabled_draft)
            .err()
            .expect("disabled draft should be rejected");
        assert_eq!(status(disabled_draft), StatusCode::BAD_REQUEST);

        let mut stale_edit = draft_body("http://127.0.0.1:11434", "openai_chat", "none");
        stale_edit.id = Some(saved.id.clone());
        stale_edit.revision = Some(saved.revision + 1);
        let stale_edit = resolve_models_call(folder.path(), stale_edit)
            .err()
            .expect("stale edit should be rejected");
        assert_eq!(status(stale_edit), StatusCode::CONFLICT);

        let mut unversioned_edit = draft_body("http://127.0.0.1:11434", "openai_chat", "none");
        unversioned_edit.id = Some(saved.id.clone());
        let unversioned_edit = resolve_models_call(folder.path(), unversioned_edit)
            .err()
            .expect("unversioned edit should be rejected");
        assert_eq!(status(unversioned_edit), StatusCode::CONFLICT);

        let disabled = connections::save(
            folder.path(),
            SaveConnection {
                id: Some(saved.id.clone()),
                revision: Some(saved.revision),
                name: "Local gateway".into(),
                base_url: "http://127.0.0.1:11434".into(),
                protocol: "openai_chat".into(),
                auth_mode: "none".into(),
                api_key: None,
                enabled: false,
                stream: false,
            },
        )
        .unwrap();
        let disabled_saved =
            resolve_models_call(folder.path(), saved_body(&disabled.id, disabled.revision))
                .err()
                .expect("disabled saved connection should be rejected");
        assert_eq!(status(disabled_saved), StatusCode::BAD_REQUEST);

        let mut disabled_edit = draft_body("http://127.0.0.1:11434", "openai_chat", "none");
        disabled_edit.id = Some(disabled.id.clone());
        disabled_edit.revision = Some(disabled.revision);
        let disabled_edit = resolve_models_call(folder.path(), disabled_edit)
            .err()
            .expect("disabled edit should be rejected");
        assert_eq!(status(disabled_edit), StatusCode::BAD_REQUEST);
    }

    #[test]
    fn maps_model_listing_errors_to_expected_statuses_and_sanitizes_messages() {
        for (upstream, expected) in [
            (401, StatusCode::UNAUTHORIZED),
            (403, StatusCode::FORBIDDEN),
            (404, StatusCode::NOT_FOUND),
            (408, StatusCode::GATEWAY_TIMEOUT),
            (429, StatusCode::TOO_MANY_REQUESTS),
            (504, StatusCode::GATEWAY_TIMEOUT),
            (400, StatusCode::BAD_GATEWAY),
            (500, StatusCode::BAD_GATEWAY),
        ] {
            let error = ModelsError::upstream(upstream, format!("provider error {upstream}"));
            assert_eq!(
                status(map_models_error(error, None)),
                expected,
                "upstream {upstream}"
            );
        }
        let timeout = ModelsError::timed_out("Provider request timed out");
        assert_eq!(
            status(map_models_error(timeout, None)),
            StatusCode::GATEWAY_TIMEOUT
        );
        let bad = ModelsError::bad_gateway("Provider returned an invalid JSON response");
        assert_eq!(status(map_models_error(bad, None)), StatusCode::BAD_GATEWAY);
        let leaked = ModelsError::upstream(401, "bad key secret-value");
        let api = map_models_error(leaked, Some("secret-value"));
        assert_eq!(api.0, StatusCode::UNAUTHORIZED);
        assert!(!api.1.contains("secret-value"));
    }
}
