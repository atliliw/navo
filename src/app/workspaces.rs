//! Desktop endpoints for isolation preflight, candidate review and patch
//! actions, plus recommendations built from verified history.
//!
//! HTTP handlers stay thin: Git, lifecycle, conflict and persistence rules
//! live in `crate::workspace`. Session lookups always resolve paths from
//! server-side state, never from client input.

use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};

use axum::extract::{Path as AxumPath, Query, State};
use axum::http::StatusCode;
use axum::Json;
use serde::{Deserialize, Serialize};

use super::{
    resolve_project, ApiError, CollaborationEvent, DesktopState, SessionRecord, SessionStatus,
};
use crate::delivery::regression::VerificationReport;
use crate::delivery::{Check, Suite};
use crate::registry::Profile;
use crate::routing::{self, Recommendation, Role, Sample};
use crate::workspace::{
    AcceptanceInput, ApplyRequest, CreateRequest, UndoRequest, WorkspaceError, WorkspaceManager,
};

/// Response of `GET /api/preflight`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub(super) struct Preflight {
    pub available: bool,
    pub base_commit: String,
    pub dirty_paths: Vec<String>,
    pub reason: Option<String>,
    pub execution: String,
    pub recommendation: Recommendation,
    /// Limiting free space across the data directory and temporary volumes
    /// when the platform reports it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub free_bytes: Option<u64>,
    /// Public volume label for the temporary directory, without exposing any
    /// private directory path.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub temp_volume: Option<String>,
}

/// One changed path in the candidate patch.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub(super) struct ChangeFile {
    pub path: String,
    pub status: String,
    pub test: bool,
    pub diff_truncated: bool,
}

/// Per-path contributor ids for the reviewed candidate.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub(super) struct AttributionView {
    /// Project-relative final changed path to ordered contributor profile ids.
    pub contributors: BTreeMap<String, Vec<String>>,
}

/// Response of `GET /api/sessions/{id}/changes`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub(super) struct ChangesView {
    pub status: String,
    pub base_commit: String,
    pub fingerprint: String,
    pub diff: String,
    pub files: Vec<ChangeFile>,
    pub blocked_reasons: Vec<String>,
    pub diff_truncated: bool,
    /// Optional bounded file attribution, filtered to final actual changes.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub attribution: Option<AttributionView>,
    /// Structured targeted/regression verification report for this candidate.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub verification: Option<VerificationReport>,
}

/// Body of apply, undo and discard requests.
#[derive(Debug, Deserialize)]
pub(super) struct FingerprintRequest {
    pub fingerprint: String,
}

/// Execution directory handed to the agent and its tests.
pub(super) struct Prepared {
    pub execution: PathBuf,
    /// Server-generated candidate identifier owning the worktree and journal.
    pub candidate_id: String,
}

fn parse_suite(raw: &str) -> Result<Suite, ApiError> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "node" => Ok(Suite::Node),
        "python" => Ok(Suite::Python),
        "cargo" => Ok(Suite::Cargo),
        _ => Err(ApiError::bad_request(
            "suite must be 'node', 'python' or 'cargo'",
        )),
    }
}

/// Translate workspace errors into stable HTTP responses.
pub(super) fn map_workspace_error(error: WorkspaceError) -> ApiError {
    match error {
        WorkspaceError::NotFound(message) => ApiError::not_found(message),
        WorkspaceError::Conflict(message)
        | WorkspaceError::InvalidState(message)
        | WorkspaceError::Unsupported(message)
        | WorkspaceError::Isolation(crate::workspace::IsolationError {
            reason: message, ..
        }) => ApiError(StatusCode::CONFLICT, message),
        WorkspaceError::Internal(error) => {
            eprintln!("navo: workspace error: {error:#}");
            ApiError::internal("Workspace operation failed.")
        }
    }
}

fn profile_available(state: &DesktopState, profile: &Profile) -> bool {
    if profile.engine == "api" {
        return crate::connections::get(&state.data_dir, &profile.connection_id)
            .ok()
            .is_some_and(|connection| {
                connection.enabled && (connection.auth_mode == "none" || connection.has_key)
            });
    }
    if state.mock {
        return true;
    }
    let program = match profile.engine.as_str() {
        "claude" => &state.hub.claude.program,
        "codex" => &state.hub.codex.program,
        _ => return false,
    };
    crate::config::locate(program).is_some()
        || (cfg!(windows)
            && Path::new(program).extension().is_none()
            && crate::config::locate(&format!("{program}.exe")).is_some())
}

fn is_environment_failure(record: &SessionRecord, reports: &[&crate::delivery::Check]) -> bool {
    let mut text = record
        .error
        .as_deref()
        .unwrap_or_default()
        .to_ascii_lowercase();
    for report in reports {
        if let Some(problem) = &report.problem {
            text.push(' ');
            text.push_str(&problem.to_ascii_lowercase());
        }
    }
    [
        "cannot launch test runner",
        "not found in path",
        "original tests unavailable",
        "original tests could not run",
        "no successful tests detected",
        "cannot isolate workspace",
        "cannot prepare isolated workspace",
    ]
    .iter()
    .any(|marker| text.contains(marker))
}

/// Convert one finished verified delivery into routing evidence.
fn routing_sample(record: &SessionRecord, workspace: &str, suite: Suite) -> Option<Sample> {
    if record.workspace != workspace {
        return None;
    }
    let plan = record.delivery?;
    if plan.check_only || plan.suite != suite {
        return None;
    }
    if record.status == SessionStatus::Cancelled {
        return None;
    }
    let reports: Vec<&crate::delivery::Check> = record
        .events
        .iter()
        .filter_map(|event| match event {
            CollaborationEvent::Delivery {
                report: Some(report),
                ..
            } => Some(report),
            _ => None,
        })
        .collect();
    // A run that never produced test evidence failed before verification.
    if reports.is_empty() || is_environment_failure(record, &reports) {
        return None;
    }
    let profile = record
        .assignment
        .as_ref()
        .map(|assignment| assignment.lead.id.clone())
        .unwrap_or_else(|| record.lead_agent.clone());
    let accepted =
        record.status == SessionStatus::Completed && reports.last().is_some_and(|r| r.passed);
    let duration_ms = record.updated_at_ms.saturating_sub(record.created_at_ms);
    let reported_tokens = record
        .usage
        .map(|[input, output]| input.saturating_add(output));
    Some(Sample {
        profile,
        role: Role::Lead,
        suite,
        accepted,
        duration_ms,
        reported_tokens,
    })
}

fn collect_samples<'a>(
    records: impl Iterator<Item = &'a SessionRecord>,
    workspace: &str,
    suite: Suite,
) -> Vec<Sample> {
    records
        .filter_map(|record| routing_sample(record, workspace, suite))
        .collect()
}

fn recommendation_for(
    state: &DesktopState,
    workspace: &str,
    suite: Suite,
) -> Result<Recommendation, ApiError> {
    let guard = state.sessions.registry.lock().unwrap();
    let registry = guard
        .as_ref()
        .map_err(|error| ApiError::internal(error.clone()))?;
    let profiles = registry.profiles.clone();
    drop(guard);
    let samples = {
        let history = state.sessions.lock();
        collect_samples(history.values(), workspace, suite)
    };
    Ok(routing::recommend(
        &profiles,
        &state.hub.lead_agent,
        |profile: &Profile| profile_available(state, profile),
        suite,
        &samples,
    ))
}

/// Canonicalize an existing path, or resolve a future child path against the
/// nearest existing parent so containment checks stay absolute.
fn absolute_canonical(path: &Path) -> PathBuf {
    if let Ok(canonical) = std::fs::canonicalize(path) {
        return canonical;
    }
    let absolute = if path.is_absolute() {
        path.to_path_buf()
    } else {
        std::env::current_dir()
            .map(|cwd| cwd.join(path))
            .unwrap_or_else(|_| path.to_path_buf())
    };
    let mut tail = Vec::new();
    let mut cursor = absolute.as_path();
    while let Some(parent) = cursor.parent() {
        if let Ok(canonical) = std::fs::canonicalize(parent) {
            let mut resolved = canonical;
            for part in tail.iter().rev() {
                resolved.push(part);
            }
            return resolved;
        }
        if let Some(name) = cursor.file_name() {
            tail.push(name.to_os_string());
        }
        cursor = parent;
    }
    absolute
}

fn worktrees_root(data_dir: &Path) -> PathBuf {
    data_dir.join("workspaces").join("worktrees")
}

/// Return only a drive or filesystem root label for `path`, never a private
/// directory path such as the user's temporary directory.
fn volume_label(path: &Path) -> Option<String> {
    let canonical = absolute_canonical(path);
    match canonical.components().next()? {
        std::path::Component::Prefix(prefix) => {
            let raw = prefix.as_os_str().to_string_lossy();
            // Strip the Windows verbatim prefix (`\\?\C:` becomes `C:`).
            let label = raw.strip_prefix(r"\\?\").unwrap_or(&raw);
            let label = label.trim_end_matches(|ch| ch == '\\' || ch == '/');
            (!label.is_empty()).then(|| label.to_owned())
        }
        std::path::Component::RootDir => Some("/".to_owned()),
        _ => None,
    }
}

/// Limiting free space across all reported volumes.
fn limiting_free_bytes(values: impl IntoIterator<Item = Option<u64>>) -> Option<u64> {
    values.into_iter().flatten().min()
}

fn managed_root_inside_project(data_dir: &Path, project: &Path) -> bool {
    let root = absolute_canonical(&data_dir.join("workspaces"));
    let project = absolute_canonical(project);
    root.starts_with(project)
}

fn managed_root_reason() -> String {
    "The Navo workspace directory is inside the project. Choose a data directory outside the project so isolated worktrees stay outside the working tree.".into()
}

/// GET /api/preflight?workspace=...&suite=node
pub(super) async fn preflight(
    State(state): State<DesktopState>,
    Query(query): Query<HashMap<String, String>>,
) -> Result<Json<Preflight>, ApiError> {
    let project = resolve_project(&state, query.get("workspace").map(Path::new))?;
    let suite = match query.get("suite") {
        Some(raw) => parse_suite(raw)?,
        None => return Err(ApiError::bad_request("suite query parameter is required")),
    };
    let workspace = project.display().to_string();
    let recommendation = recommendation_for(&state, &workspace, suite)?;
    let data_dir = state.data_dir.clone();
    let project_for_preview = project.clone();
    let mut preview = tokio::task::spawn_blocking(move || {
        WorkspaceManager::preview_isolation(&project_for_preview, suite)
    })
    .await
    .map_err(|error| ApiError::internal(error.to_string()))?
    .map_err(map_workspace_error)?;
    // The preview must point at the same managed directory that `create`
    // uses for this server instance, and must reject a data directory that
    // sits inside the project.
    preview.execution = worktrees_root(&data_dir).display().to_string();
    if managed_root_inside_project(&data_dir, &project) {
        preview.available = false;
        preview.reason = Some(managed_root_reason());
    }
    // Verification writes temporary files under the system temporary directory
    // as well as the managed data directory, so report the tighter bound.
    let temp_dir = std::env::temp_dir();
    let free_bytes = limiting_free_bytes([
        crate::delivery::targets::free_bytes(&data_dir),
        crate::delivery::targets::free_bytes(&temp_dir),
    ]);
    let temp_volume = volume_label(&temp_dir);
    Ok(Json(Preflight {
        available: preview.available,
        base_commit: preview.base_commit,
        dirty_paths: preview.dirty_paths,
        reason: preview.reason,
        execution: preview.execution,
        recommendation,
        free_bytes,
        temp_volume,
    }))
}

pub(super) fn session_isolated(
    state: &DesktopState,
    id: &str,
) -> Result<Option<SessionRecord>, ApiError> {
    let record = state
        .sessions
        .get(id)
        .ok_or_else(|| ApiError::not_found("session not found"))?;
    if !record.isolate || record.delivery.is_none() {
        return Ok(None);
    }
    Ok(Some(record))
}

/// GET /api/sessions/{id}/changes
pub(super) async fn changes(
    State(state): State<DesktopState>,
    AxumPath(id): AxumPath<String>,
) -> Result<Json<ChangesView>, ApiError> {
    let Some(record) = session_isolated(&state, &id)? else {
        return Err(ApiError::not_found("No candidate changes for this session"));
    };
    let project = resolve_project(&state, Some(Path::new(&record.workspace)))?;
    let view = tokio::task::spawn_blocking({
        let id = id.clone();
        let project = project.clone();
        move || WorkspaceManager::changes(&project, &id)
    })
    .await
    .map_err(|error| ApiError::internal(error.to_string()))?
    .map_err(map_workspace_error)?;
    match view {
        Some(changes) => {
            let view = to_changes_view(changes);
            Ok(Json(attach_attribution(view, &state.data_dir, &record.id)))
        }
        // The isolated session is still queued or preparing its worktree.
        None if matches!(
            record.status,
            SessionStatus::Queued | SessionStatus::Running
        ) =>
        {
            let base_commit = crate::workspace::discover_repository(&project)
                .map(|info| info.head)
                .unwrap_or_default();
            Ok(Json(ChangesView {
                status: if record.status == SessionStatus::Queued {
                    "preparing".into()
                } else {
                    "running".into()
                },
                base_commit,
                fingerprint: String::new(),
                diff: String::new(),
                files: Vec::new(),
                blocked_reasons: Vec::new(),
                diff_truncated: false,
                attribution: None,
                verification: None,
            }))
        }
        None => Err(ApiError::not_found("No candidate changes for this session")),
    }
}

pub(super) fn to_changes_view(changes: crate::workspace::WorkspaceChanges) -> ChangesView {
    ChangesView {
        status: changes.status,
        base_commit: changes.base_commit,
        fingerprint: changes.fingerprint,
        diff: changes.diff,
        files: changes
            .files
            .into_iter()
            .map(|file| ChangeFile {
                path: file.path,
                status: file.status,
                test: file.test,
                diff_truncated: file.diff_truncated,
            })
            .collect(),
        blocked_reasons: changes.blocked_reasons,
        diff_truncated: changes.diff_truncated,
        attribution: None,
        verification: changes.verification,
    }
}

/// Attach persisted attribution filtered to the candidate's actual changed
/// paths so dropped or stale contributor entries never receive credit.
pub(super) fn attach_attribution(
    mut view: ChangesView,
    data_dir: &Path,
    session_id: &str,
) -> ChangesView {
    let final_paths: Vec<String> = view.files.iter().map(|file| file.path.clone()).collect();
    match crate::delivery::attribution::load(data_dir, session_id, &final_paths) {
        Ok(contributors) if !contributors.is_empty() => {
            view.attribution = Some(AttributionView { contributors });
        }
        Ok(_) => {}
        Err(error) => {
            eprintln!("navo: could not load session attribution: {error:#}");
        }
    }
    view
}

pub(super) async fn action_permit(
    state: &DesktopState,
) -> Result<tokio::sync::SemaphorePermit<'_>, ApiError> {
    state.sessions.lane.try_acquire().map_err(|_| {
        ApiError(
            StatusCode::CONFLICT,
            "A task is still running. Wait for it to finish.".into(),
        )
    })
}

pub(super) fn action_project(state: &DesktopState, id: &str) -> Result<SessionRecord, ApiError> {
    let record = session_isolated(state, id)?
        .ok_or_else(|| ApiError::not_found("No candidate changes for this session"))?;
    resolve_project(state, Some(Path::new(&record.workspace)))?;
    Ok(record)
}

/// POST /api/sessions/{id}/apply
pub(super) async fn apply(
    State(state): State<DesktopState>,
    AxumPath(id): AxumPath<String>,
    Json(request): Json<FingerprintRequest>,
) -> Result<Json<ChangesView>, ApiError> {
    let _permit = action_permit(&state).await?;
    let record = action_project(&state, &id)?;
    let project = PathBuf::from(&record.workspace);
    tokio::task::spawn_blocking(move || {
        WorkspaceManager::apply(
            &project,
            ApplyRequest {
                session_id: id,
                candidate_id: None,
                reviewed_fingerprint: request.fingerprint,
            },
        )
    })
    .await
    .map_err(|error| ApiError::internal(error.to_string()))?
    .map_err(map_workspace_error)?;
    finish_changes(&record, &state.data_dir).await
}

/// POST /api/sessions/{id}/undo
pub(super) async fn undo(
    State(state): State<DesktopState>,
    AxumPath(id): AxumPath<String>,
    Json(request): Json<FingerprintRequest>,
) -> Result<Json<ChangesView>, ApiError> {
    let _permit = action_permit(&state).await?;
    let record = action_project(&state, &id)?;
    let project = PathBuf::from(&record.workspace);
    tokio::task::spawn_blocking(move || {
        WorkspaceManager::undo(
            &project,
            UndoRequest {
                session_id: id,
                candidate_id: None,
                reviewed_fingerprint: request.fingerprint,
            },
        )
    })
    .await
    .map_err(|error| ApiError::internal(error.to_string()))?
    .map_err(map_workspace_error)?;
    finish_changes(&record, &state.data_dir).await
}

/// POST /api/sessions/{id}/discard
pub(super) async fn discard(
    State(state): State<DesktopState>,
    AxumPath(id): AxumPath<String>,
    Json(request): Json<FingerprintRequest>,
) -> Result<Json<ChangesView>, ApiError> {
    let _permit = action_permit(&state).await?;
    let record = action_project(&state, &id)?;
    let project = PathBuf::from(&record.workspace);
    tokio::task::spawn_blocking(move || {
        WorkspaceManager::discard(&project, &id, None, &request.fingerprint)
    })
    .await
    .map_err(|error| ApiError::internal(error.to_string()))?
    .map_err(map_workspace_error)?;
    finish_changes(&record, &state.data_dir).await
}

async fn finish_changes(
    record: &SessionRecord,
    data_dir: &Path,
) -> Result<Json<ChangesView>, ApiError> {
    let project = PathBuf::from(&record.workspace);
    let id = record.id.clone();
    let view = tokio::task::spawn_blocking(move || WorkspaceManager::changes(&project, &id))
        .await
        .map_err(|error| ApiError::internal(error.to_string()))?
        .map_err(map_workspace_error)?
        .ok_or_else(|| ApiError::not_found("No candidate changes for this session"))?;
    let view = to_changes_view(view);
    Ok(Json(attach_attribution(view, data_dir, &record.id)))
}

/// Check isolation availability before accepting an isolated session and
/// require an explicit baseline choice when local test edits exist.
pub(super) fn check_available(
    data_dir: &Path,
    project: &Path,
    suite: Suite,
    new_baseline: bool,
) -> Result<(), ApiError> {
    if managed_root_inside_project(data_dir, project) {
        return Err(ApiError(StatusCode::CONFLICT, managed_root_reason()));
    }
    let repo = crate::workspace::discover_repository(project).map_err(map_workspace_error)?;
    let check = crate::workspace::inspect_uncommitted_tests(project, &repo.head, suite)
        .map_err(map_workspace_error)?;
    if check.requires_choice && !new_baseline {
        let paths: Vec<&str> = check
            .changes
            .iter()
            .map(|change| change.path.as_str())
            .collect();
        return Err(ApiError(
            StatusCode::CONFLICT,
            format!(
                "Uncommitted test changes differ from the base commit: {}. Confirm a new baseline or stop.",
                paths.join(", ")
            ),
        ));
    }
    Ok(())
}

/// Validate that a parent session still has a resumable candidate.
pub(super) fn ensure_resumable(
    _state: &DesktopState,
    parent: &SessionRecord,
) -> Result<(), ApiError> {
    let resumable = WorkspaceManager::resumable(&parent.workspace, &parent.id, None)
        .map_err(map_workspace_error)?;
    if !resumable {
        return Err(ApiError::bad_request(
            "Previous candidate cannot be resumed for repair",
        ));
    }
    Ok(())
}

/// Resolve the existing candidate worktree owned by `owner` for handoff repair
/// file approval. `WorkspaceManager::changes` validates the journal's session
/// ownership and project identity; the stored candidate id must also match.
pub(super) fn candidate_root(
    state: &DesktopState,
    owner: &SessionRecord,
) -> Result<PathBuf, ApiError> {
    let project = resolve_project(state, Some(Path::new(&owner.workspace)))?;
    let changes = WorkspaceManager::changes(&project, &owner.id)
        .map_err(map_workspace_error)?
        .ok_or_else(|| ApiError::not_found("Candidate workspace is no longer available"))?;
    if !owner.candidate_id.is_empty() && changes.candidate_id.to_string() != owner.candidate_id {
        return Err(ApiError::conflict(
            "Candidate workspace does not belong to this session",
        ));
    }
    let execution = changes.execution;
    if !execution.is_dir() {
        return Err(ApiError::not_found(
            "Candidate workspace is no longer available",
        ));
    }
    Ok(execution)
}

/// Prepare an isolated worktree for a queued session.
pub(super) fn prepare(
    data_dir: &Path,
    session_id: &str,
    project: &Path,
    suite: Suite,
    parent_id: Option<&str>,
    resume_candidate: bool,
) -> anyhow::Result<Prepared> {
    let workspace = WorkspaceManager::create(
        data_dir,
        CreateRequest {
            session_id: session_id.to_owned(),
            project: project.to_owned(),
            suite,
            parent_session_id: if resume_candidate {
                parent_id.map(str::to_owned)
            } else {
                None
            },
            resume_candidate,
        },
    )
    .map_err(|error| anyhow::anyhow!("{error}"))?;
    Ok(Prepared {
        execution: workspace.workspace.execution,
        candidate_id: workspace.workspace.candidate_id.to_string(),
    })
}

/// Derive acceptance input from the final delivery events of the latest
/// attempt. Current results come from the last current test report and
/// original results only from a real replay report following it. Unreplayed
/// original tests stay unknown instead of being assumed to pass.
pub(super) fn acceptance_input(events: &[CollaborationEvent]) -> AcceptanceInput {
    let original_test_digest = events.iter().rev().find_map(|event| match event {
        CollaborationEvent::TestBaseline { digest, .. } if !digest.is_empty() => {
            Some(digest.clone())
        }
        _ => None,
    });
    let latest_attempt = events.iter().rev().find_map(|event| match event {
        CollaborationEvent::Delivery { attempt, .. } => Some(*attempt),
        _ => None,
    });
    let mut input = AcceptanceInput {
        current_tests_passed: false,
        original_tests_passed: None,
        original_replay_required: false,
        original_test_digest,
    };
    let Some(attempt) = latest_attempt else {
        return input;
    };

    let mut current: Option<(usize, &Check)> = None;
    for (index, event) in events.iter().enumerate() {
        if let CollaborationEvent::Delivery {
            attempt: event_attempt,
            phase,
            report: Some(report),
        } = event
        {
            if *event_attempt != attempt {
                continue;
            }
            let is_current = match &report.original {
                Some(original) => !original.replay,
                None => phase.as_str() == "tested" || phase.as_str() == "retest",
            };
            if is_current {
                current = Some((index, report));
            }
        }
    }
    let Some((current_index, current_report)) = current else {
        return input;
    };

    let mut replay: Option<&Check> = None;
    for event in events.iter().skip(current_index + 1) {
        if let CollaborationEvent::Delivery {
            attempt: event_attempt,
            phase,
            report: Some(report),
        } = event
        {
            if *event_attempt != attempt {
                continue;
            }
            let is_replay = match &report.original {
                Some(original) => original.replay,
                None => phase.as_str() == "replayed",
            };
            if is_replay {
                replay = Some(report);
            }
        }
    }

    let comparison = current_report.original.as_ref();
    let replay_required = replay.is_some()
        || comparison.is_some_and(|original| original.changed > 0 || original.removed > 0);
    input.current_tests_passed = current_report.passed;
    input.original_tests_passed = replay.map(|report| report.passed);
    input.original_replay_required = replay_required;
    input
}

/// Record the acceptance outcome and build the reviewable candidate patch.
pub(super) fn finish(
    data_dir: &Path,
    session_id: &str,
    accepted: bool,
    input: AcceptanceInput,
) -> anyhow::Result<()> {
    WorkspaceManager::finish_run(data_dir, session_id, accepted, input)
        .map_err(|error| anyhow::anyhow!("{error}"))
}

/// Mark an interrupted isolated candidate as blocked so it can be reviewed
/// or discarded without claiming a running task.
pub(super) fn settle(data_dir: &Path, session_id: &str) {
    if let Err(error) = WorkspaceManager::cancel_run(data_dir, session_id) {
        eprintln!("navo: could not settle interrupted candidate: {error}");
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn record(events: Vec<serde_json::Value>) -> SessionRecord {
        serde_json::from_value(json!({
            "id": "s1", "task": "Fix", "status": "failed",
            "workspace": "C:/repo", "created_at_ms": 10, "updated_at_ms": 20,
            "run_dir": null, "transcript_path": null, "output": null, "error": null,
            "events": events
        }))
        .unwrap()
    }

    fn delivery(phase: &str, passed: bool, replay: bool) -> serde_json::Value {
        json!({
            "type": "delivery", "attempt": 1, "phase": phase,
            "report": {
                "command": "node --test", "exit_code": if passed { 0 } else { 1 },
                "duration_ms": 5, "passed": passed, "tests": 3, "log": "",
                "problem": if passed { serde_json::Value::Null } else { json!("failed") },
                "original": {
                    "files": 3, "changed": if replay { 1 } else { 0 },
                    "removed": 0, "paths": [], "replay": replay
                }
            }
        })
    }

    #[test]
    fn routing_samples_exclude_environment_failures_and_other_suites() {
        let mut passed = record(vec![
            delivery("tested", true, false),
            json!({"type":"finished","output":"done"}),
        ]);
        passed.status = SessionStatus::Completed;
        passed.assignment = Some(
            serde_json::from_value(json!({
                "lead": {"id":"codex","name":"Codex","engine":"codex","model":"","instructions":"","enabled":true},
                "reviewer": null, "workflow": null
            }))
            .unwrap(),
        );
        passed.delivery = Some(crate::delivery::Plan {
            suite: Suite::Node,
            repairs: 0,
            check_only: false,
        });
        passed.usage = Some([100, 20]);
        let sample = routing_sample(&passed, "C:/repo", Suite::Node).unwrap();
        assert_eq!(sample.profile, "codex");
        assert!(sample.accepted);
        assert_eq!(sample.duration_ms, 10);
        assert_eq!(sample.reported_tokens, Some(120));
        assert!(routing_sample(&passed, "C:/repo", Suite::Python).is_none());
        assert!(routing_sample(&passed, "C:/other", Suite::Node).is_none());

        let mut check = passed.clone();
        check.delivery = Some(crate::delivery::Plan {
            suite: Suite::Node,
            repairs: 0,
            check_only: true,
        });
        assert!(routing_sample(&check, "C:/repo", Suite::Node).is_none());

        let mut cancelled = passed.clone();
        cancelled.status = SessionStatus::Cancelled;
        assert!(routing_sample(&cancelled, "C:/repo", Suite::Node).is_none());

        let mut broken = passed.clone();
        broken.status = SessionStatus::Failed;
        broken.error = Some("Original tests unavailable. Restore the original tests".into());
        assert!(routing_sample(&broken, "C:/repo", Suite::Node).is_none());

        let mut prep = passed.clone();
        prep.error = None;
        prep.events = vec![CollaborationEvent::Delivery {
            attempt: 1,
            phase: "blocked".into(),
            report: Some(crate::delivery::Check {
                original: None,
                diagnostic: Default::default(),
                command: "node --test".into(),
                exit_code: None,
                duration_ms: 0,
                passed: false,
                tests: 0,
                log: String::new(),
                problem: Some("Unknown problem".into()),
            }),
        }];
        // A blocked report is a failed delivery unless it names an
        // environment-preparation problem.
        assert!(routing_sample(&prep, "C:/repo", Suite::Node).is_some());
    }

    fn report_event(
        attempt: u8,
        phase: &str,
        passed: bool,
        changed: u64,
        replay: bool,
    ) -> serde_json::Value {
        json!({
            "type": "delivery", "attempt": attempt, "phase": phase,
            "report": {
                "command": "node --test", "exit_code": if passed { 0 } else { 1 },
                "duration_ms": 5, "passed": passed, "tests": 3, "log": "",
                "problem": if passed { serde_json::Value::Null } else { json!("failed") },
                "original": {
                    "files": 3, "changed": changed,
                    "removed": 0, "paths": [], "replay": replay
                }
            }
        })
    }

    fn baseline_event(digest: &str, files: usize) -> serde_json::Value {
        json!({"type": "test_baseline", "digest": digest, "files": files})
    }

    fn parse_events(values: Vec<serde_json::Value>) -> Vec<CollaborationEvent> {
        values
            .into_iter()
            .map(|value| serde_json::from_value(value).unwrap())
            .collect()
    }

    #[test]
    fn acceptance_input_pairs_current_and_original_reports_without_synthesis() {
        let events = parse_events(vec![
            baseline_event("real-digest", 2),
            report_event(1, "tested", true, 1, false),
            report_event(1, "replayed", false, 1, true),
        ]);
        let input = acceptance_input(&events);
        assert!(input.current_tests_passed);
        assert_eq!(input.original_tests_passed, Some(false));
        assert!(input.original_replay_required);
        assert_eq!(input.original_test_digest.as_deref(), Some("real-digest"));

        // Unchanged original tests are never replayed and must remain unknown.
        let unchanged = parse_events(vec![
            baseline_event("real-digest", 2),
            report_event(1, "tested", true, 0, false),
        ]);
        let input = acceptance_input(&unchanged);
        assert!(input.current_tests_passed);
        assert_eq!(input.original_tests_passed, None);
        assert!(!input.original_replay_required);
        assert_eq!(input.original_test_digest.as_deref(), Some("real-digest"));

        // A changed original test without a replay report requires replay but
        // still has no original result.
        let missing_replay = parse_events(vec![
            baseline_event("real-digest", 2),
            report_event(1, "tested", true, 1, false),
        ]);
        let input = acceptance_input(&missing_replay);
        assert!(input.current_tests_passed);
        assert_eq!(input.original_tests_passed, None);
        assert!(input.original_replay_required);

        // Failed current tests keep their accurate result and no replay.
        let current_failed = parse_events(vec![
            baseline_event("real-digest", 2),
            report_event(1, "tested", false, 1, false),
        ]);
        let input = acceptance_input(&current_failed);
        assert!(!input.current_tests_passed);
        assert_eq!(input.original_tests_passed, None);
        assert!(input.original_replay_required);
    }

    #[test]
    fn acceptance_input_ignores_stale_attempts_and_uses_the_final_retest_pair() {
        let events = parse_events(vec![
            baseline_event("digest", 2),
            report_event(1, "tested", true, 0, false),
            json!({"type": "delivery", "attempt": 2, "phase": "implement", "report": null}),
        ]);
        let input = acceptance_input(&events);
        assert!(!input.current_tests_passed);
        assert_eq!(input.original_tests_passed, None);
        assert!(!input.original_replay_required);
        assert_eq!(input.original_test_digest.as_deref(), Some("digest"));

        // The reviewer retest is the final verification for the attempt.
        let retested = parse_events(vec![
            baseline_event("digest", 2),
            report_event(1, "tested", true, 0, false),
            report_event(1, "tested", true, 1, false),
            report_event(1, "replayed", false, 1, true),
        ]);
        let input = acceptance_input(&retested);
        assert!(input.current_tests_passed);
        assert_eq!(input.original_tests_passed, Some(false));
        assert!(input.original_replay_required);
    }

    #[test]
    fn changes_view_preserves_diff_truncation_flags() {
        let changes: crate::workspace::WorkspaceChanges = serde_json::from_value(json!({
            "status": "review_ready",
            "base_commit": "abc",
            "fingerprint": "fp",
            "diff": "preview",
            "files": [{
                "path": "a.js", "status": "modified", "test": false,
                "diff": "preview", "diff_truncated": true
            }],
            "blocked_reasons": [],
            "candidate_id": "00000000-0000-0000-0000-000000000001",
            "project": "C:/repo",
            "execution": "C:/exec",
            "state": "review_ready",
            "can_apply": true,
            "can_undo": false,
            "can_discard": true,
            "manual_inspection_required": false,
            "patch_bytes": 7,
            "diff_truncated": true
        }))
        .unwrap();
        let view = to_changes_view(changes);
        assert!(view.diff_truncated);
        assert!(view.files[0].diff_truncated);
    }

    fn changes_with_files(files: &[&str]) -> crate::workspace::WorkspaceChanges {
        let files: Vec<serde_json::Value> = files
            .iter()
            .map(|path| {
                json!({
                    "path": path, "status": "modified", "test": false,
                    "diff": "preview", "diff_truncated": false
                })
            })
            .collect();
        serde_json::from_value(json!({
            "status": "review_ready",
            "base_commit": "abc",
            "fingerprint": "fp",
            "diff": "preview",
            "files": files,
            "blocked_reasons": [],
            "candidate_id": "00000000-0000-0000-0000-000000000001",
            "project": "C:/repo",
            "execution": "C:/exec",
            "state": "review_ready",
            "can_apply": true,
            "can_undo": false,
            "can_discard": true,
            "manual_inspection_required": false,
            "patch_bytes": 7,
            "diff_truncated": false
        }))
        .unwrap()
    }

    #[test]
    fn changes_view_attribution_filters_to_final_actual_paths() {
        let data = tempfile::tempdir().unwrap();
        let session_id = "session-attribution";
        let final_paths = vec![
            "shipping.js".to_string(),
            "cart.js".to_string(),
            "dropped.js".to_string(),
        ];
        let contributors = BTreeMap::from([
            ("shipping.js".to_string(), vec!["w1".to_string()]),
            ("cart.js".to_string(), vec!["w2".to_string()]),
            ("dropped.js".to_string(), vec!["w1".to_string()]),
        ]);
        crate::delivery::attribution::persist(data.path(), session_id, &final_paths, &contributors)
            .unwrap();

        let view = to_changes_view(changes_with_files(&["shipping.js", "cart.js"]));
        let view = attach_attribution(view, data.path(), session_id);
        let attribution = view.attribution.expect("attribution must be attached");
        assert_eq!(attribution.contributors.len(), 2);
        assert_eq!(
            attribution.contributors.get("shipping.js"),
            Some(&vec!["w1".to_string()])
        );
        assert_eq!(
            attribution.contributors.get("cart.js"),
            Some(&vec!["w2".to_string()])
        );
        assert!(!attribution.contributors.contains_key("dropped.js"));

        // A path absent from the final candidate changes gets no credit.
        let partial = to_changes_view(changes_with_files(&["shipping.js"]));
        let partial = attach_attribution(partial, data.path(), session_id);
        let attribution = partial.attribution.expect("attribution must be attached");
        assert_eq!(attribution.contributors.len(), 1);
        assert!(attribution.contributors.contains_key("shipping.js"));

        // Sessions without a record keep attribution omitted.
        let missing = to_changes_view(changes_with_files(&["shipping.js"]));
        let missing = attach_attribution(missing, data.path(), "session-missing");
        assert!(missing.attribution.is_none());
    }
}
