//! Local pre-commit acceptance checks for changes already present in a project.
//!
//! This entry point never creates a session, calls a model, edits the project
//! or commits anything. A preview pins the project snapshot in memory; a
//! confirmed request runs once through its project lane on an independent
//! temporary copy and persists only privacy-minimal report metadata.

mod commit_match;
mod execution;
mod preview_diff;
mod replay;

use std::collections::{HashMap, HashSet};
use std::path::{Component, Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

use axum::extract::{Path as AxumPath, Query, Request, State};
use axum::http::{HeaderMap, Method, StatusCode};
use axum::middleware::{self, Next};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use serde::{Deserialize, Serialize};
use tokio::sync::{watch, Semaphore};

use super::local_reports::{self, ReplayCondition, ReportView, StoredReport};
use super::{resolve_project, ApiError, DesktopState};
use crate::delivery::local_check::{self, LocalResult, Selection};
use crate::delivery::targets;
use crate::workspace::local_snapshot::{
    self, PreviewDiffCache, SnapshotInfo, SnapshotSource, SourceComparison,
};
use replay::{ReplayBinding, ReplayDifference, ReplayPreview};

/// Shared timeout for preparing one independent copy and running the checks.
pub(super) const LOCAL_CHECK_TIMEOUT: Duration = Duration::from_secs(300);
const PREVIEW_TTL_MS: u64 = 30 * 60 * 1000;
const MAX_PREVIEWS: usize = 64;
const MAX_PREVIEW_ID_CHARS: usize = 128;
const MAX_IDEMPOTENCY_KEY_CHARS: usize = 200;
const MAX_SUGGESTED_TARGETS: usize = 8;
const MAX_TEST_FILE_BYTES: u64 = 512 * 1024;
/// Maximum stored staged path summaries used for commit diff reporting.
const MAX_VERIFIED_CHANGES: usize = 4096;

#[derive(Clone)]
enum TokenReplay {
    Valid(Box<ReplayBinding>),
    Invalid { parent_report_id: String },
}

#[derive(Clone)]
struct PreviewToken {
    project_id: String,
    source: SnapshotSource,
    snapshot: SnapshotInfo,
    diff_cache: PreviewDiffCache,
    replay: Option<TokenReplay>,
    created_at_ms: u64,
}

#[derive(Clone)]
struct ReplayRequest {
    parent_report_id: String,
    parent_source: SnapshotSource,
    condition: Option<ReplayCondition>,
    replay_error: Option<String>,
}

struct IdempotencyEntry {
    run_id: String,
    request_hash: String,
}

struct RunControl {
    cancel: watch::Sender<bool>,
    done: watch::Sender<bool>,
    done_rx: watch::Receiver<bool>,
}

struct Inner {
    reports: HashMap<String, StoredReport>,
    previews: HashMap<String, PreviewToken>,
    idempotency: HashMap<String, IdempotencyEntry>,
    runs: HashMap<String, RunControl>,
    lanes: HashMap<String, Arc<Semaphore>>,
}

/// In-memory previews, idempotency index, project lanes and persisted reports.
pub(crate) struct LocalChecks {
    data_dir: PathBuf,
    inner: Mutex<Inner>,
}

impl LocalChecks {
    /// Reconcile persisted reports and interrupted scratch ownership at startup.
    pub(crate) fn load(data_dir: PathBuf) -> Arc<Self> {
        let reports = local_reports::reconcile_startup(&data_dir);
        let mut report_map = HashMap::new();
        let mut idempotency = HashMap::new();
        for report in reports {
            if !report.idempotency_hash.is_empty() {
                idempotency
                    .entry(idempotency_key(
                        &report.project_id,
                        &report.idempotency_hash,
                    ))
                    .or_insert_with(|| IdempotencyEntry {
                        run_id: report.run_id.clone(),
                        request_hash: report.request_hash.clone(),
                    });
            }
            report_map.insert(report.run_id.clone(), report);
        }
        Arc::new(Self {
            data_dir,
            inner: Mutex::new(Inner {
                reports: report_map,
                previews: HashMap::new(),
                idempotency,
                runs: HashMap::new(),
                lanes: HashMap::new(),
            }),
        })
    }

    fn lock(&self) -> MutexGuard<'_, Inner> {
        self.inner.lock().unwrap_or_else(|error| error.into_inner())
    }

    fn persist(&self, report: &StoredReport) {
        if let Err(error) = local_reports::persist_report(&self.data_dir, report) {
            eprintln!("navo: cannot persist local check report: {error:#}");
        }
    }

    fn set_status(&self, run_id: &str, status: &str) -> Option<StoredReport> {
        let updated = {
            let mut inner = self.lock();
            let report = inner.reports.get_mut(run_id)?;
            report.status = status.to_owned();
            report.updated_at_ms = local_reports::now_ms();
            report.clone()
        };
        self.persist(&updated);
        Some(updated)
    }

    /// Store the final state, release the task control and wake cancellation waiters.
    fn finish_run(
        &self,
        run_id: &str,
        status: &str,
        result: Option<LocalResult>,
        error: Option<String>,
        cleanup_error: Option<String>,
        peak_bytes: u64,
    ) -> Option<StoredReport> {
        self.finish_run_replay(
            run_id,
            status,
            result,
            error,
            cleanup_error,
            peak_bytes,
            None,
            None,
        )
    }

    /// Store the final state together with an optional captured replay
    /// condition or replay capture error.
    #[allow(clippy::too_many_arguments)]
    fn finish_run_replay(
        &self,
        run_id: &str,
        status: &str,
        result: Option<LocalResult>,
        error: Option<String>,
        cleanup_error: Option<String>,
        peak_bytes: u64,
        replay: Option<ReplayCondition>,
        replay_error: Option<String>,
    ) -> Option<StoredReport> {
        let (updated, control) = {
            let mut inner = self.lock();
            let control = inner.runs.remove(run_id);
            let updated = inner.reports.get_mut(run_id).map(|report| {
                report.status = status.to_owned();
                report.result = result;
                report.error = error;
                report.cleanup_error = cleanup_error;
                report.peak_bytes = peak_bytes;
                report.replay = replay;
                report.replay_error = replay_error;
                report.updated_at_ms = local_reports::now_ms();
                report.clone()
            });
            (updated, control)
        };
        if let Some(report) = &updated {
            self.persist(report);
        }
        if let Some(control) = control {
            control.done.send_replace(true);
        }
        updated
    }

    fn lane(&self, project_id: &str) -> Arc<Semaphore> {
        self.lock()
            .lanes
            .entry(project_id.to_owned())
            .or_insert_with(|| Arc::new(Semaphore::new(1)))
            .clone()
    }
}

/// Opaque project identity used in reports and idempotency keys.
fn project_identity(project: &Path) -> String {
    let stable = crate::workspace::stable_project_identity(project);
    let mut text = stable.display().to_string();
    if cfg!(windows) {
        text = text.to_lowercase();
    }
    crate::workspace::sha256_hex(text.as_bytes())
}

fn append_field(buffer: &mut Vec<u8>, bytes: &[u8]) {
    buffer.extend_from_slice(&(bytes.len() as u64).to_be_bytes());
    buffer.extend_from_slice(bytes);
}

/// Hash every pinned snapshot field, including staged and partial paths.
fn snapshot_identity_hash(snapshot: &SnapshotInfo) -> String {
    let mut data = Vec::new();
    append_field(&mut data, snapshot.head.as_bytes());
    append_field(&mut data, snapshot.fingerprint.as_bytes());
    for list in [
        &snapshot.staged,
        &snapshot.unstaged,
        &snapshot.untracked,
        &snapshot.partial,
        &snapshot.changed,
        &snapshot.tests,
        &snapshot.modules,
        &snapshot.blocked,
    ] {
        data.extend_from_slice(&(list.len() as u64).to_be_bytes());
        for item in list {
            append_field(&mut data, item.as_bytes());
        }
    }
    data.extend_from_slice(&snapshot.estimated_bytes.to_be_bytes());
    crate::workspace::sha256_hex(&data)
}

fn same_snapshot(left: &SnapshotInfo, right: &SnapshotInfo) -> bool {
    left.head == right.head
        && left.fingerprint == right.fingerprint
        && left.staged == right.staged
        && left.unstaged == right.unstaged
        && left.untracked == right.untracked
        && left.partial == right.partial
        && left.changed == right.changed
        && left.tests == right.tests
        && left.modules == right.modules
        && left.blocked == right.blocked
        && left.estimated_bytes == right.estimated_bytes
}

fn idempotency_key(project_id: &str, key_hash: &str) -> String {
    format!("{project_id}:{key_hash}")
}

fn request_hash(
    project_id: &str,
    preview_id: &str,
    source: SnapshotSource,
    selection: &Selection,
    replay_from: Option<&str>,
) -> String {
    let mut data = Vec::new();
    append_field(&mut data, project_id.as_bytes());
    append_field(&mut data, preview_id.as_bytes());
    let source = match source {
        SnapshotSource::Worktree => "worktree",
        SnapshotSource::Index => "index",
    };
    append_field(&mut data, source.as_bytes());
    append_field(&mut data, replay_from.unwrap_or("").as_bytes());
    let selection = serde_json::to_vec(selection).unwrap_or_default();
    append_field(&mut data, &selection);
    crate::workspace::sha256_hex(&data)
}

fn prune_previews(inner: &mut Inner) {
    let now = local_reports::now_ms();
    inner
        .previews
        .retain(|_, token| now.saturating_sub(token.created_at_ms) <= PREVIEW_TTL_MS);
    if inner.previews.len() >= MAX_PREVIEWS {
        let mut entries: Vec<(String, u64)> = inner
            .previews
            .iter()
            .map(|(id, token)| (id.clone(), token.created_at_ms))
            .collect();
        entries.sort_by_key(|(_, created)| *created);
        let remove = inner
            .previews
            .len()
            .saturating_add(1)
            .saturating_sub(MAX_PREVIEWS);
        for (id, _) in entries.into_iter().take(remove) {
            inner.previews.remove(&id);
        }
    }
}

/// Resolve the pinned diff cache for a live preview token.
pub(super) fn preview_diff_cache_for(
    local: &LocalChecks,
    project_id: &str,
    preview_id: &str,
) -> Result<PreviewDiffCache, ApiError> {
    validate_preview_id(preview_id)?;
    let mut inner = local.lock();
    match inner.previews.get(preview_id).cloned() {
        Some(token) => {
            if local_reports::now_ms().saturating_sub(token.created_at_ms) > PREVIEW_TTL_MS {
                inner.previews.remove(preview_id);
                return Err(ApiError::conflict(
                    "Preview expired. Preview again before viewing differences.",
                ));
            }
            if token.project_id != project_id {
                return Err(ApiError::conflict(
                    "Preview does not belong to this project.",
                ));
            }
            Ok(token.diff_cache)
        }
        None => Err(ApiError::conflict(
            "Preview is missing or expired. Preview again before viewing differences.",
        )),
    }
}

fn validate_preview_id(id: &str) -> Result<(), ApiError> {
    if id.is_empty()
        || id.len() > MAX_PREVIEW_ID_CHARS
        || !id
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-' || byte == b'_')
    {
        return Err(ApiError::bad_request("Invalid preview_id"));
    }
    Ok(())
}

fn validate_idempotency_key(key: &str) -> Result<(), ApiError> {
    if key.trim().is_empty()
        || key.chars().count() > MAX_IDEMPOTENCY_KEY_CHARS
        || key.chars().any(char::is_control)
    {
        return Err(ApiError::bad_request(
            "idempotency_key must be a non-empty visible string of at most 200 characters",
        ));
    }
    Ok(())
}

fn inspect_api_error(project: &Path, error: &anyhow::Error) -> ApiError {
    eprintln!("navo: local check snapshot inspection failed: {error:#}");
    let temp = std::env::temp_dir();
    let message = sanitize_message(&format!("{error:#}"), &[project, temp.as_path()], 400);
    ApiError::bad_request(format!("Cannot inspect local changes: {message}"))
}

/// Remove known paths and recognizable absolute drive paths from messages.
pub(super) fn sanitize_message(raw: &str, roots: &[&Path], max_chars: usize) -> String {
    let mut text = raw.to_owned();
    let mut replacements: Vec<String> = Vec::new();
    for root in roots {
        let mut candidates = vec![root.to_path_buf()];
        if let Ok(canonical) = std::fs::canonicalize(root) {
            candidates.push(canonical);
        }
        for candidate in candidates {
            let display = candidate.display().to_string();
            if display.len() > 3 {
                replacements.push(display.clone());
                replacements.push(display.replace('\\', "/"));
                replacements.push(display.replace('/', "\\"));
            }
        }
    }
    replacements.sort_by(|left, right| right.len().cmp(&left.len()));
    replacements.dedup();
    for replacement in replacements {
        text = text.replace(&replacement, "[path]");
    }
    let text = redact_absolute_paths(&text);
    let cleaned: String = text
        .chars()
        .map(|character| {
            if character.is_control() && !matches!(character, '\n' | '\t') {
                ' '
            } else {
                character
            }
        })
        .collect();
    cleaned.trim().chars().take(max_chars).collect()
}

fn redact_absolute_paths(text: &str) -> String {
    let chars: Vec<char> = text.chars().collect();
    let mut output = String::with_capacity(text.len());
    let mut index = 0;
    while index < chars.len() {
        let previous_boundary = index == 0
            || !(chars[index - 1].is_ascii_alphanumeric() || matches!(chars[index - 1], '_' | '$'));
        let is_drive = previous_boundary
            && index + 2 < chars.len()
            && chars[index].is_ascii_alphabetic()
            && chars[index + 1] == ':'
            && (chars[index + 2] == '\\' || chars[index + 2] == '/');
        if is_drive {
            output.push_str("[path]");
            index += 3;
            while index < chars.len() && !is_path_delimiter(chars[index]) {
                index += 1;
            }
        } else {
            output.push(chars[index]);
            index += 1;
        }
    }
    output
}

fn is_path_delimiter(character: char) -> bool {
    character.is_whitespace()
        || matches!(
            character,
            '"' | '\'' | ')' | '(' | ']' | '[' | '}' | '{' | ',' | ';' | ':'
        )
}

fn path_stem(path: &str) -> Option<String> {
    let name = path
        .rsplit(|character| character == '/' || character == '\\')
        .next()?;
    let stem = name.split('.').next()?;
    if stem.is_empty() {
        None
    } else {
        Some(stem.to_lowercase())
    }
}

fn suggest_targets(snapshot: &SnapshotInfo) -> Vec<String> {
    let changed: HashSet<&str> = snapshot.changed.iter().map(String::as_str).collect();
    let stems: HashSet<String> = snapshot
        .changed
        .iter()
        .filter(|path| !snapshot.tests.contains(path))
        .filter_map(|path| path_stem(path))
        .collect();
    if stems.is_empty() {
        return Vec::new();
    }
    // Recommend unchanged tests related to the changed source files as
    // protective guards. Changed test files are comparison candidates, not
    // guards, so they are deliberately excluded here.
    let mut targets: Vec<String> = snapshot
        .tests
        .iter()
        .filter(|test| !changed.contains(test.as_str()))
        .filter(|test| {
            let lower = test.to_lowercase();
            stems
                .iter()
                .any(|stem| !stem.is_empty() && lower.contains(stem.as_str()))
        })
        .cloned()
        .collect();
    targets.truncate(MAX_SUGGESTED_TARGETS);
    targets
}

fn safe_relative_path(path: &str) -> bool {
    let candidate = Path::new(path);
    !candidate.is_absolute()
        && candidate
            .components()
            .all(|component| matches!(component, Component::Normal(_)))
}

fn read_bounded_utf8(path: &Path) -> Option<String> {
    let meta = std::fs::symlink_metadata(path).ok()?;
    if crate::workspace::is_link_metadata(&meta)
        || !meta.is_file()
        || meta.len() > MAX_TEST_FILE_BYTES
    {
        return None;
    }
    let bytes = std::fs::read(path).ok()?;
    String::from_utf8(bytes).ok()
}

fn extract_test_name(source: &str) -> Option<String> {
    let chars: Vec<char> = source.chars().collect();
    let mut index = 0;
    while index < chars.len() {
        let previous_boundary = index == 0
            || !(chars[index - 1].is_ascii_alphanumeric()
                || matches!(chars[index - 1], '_' | '$' | '.'));
        if !previous_boundary {
            index += 1;
            continue;
        }
        let is_test = chars.get(index) == Some(&'t')
            && chars.get(index + 1) == Some(&'e')
            && chars.get(index + 2) == Some(&'s')
            && chars.get(index + 3) == Some(&'t');
        let is_it = chars.get(index) == Some(&'i') && chars.get(index + 1) == Some(&'t');
        let mut cursor = if is_test {
            index + 4
        } else if is_it {
            index + 2
        } else {
            index += 1;
            continue;
        };
        if chars
            .get(cursor)
            .is_some_and(|ch| ch.is_alphanumeric() || matches!(ch, '_' | '$'))
        {
            index += 1;
            continue;
        }
        while chars.get(cursor).is_some_and(|ch| ch.is_whitespace()) {
            cursor += 1;
        }
        if chars.get(cursor) != Some(&'(') {
            index += 1;
            continue;
        }
        cursor += 1;
        while chars.get(cursor).is_some_and(|ch| ch.is_whitespace()) {
            cursor += 1;
        }
        let Some(&quote) = chars.get(cursor) else {
            return None;
        };
        if !matches!(quote, '\'' | '"' | '`') {
            index += 1;
            continue;
        }
        cursor += 1;
        let mut name = String::new();
        let mut closed = false;
        while let Some(&ch) = chars.get(cursor) {
            if ch == quote {
                closed = true;
                break;
            }
            if ch == '\n' || ch == '\r' {
                break;
            }
            if ch == '\\' {
                cursor += 1;
                if let Some(&escaped) = chars.get(cursor) {
                    name.push(escaped);
                }
            } else {
                name.push(ch);
            }
            cursor += 1;
        }
        if closed {
            let trimmed = name.trim();
            if !trimmed.is_empty()
                && trimmed.chars().count() <= 200
                && !trimmed.chars().any(char::is_control)
            {
                return Some(trimmed.to_owned());
            }
        }
        index += 1;
    }
    None
}

/// Read the candidate test file from the selected snapshot source only: the
/// staged blob for an index preview, or the bounded on-disk file for worktree.
fn read_candidate_source(project: &Path, path: &str, source: SnapshotSource) -> Option<String> {
    match source {
        SnapshotSource::Worktree => read_bounded_utf8(&project.join(path)),
        SnapshotSource::Index => local_snapshot::read_index_text(project, path)
            .ok()
            .filter(|text| text.len() as u64 <= MAX_TEST_FILE_BYTES),
    }
}

fn suggest_case(
    project: &Path,
    snapshot: &SnapshotInfo,
    suggested_targets: &[String],
    source: SnapshotSource,
) -> Option<SuggestedCase> {
    let changed: HashSet<&str> = snapshot.changed.iter().map(String::as_str).collect();
    let mut candidates: Vec<&String> = suggested_targets
        .iter()
        .filter(|target| changed.contains(target.as_str()))
        .collect();
    if candidates.is_empty() {
        candidates = snapshot
            .tests
            .iter()
            .filter(|test| changed.contains(test.as_str()))
            .collect();
    }
    for path in candidates {
        if !safe_relative_path(path) {
            continue;
        }
        let Some(source_text) = read_candidate_source(project, path, source) else {
            continue;
        };
        if let Some(name) = extract_test_name(&source_text) {
            return Some(SuggestedCase {
                path: path.to_string(),
                name,
            });
        }
    }
    None
}

#[derive(Debug, Clone, Serialize)]
struct SuggestedCase {
    path: String,
    name: String,
}

#[derive(Debug, Serialize)]
struct PreviewResponse {
    #[serde(flatten)]
    snapshot: SnapshotInfo,
    preview_id: String,
    source: SnapshotSource,
    comparison: SourceComparison,
    free_bytes: Option<u64>,
    suggested_targets: Vec<String>,
    suggested_case: Option<SuggestedCase>,
    #[serde(skip_serializing_if = "Option::is_none")]
    replay: Option<ReplayPreview>,
}

#[derive(Debug, Deserialize)]
struct PreviewBody {
    #[serde(default)]
    project: Option<PathBuf>,
    #[serde(default)]
    source: Option<SnapshotSource>,
    #[serde(default)]
    replay_from: Option<String>,
}

#[derive(Debug, Deserialize)]
struct SubmitBody {
    #[serde(default)]
    project: Option<PathBuf>,
    #[serde(default)]
    source: SnapshotSource,
    #[serde(default)]
    replay_from: Option<String>,
    #[serde(default, alias = "remember_conditions")]
    save_replay: bool,
    preview_id: String,
    idempotency_key: String,
    selection: Selection,
}

#[derive(Debug, Serialize)]
struct SubmitResponse {
    run_id: String,
    status: String,
}

#[derive(Debug, Deserialize)]
struct ProjectQuery {
    #[serde(default)]
    project: Option<PathBuf>,
}

#[derive(Debug, Deserialize)]
struct FreshnessBody {
    #[serde(default)]
    project: Option<PathBuf>,
}

#[derive(Debug, Serialize)]
struct FreshnessResponse {
    fresh: bool,
}

/// Routes merged into the desktop router before `with_state`.
pub(super) fn routes() -> Router<DesktopState> {
    Router::new()
        .route("/api/local-checks/preview", post(preview))
        .route(
            "/api/local-checks/preview-diff",
            post(preview_diff::preview_diff),
        )
        .route("/api/local-checks", get(list_reports).post(submit))
        .route(
            "/api/local-checks/{id}",
            get(get_report).delete(delete_report),
        )
        .route("/api/local-checks/{id}/cancel", post(cancel))
        .route("/api/local-checks/{id}/freshness", post(freshness))
        .route(
            "/api/local-checks/{id}/match-commit",
            post(commit_match::match_commit),
        )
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
    let (origin_host, origin_port) = crate::connections::parse_loopback_authority(rest)
        .map_err(|_| forbidden("Invalid Origin header"))?;
    if origin_host != host || origin_port.unwrap_or(80) != host_port {
        return Err(forbidden("Origin does not match this page"));
    }
    Ok(())
}

fn check_request(method: &Method, headers: &HeaderMap) -> Result<(), ApiError> {
    let host_raw = single_header(headers, "host")?
        .ok_or_else(|| ApiError::bad_request("Missing Host header"))?;
    let (host, port) = crate::connections::parse_loopback_authority(host_raw)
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
    Ok(())
}

async fn preview(
    State(state): State<DesktopState>,
    Json(body): Json<PreviewBody>,
) -> Result<Json<PreviewResponse>, ApiError> {
    let project = resolve_project(&state, body.project.as_deref())?;
    let project_id = project_identity(&project);
    let local = state.sessions.local_checks.clone();
    let replay_request = if let Some(parent_id) = body.replay_from.as_deref() {
        validate_preview_id(parent_id)?;
        let report = {
            let inner = local.lock();
            inner.reports.get(parent_id).cloned()
        };
        let Some(report) = report.filter(|report| report.project_id == project_id) else {
            return Err(ApiError::not_found("Local check not found"));
        };
        Some(ReplayRequest {
            parent_report_id: report.run_id.clone(),
            parent_source: report.source,
            condition: report.replay.clone(),
            replay_error: report.replay_error.clone(),
        })
    } else {
        None
    };
    let source = body.source.unwrap_or_else(|| {
        replay_request
            .as_ref()
            .map(|request| request.parent_source)
            .unwrap_or(SnapshotSource::Worktree)
    });
    let project_for_work = project.clone();
    let replay_for_work = replay_request.clone();
    let work = tokio::task::spawn_blocking(move || {
        let inspection = local_snapshot::inspect_preview(&project_for_work, source)?;
        let snapshot = inspection.snapshot;
        let comparison = inspection.comparison;
        let cache = inspection.cache;
        let mut replay_result: Option<(ReplayPreview, Option<ReplayBinding>)> = None;
        if let Some(request) = replay_for_work {
            let preview = match request.condition.clone() {
                None => ReplayPreview {
                    available: false,
                    condition: None,
                    condition_digest: String::new(),
                    source,
                    selection: None,
                    differences: vec![ReplayDifference {
                        kind: "no_condition".into(),
                        path: None,
                        detail: request.replay_error.clone(),
                    }],
                    reason: Some("no_condition".into()),
                },
                Some(condition) => {
                    let valid = replay::validate_condition(&condition).is_ok();
                    let differences = if valid {
                        replay::validate_against_source(
                            &project_for_work,
                            &snapshot,
                            source,
                            &condition,
                        )
                    } else {
                        vec![ReplayDifference {
                            kind: "condition_invalid".into(),
                            path: None,
                            detail: None,
                        }]
                    };
                    let selection = if valid {
                        Some(replay::selection_for_condition(&condition))
                    } else {
                        None
                    };
                    let available = valid && differences.is_empty();
                    ReplayPreview {
                        available,
                        condition: if valid { Some(condition.clone()) } else { None },
                        condition_digest: condition.condition_digest.clone(),
                        source,
                        selection,
                        differences,
                        reason: if available {
                            None
                        } else if valid {
                            Some("conditions_changed".into())
                        } else {
                            Some("condition_invalid".into())
                        },
                    }
                }
            };
            let binding = if preview.available {
                match (request.condition.clone(), preview.selection.clone()) {
                    (Some(condition), Some(selection)) => Some(ReplayBinding {
                        parent_report_id: request.parent_report_id.clone(),
                        condition,
                        selection,
                    }),
                    _ => None,
                }
            } else {
                None
            };
            replay_result = Some((preview, binding));
        }
        let (suggested_targets, suggested_case) = if snapshot.blocked.is_empty() {
            let suggested_targets = suggest_targets(&snapshot);
            let suggested_case =
                suggest_case(&project_for_work, &snapshot, &suggested_targets, source);
            (suggested_targets, suggested_case)
        } else {
            (Vec::new(), None)
        };
        let free_bytes = targets::free_bytes(&std::env::temp_dir());
        Ok::<_, anyhow::Error>((
            snapshot,
            comparison,
            cache,
            suggested_targets,
            suggested_case,
            free_bytes,
            replay_result,
        ))
    })
    .await
    .map_err(|error| ApiError::internal(error.to_string()))?;
    let (
        snapshot,
        mut comparison,
        mut cache,
        suggested_targets,
        suggested_case,
        free_bytes,
        replay_result,
    ) = work.map_err(|error| inspect_api_error(&project, &error))?;
    if let Some(reason) = comparison.unavailable.as_deref() {
        let temp = std::env::temp_dir();
        let sanitized = sanitize_message(reason, &[project.as_path(), temp.as_path()], 400);
        comparison.unavailable = Some(sanitized);
        cache.comparison = comparison.clone();
    }
    let token_replay = match (&replay_request, &replay_result) {
        (None, _) => None,
        (Some(_request), Some((_preview, Some(binding)))) => {
            Some(TokenReplay::Valid(Box::new(binding.clone())))
        }
        (Some(request), Some((_preview, None))) => Some(TokenReplay::Invalid {
            parent_report_id: request.parent_report_id.clone(),
        }),
        (Some(request), None) => Some(TokenReplay::Invalid {
            parent_report_id: request.parent_report_id.clone(),
        }),
    };
    let replay_response = replay_result.map(|(preview, _)| preview);
    let preview_id = uuid::Uuid::new_v4().to_string();
    {
        let mut inner = local.lock();
        prune_previews(&mut inner);
        inner.previews.insert(
            preview_id.clone(),
            PreviewToken {
                project_id,
                source,
                snapshot: snapshot.clone(),
                diff_cache: cache,
                replay: token_replay,
                created_at_ms: local_reports::now_ms(),
            },
        );
    }
    Ok(Json(PreviewResponse {
        snapshot,
        preview_id,
        source,
        comparison,
        free_bytes,
        suggested_targets,
        suggested_case,
        replay: replay_response,
    }))
}

async fn submit(
    State(state): State<DesktopState>,
    Json(body): Json<SubmitBody>,
) -> Result<Json<SubmitResponse>, ApiError> {
    let project = resolve_project(&state, body.project.as_deref())?;
    let project_id = project_identity(&project);
    let source = body.source;
    let key_hash = crate::workspace::sha256_hex(body.idempotency_key.as_bytes());
    let request_hash = request_hash(
        &project_id,
        &body.preview_id,
        source,
        &body.selection,
        body.replay_from.as_deref(),
    );
    let idem_key = idempotency_key(&project_id, &key_hash);
    let local = state.sessions.local_checks.clone();

    // A repeated idempotency key always resolves to its original run, even after
    // the preview token was consumed, so a double click executes only once.
    {
        let inner = local.lock();
        if let Some(entry) = inner.idempotency.get(&idem_key) {
            if entry.request_hash != request_hash {
                return Err(ApiError::conflict(
                    "Idempotency key was already used for a different request.",
                ));
            }
            let status = inner
                .reports
                .get(&entry.run_id)
                .map(|report| report.status.clone())
                .unwrap_or_else(|| "interrupted".into());
            return Ok(Json(SubmitResponse {
                run_id: entry.run_id.clone(),
                status,
            }));
        }
    }

    validate_idempotency_key(&body.idempotency_key)?;
    validate_preview_id(&body.preview_id)?;
    let token = {
        let mut inner = local.lock();
        match inner.previews.get(&body.preview_id).cloned() {
            Some(token) => {
                if local_reports::now_ms().saturating_sub(token.created_at_ms) > PREVIEW_TTL_MS {
                    inner.previews.remove(&body.preview_id);
                    return Err(ApiError::conflict(
                        "Preview expired. Preview again before starting.",
                    ));
                }
                token
            }
            None => {
                return Err(ApiError::conflict(
                    "Preview is missing or expired. Preview again before starting.",
                ))
            }
        }
    };
    if token.project_id != project_id {
        return Err(ApiError::conflict(
            "Preview does not belong to this project.",
        ));
    }
    if token.source != source {
        return Err(ApiError::conflict(
            "Preview was created for a different source. Preview again before starting.",
        ));
    }
    let replay_binding = match &token.replay {
        None => {
            if body.replay_from.is_some() {
                return Err(ApiError::conflict(
                    "Preview was not created for replay. Refresh the preview before starting.",
                ));
            }
            None
        }
        Some(TokenReplay::Invalid { .. }) => {
            return Err(ApiError::conflict(
                "Replay conditions do not match this version. Refresh the preview or start a normal check.",
            ));
        }
        Some(TokenReplay::Valid(binding)) => {
            if body.replay_from.as_deref() != Some(binding.parent_report_id.as_str()) {
                return Err(ApiError::conflict(
                    "Replay requests must keep the original report reference.",
                ));
            }
            if body.selection != binding.selection {
                return Err(ApiError::conflict(
                    "Replay selection must match the saved replay conditions.",
                ));
            }
            let parent = {
                let inner = local.lock();
                inner.reports.get(&binding.parent_report_id).cloned()
            };
            let Some(parent) = parent.filter(|report| report.project_id == project_id) else {
                return Err(ApiError::conflict(
                    "The report being replayed is no longer available.",
                ));
            };
            let Some(parent_replay) = parent.replay.as_ref() else {
                return Err(ApiError::conflict(
                    "The report being replayed has no saved replay condition.",
                ));
            };
            if !replay::condition_matches(parent_replay, &binding.condition) {
                return Err(ApiError::conflict(
                    "The saved replay conditions changed since the preview.",
                ));
            }
            Some(binding.as_ref().clone())
        }
    };

    let project_for_inspect = project.clone();
    let (current, verified_changes, content_hash) = tokio::task::spawn_blocking(move || {
        local_snapshot::inspect_report_inputs(&project_for_inspect, source)
    })
    .await
    .map_err(|error| ApiError::internal(error.to_string()))?
    .map_err(|error| inspect_api_error(&project, &error))?;
    if !same_snapshot(&current, &token.snapshot) {
        local.lock().previews.remove(&body.preview_id);
        return Err(ApiError::conflict(
            "Project changed since preview. Preview again before starting.",
        ));
    }
    if !current.blocked.is_empty() {
        let temp = std::env::temp_dir();
        let reasons = sanitize_message(
            &current.blocked.join("; "),
            &[project.as_path(), temp.as_path()],
            400,
        );
        return Err(ApiError::conflict(format!(
            "Local changes are blocked: {reasons}"
        )));
    }
    let temp = std::env::temp_dir();
    local_check::validate(&body.selection, &current).map_err(|error| {
        let message = sanitize_message(
            &format!("{error:#}"),
            &[project.as_path(), temp.as_path()],
            400,
        );
        ApiError::bad_request(format!("Invalid selection: {message}"))
    })?;
    if let Some(binding) = &replay_binding {
        let project_for_replay = project.clone();
        let snapshot_for_replay = current.clone();
        let condition = binding.condition.clone();
        let differences = tokio::task::spawn_blocking(move || {
            replay::validate_against_source(
                &project_for_replay,
                &snapshot_for_replay,
                source,
                &condition,
            )
        })
        .await
        .map_err(|error| ApiError::internal(error.to_string()))?;
        if !differences.is_empty() {
            let kinds: Vec<String> = differences
                .iter()
                .map(|difference| match difference.path.as_deref() {
                    Some(path) => format!("{}:{path}", difference.kind),
                    None => difference.kind.clone(),
                })
                .collect();
            let temp = std::env::temp_dir();
            let message =
                sanitize_message(&kinds.join(", "), &[project.as_path(), temp.as_path()], 300);
            return Err(ApiError::conflict(format!(
                "Replay conditions no longer match this version: {message}"
            )));
        }
    }

    let run_id = uuid::Uuid::new_v4().to_string();
    let now = local_reports::now_ms();
    let selection_digest =
        crate::workspace::sha256_hex(&serde_json::to_vec(&body.selection).unwrap_or_default());
    // Only an index snapshot is built from a complete tree manifest, so only
    // it can later be compared with a commit tree.
    let verified_tree = match source {
        SnapshotSource::Index => Some(current.fingerprint.clone()),
        SnapshotSource::Worktree => None,
    };
    // Path-level change summaries are bounded so a report stays small; above
    // the limit the commit check still compares tree digests but cannot list
    // individual differing paths.
    let verified_changes = match source {
        SnapshotSource::Index => {
            verified_changes.filter(|changes| changes.len() <= MAX_VERIFIED_CHANGES)
        }
        SnapshotSource::Worktree => None,
    };
    let report = StoredReport {
        version: local_reports::REPORT_VERSION,
        run_id: run_id.clone(),
        project_id: project_id.clone(),
        status: "queued".into(),
        head: current.head.clone(),
        fingerprint: current.fingerprint.clone(),
        source,
        verified_tree,
        verified_changes,
        last_commit_match: None,
        content_hash,
        selection_digest,
        replay: None,
        replay_error: None,
        suite: body.selection.suite,
        targets: body.selection.targets.clone(),
        result: None,
        error: None,
        cleanup_error: None,
        peak_bytes: 0,
        snapshot_hash: snapshot_identity_hash(&current),
        request_hash: request_hash.clone(),
        idempotency_hash: key_hash,
        created_at_ms: now,
        updated_at_ms: now,
    };
    let (cancel_tx, cancel_rx) = watch::channel(false);
    let (done_tx, done_rx) = watch::channel(false);
    {
        let mut inner = local.lock();
        if let Some(entry) = inner.idempotency.get(&idem_key) {
            if entry.request_hash != request_hash {
                return Err(ApiError::conflict(
                    "Idempotency key was already used for a different request.",
                ));
            }
            let status = inner
                .reports
                .get(&entry.run_id)
                .map(|report| report.status.clone())
                .unwrap_or_else(|| "interrupted".into());
            return Ok(Json(SubmitResponse {
                run_id: entry.run_id.clone(),
                status,
            }));
        }
        let Some(stored) = inner.previews.get(&body.preview_id).cloned() else {
            return Err(ApiError::conflict(
                "Preview was already used or expired. Preview again before starting.",
            ));
        };
        if stored.project_id != project_id
            || stored.source != source
            || !same_snapshot(&current, &stored.snapshot)
        {
            inner.previews.remove(&body.preview_id);
            return Err(ApiError::conflict(
                "Preview is no longer valid. Preview again before starting.",
            ));
        }
        inner.previews.remove(&body.preview_id);
        inner.reports.insert(run_id.clone(), report.clone());
        inner.idempotency.insert(
            idem_key,
            IdempotencyEntry {
                run_id: run_id.clone(),
                request_hash,
            },
        );
        inner.runs.insert(
            run_id.clone(),
            RunControl {
                cancel: cancel_tx,
                done: done_tx.clone(),
                done_rx,
            },
        );
    }
    local.persist(&report);
    let selection = body.selection;
    let snapshot = current;
    let save_replay = body.save_replay && replay_binding.is_none();
    tokio::spawn(async move {
        execution::run(
            local,
            run_id,
            project,
            snapshot,
            source,
            selection,
            save_replay,
            replay_binding,
            cancel_rx,
            done_tx,
        )
        .await;
    });
    Ok(Json(SubmitResponse {
        run_id: report.run_id,
        status: report.status,
    }))
}

async fn list_reports(
    State(state): State<DesktopState>,
    Query(query): Query<ProjectQuery>,
) -> Result<Json<Vec<ReportView>>, ApiError> {
    let project = resolve_project(&state, query.project.as_deref())?;
    let project_id = project_identity(&project);
    let local = state.sessions.local_checks.clone();
    let inner = local.lock();
    let mut reports: Vec<&StoredReport> = inner
        .reports
        .values()
        .filter(|report| report.project_id == project_id)
        .collect();
    reports.sort_by(|left, right| {
        right
            .created_at_ms
            .cmp(&left.created_at_ms)
            .then_with(|| left.run_id.cmp(&right.run_id))
    });
    Ok(Json(
        reports
            .into_iter()
            .map(StoredReport::view_summary)
            .collect(),
    ))
}

async fn get_report(
    State(state): State<DesktopState>,
    AxumPath(id): AxumPath<String>,
    Query(query): Query<ProjectQuery>,
) -> Result<Json<ReportView>, ApiError> {
    let project_id = match query.project.as_deref() {
        Some(path) => {
            let project = resolve_project(&state, Some(path))?;
            Some(project_identity(&project))
        }
        None => None,
    };
    let local = state.sessions.local_checks.clone();
    let inner = local.lock();
    let report = inner
        .reports
        .get(&id)
        .filter(|report| {
            project_id
                .as_deref()
                .is_none_or(|id| report.project_id == id)
        })
        .ok_or_else(|| ApiError::not_found("Local check not found"))?;
    Ok(Json(report.view()))
}

async fn delete_report(
    State(state): State<DesktopState>,
    AxumPath(id): AxumPath<String>,
) -> Result<StatusCode, ApiError> {
    if !local_reports::is_safe_id(&id) {
        return Err(ApiError::not_found("Local check not found"));
    }
    let local = state.sessions.local_checks.clone();
    {
        let mut inner = local.lock();
        let report = inner
            .reports
            .get(&id)
            .ok_or_else(|| ApiError::not_found("Local check not found"))?;
        if local_reports::is_active_status(&report.status) {
            return Err(ApiError::conflict(
                "Cannot delete an active local check. Cancel it first.",
            ));
        }
        // Remove the persisted file before dropping in-memory state so a
        // failed disk delete is reported instead of resurrecting on restart.
        if let Err(error) = local_reports::delete_report_file(&local.data_dir, &id) {
            eprintln!("navo: cannot remove local check report file: {error:#}");
            return Err(ApiError::internal(
                "Could not delete the saved local check report. Try again.",
            ));
        }
        inner.reports.remove(&id);
        inner.idempotency.retain(|_, entry| entry.run_id != id);
        inner.previews.retain(|_, token| match &token.replay {
            Some(TokenReplay::Valid(binding)) => binding.parent_report_id != id,
            Some(TokenReplay::Invalid { parent_report_id }) => *parent_report_id != id,
            None => true,
        });
    }
    Ok(StatusCode::NO_CONTENT)
}

async fn cancel(
    State(state): State<DesktopState>,
    AxumPath(id): AxumPath<String>,
) -> Result<Json<ReportView>, ApiError> {
    let local = state.sessions.local_checks.clone();
    let control = {
        let inner = local.lock();
        let report = inner
            .reports
            .get(&id)
            .ok_or_else(|| ApiError::not_found("Local check not found"))?;
        if local_reports::is_terminal_status(&report.status) {
            return Ok(Json(report.view()));
        }
        inner.runs.get(&id).map(|control| {
            (
                control.cancel.clone(),
                control.done.clone(),
                control.done_rx.clone(),
            )
        })
    };
    if let Some((cancel, done, mut done_rx)) = control {
        cancel.send_replace(true);
        let already_finished = *done_rx.borrow();
        if !already_finished {
            let _ = tokio::time::timeout(Duration::from_secs(30), async {
                let _ = done_rx.wait_for(|value| *value).await;
            })
            .await;
        }
        // Keep the sender alive until the wait above observes the update.
        drop(done);
    }
    let inner = local.lock();
    let report = inner
        .reports
        .get(&id)
        .ok_or_else(|| ApiError::not_found("Local check not found"))?;
    Ok(Json(report.view()))
}

async fn freshness(
    State(state): State<DesktopState>,
    AxumPath(id): AxumPath<String>,
    Json(body): Json<FreshnessBody>,
) -> Result<Json<FreshnessResponse>, ApiError> {
    let project = resolve_project(&state, body.project.as_deref())?;
    let project_id = project_identity(&project);
    let report = {
        let local = state.sessions.local_checks.clone();
        let inner = local.lock();
        let report = inner
            .reports
            .get(&id)
            .ok_or_else(|| ApiError::not_found("Local check not found"))?;
        if report.project_id != project_id {
            return Err(ApiError::not_found("Local check not found"));
        }
        report.clone()
    };
    let project_for_inspect = project.clone();
    let source = report.source;
    let inspected = tokio::task::spawn_blocking(move || {
        local_snapshot::inspect_with_identity(&project_for_inspect, source)
    })
    .await
    .map_err(|error| ApiError::internal(error.to_string()))?;
    let fresh = match inspected {
        Ok((snapshot, identity)) => {
            if report.content_hash.is_empty() {
                // Legacy report without a content identity keeps the strict
                // snapshot check that included staging bookkeeping.
                let full_identity_matches = report.snapshot_hash.is_empty()
                    || snapshot_identity_hash(&snapshot) == report.snapshot_hash;
                snapshot.head == report.head
                    && snapshot.fingerprint == report.fingerprint
                    && full_identity_matches
            } else {
                snapshot.head == report.head && identity == report.content_hash
            }
        }
        Err(error) => {
            eprintln!("navo: cannot refresh local check freshness: {error:#}");
            false
        }
    };
    Ok(Json(FreshnessResponse { fresh }))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn snapshot() -> SnapshotInfo {
        SnapshotInfo {
            head: "abc123".into(),
            fingerprint: "fingerprint".into(),
            staged: vec![],
            unstaged: vec![],
            untracked: vec!["shipping.extra.test.cjs".into()],
            partial: vec![],
            changed: vec!["shipping.cjs".into(), "shipping.extra.test.cjs".into()],
            tests: vec!["shipping.test.cjs".into(), "shipping.extra.test.cjs".into()],
            modules: vec!["shipping.cjs".into()],
            blocked: vec![],
            estimated_bytes: 128,
        }
    }

    fn request(method: Method, headers: &[(&str, &str)]) -> Result<(), ApiError> {
        let mut map = HeaderMap::new();
        for (name, value) in headers {
            map.insert(
                axum::http::HeaderName::from_bytes(name.as_bytes()).unwrap(),
                value.parse().unwrap(),
            );
        }
        check_request(&method, &map)
    }

    #[test]
    fn request_bodies_default_to_worktree_source_and_accept_index() {
        let default_preview: PreviewBody = serde_json::from_str("{}").unwrap();
        assert_eq!(default_preview.source, None);
        let index_preview: PreviewBody = serde_json::from_str(r#"{"source":"index"}"#).unwrap();
        assert_eq!(index_preview.source, Some(SnapshotSource::Index));
        let submit: SubmitBody = serde_json::from_str(
            r#"{"preview_id":"p","idempotency_key":"k","selection":{"suite":"cargo","targets":["pkg:test"]}}"#,
        )
        .unwrap();
        assert_eq!(submit.source, SnapshotSource::Worktree);
        let index_submit: SubmitBody = serde_json::from_str(
            r#"{"source":"index","preview_id":"p","idempotency_key":"k","selection":{"suite":"cargo","targets":["pkg:test"]}}"#,
        )
        .unwrap();
        assert_eq!(index_submit.source, SnapshotSource::Index);
    }

    #[test]
    fn snapshot_hash_is_stable_and_changes_with_staged_state() {
        let first = snapshot();
        let second = first.clone();
        assert_eq!(
            snapshot_identity_hash(&first),
            snapshot_identity_hash(&second)
        );
        let mut staged = first.clone();
        staged.staged = vec!["shipping.cjs".into()];
        assert_ne!(
            snapshot_identity_hash(&first),
            snapshot_identity_hash(&staged)
        );
    }

    #[test]
    fn suggestions_prefer_changed_tests_and_parse_static_names() {
        let mut snap = snapshot();
        assert_eq!(
            suggest_targets(&snap),
            vec!["shipping.test.cjs".to_string()]
        );
        snap.changed = vec!["shipping.cjs".into()];
        assert!(suggest_targets(&snap).contains(&"shipping.test.cjs".to_string()));
        snap.changed.clear();
        assert!(suggest_targets(&snap).is_empty());

        assert_eq!(
            extract_test_name(
                "const test = require('node:test');\ntest('orders at 100 ship free', () => {});"
            ),
            Some("orders at 100 ship free".into())
        );
        assert_eq!(
            extract_test_name("it(\"handles quote \\\" safely\", () => {});"),
            Some("handles quote \" safely".into())
        );
        assert_eq!(extract_test_name("no tests here"), None);
    }

    #[test]
    fn suggestion_reads_changed_test_file_without_running_it() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(
            dir.path().join("shipping.extra.test.cjs"),
            "test('orders at 100 ship free', () => {});\n",
        )
        .unwrap();
        let snap = snapshot();
        let suggested = suggest_targets(&snap);
        let case = suggest_case(dir.path(), &snap, &suggested, SnapshotSource::Worktree).unwrap();
        assert_eq!(case.path, "shipping.extra.test.cjs");
        assert_eq!(case.name, "orders at 100 ship free");
    }

    #[test]
    fn index_suggestions_never_read_worktree_bytes() {
        let dir = tempfile::tempdir().unwrap();
        // The worktree file differs from what an index snapshot would read.
        std::fs::write(
            dir.path().join("shipping.extra.test.cjs"),
            "test('worktree only name', () => {});\n",
        )
        .unwrap();
        let snap = snapshot();
        let suggested = suggest_targets(&snap);
        // No Git project backs this directory, so index reads fail closed and
        // no suggestion is derived from the on-disk worktree content.
        assert!(suggest_case(dir.path(), &snap, &suggested, SnapshotSource::Index,).is_none());
    }

    #[test]
    fn sanitize_redacts_known_and_absolute_paths() {
        let dir = tempfile::tempdir().unwrap();
        let raw = format!(
            "failed in {} and C:\\Users\\owner\\repo\\src\\main.js",
            dir.path().display()
        );
        let cleaned = sanitize_message(&raw, &[dir.path()], 200);
        assert!(cleaned.contains("[path]"));
        assert!(!cleaned.contains("Users"));
        assert!(!cleaned.contains("main.js"));
    }

    #[test]
    fn guard_accepts_same_origin_json_and_rejects_cross_origin() {
        assert!(request(
            Method::POST,
            &[
                ("host", "127.0.0.1:8080"),
                ("origin", "http://127.0.0.1:8080"),
                ("content-type", "application/json"),
            ],
        )
        .is_ok());
        assert!(request(Method::GET, &[("host", "127.0.0.1:8080")]).is_ok());
        assert!(request(
            Method::DELETE,
            &[
                ("host", "127.0.0.1:8080"),
                ("origin", "http://127.0.0.1:8080"),
            ],
        )
        .is_ok());
        assert_eq!(
            request(
                Method::POST,
                &[
                    ("host", "127.0.0.1:8080"),
                    ("content-type", "application/json"),
                ],
            )
            .unwrap_err()
            .0,
            StatusCode::FORBIDDEN
        );
        assert_eq!(
            request(
                Method::POST,
                &[
                    ("host", "127.0.0.1:8080"),
                    ("origin", "http://localhost:8080"),
                    ("content-type", "application/json"),
                ],
            )
            .unwrap_err()
            .0,
            StatusCode::FORBIDDEN
        );
        assert_eq!(
            request(
                Method::POST,
                &[
                    ("host", "127.0.0.1:8080"),
                    ("origin", "http://127.0.0.1:8080"),
                    ("sec-fetch-site", "cross-site"),
                    ("content-type", "application/json"),
                ],
            )
            .unwrap_err()
            .0,
            StatusCode::FORBIDDEN
        );
        assert_eq!(
            request(Method::GET, &[("host", "example.com:8080")],)
                .unwrap_err()
                .0,
            StatusCode::FORBIDDEN
        );
    }

    #[test]
    fn request_hash_pins_project_preview_and_selection() {
        let selection = Selection {
            suite: crate::delivery::Suite::Node,
            targets: vec!["shipping.test.cjs".into()],
            regression: None,
            sample: None,
        };
        let base = request_hash(
            "project",
            "preview-a",
            SnapshotSource::Worktree,
            &selection,
            None,
        );
        assert_eq!(
            base,
            request_hash(
                "project",
                "preview-a",
                SnapshotSource::Worktree,
                &selection,
                None
            )
        );
        assert_ne!(
            base,
            request_hash(
                "project",
                "preview-b",
                SnapshotSource::Worktree,
                &selection,
                None
            )
        );
        assert_ne!(
            base,
            request_hash(
                "other",
                "preview-a",
                SnapshotSource::Worktree,
                &selection,
                None
            )
        );
        // Idempotency keys are bound to the snapshot source.
        assert_ne!(
            base,
            request_hash(
                "project",
                "preview-a",
                SnapshotSource::Index,
                &selection,
                None
            )
        );
        let mut changed = selection;
        changed.targets.push("other.test.cjs".into());
        assert_ne!(
            base,
            request_hash(
                "project",
                "preview-a",
                SnapshotSource::Worktree,
                &changed,
                None
            )
        );
    }
}
