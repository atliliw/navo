//! Navo desktop API, session persistence and task scheduling.
//!
//! Session records track individual runs. The history index determines the
//! order of turns, while the workspace lane controls when a run may execute.

mod assets;
#[cfg(all(windows, feature = "desktop"))]
pub mod desktop;
mod example;
mod files;
mod history;
#[cfg(windows)]
mod originals;
mod recall;
pub use recall::{Excerpt, Selection};

pub use files::FileEntry;

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{SystemTime, UNIX_EPOCH};

use anyhow::{anyhow, Context, Result};
use axum::extract::{Path as AxumPath, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use serde::{Deserialize, Serialize};
use serde_json::json;
use tokio::net::TcpListener;

use self::history::History;
use crate::config::HubConfig;
use crate::orchestrator::{run_task_observed, CollaborationEvent, EventSink};
use crate::registry::{Assignment, Registry};
use crate::server::build_server;

const MAX_SESSION_TASK_CHARS: usize = 32 * 1024;

/// Session lifecycle status.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum SessionStatus {
    /// Collaboration is starting or running.
    Running,
    Queued,
    Cancelled,
    /// Collaboration produced a final answer.
    Completed,
    /// Collaboration failed (timeout, CLI error, ...).
    Failed,
}

/// Persisted session record shown in the desktop UI.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SessionRecord {
    /// Session id.
    pub id: String,
    /// Original user task.
    pub task: String,
    /// Current status.
    pub status: SessionStatus,
    /// Creation time (Unix ms).
    pub created_at_ms: u64,
    /// Last update time (Unix ms).
    pub updated_at_ms: u64,
    /// Shared workspace path.
    pub workspace: String,
    /// Run directory once known.
    pub run_dir: Option<String>,
    /// Transcript path once known.
    pub transcript_path: Option<String>,
    /// Final answer.
    pub output: Option<String>,
    /// Failure message.
    pub error: Option<String>,
    /// Primary (lead) agent for this session.
    #[serde(default = "default_lead_agent")]
    pub lead_agent: String,
    /// Whether the other agent reviews in this session.
    #[serde(default = "default_peer_review")]
    pub peer_review: bool,
    /// Ordered progress events for live rendering.
    pub events: Vec<CollaborationEvent>,
    /// Project references explicitly attached to this request.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub references: Vec<Excerpt>,
    #[serde(default)]
    pub parent_id: Option<String>,
    #[serde(skip_deserializing, default)]
    pub live: String,
    #[serde(default)]
    pub assignment: Option<Assignment>,
    #[serde(default)]
    pub delivery: Option<crate::delivery::Plan>,
    #[serde(default)]
    pub usage: Option<[u64; 2]>,
}

fn default_lead_agent() -> String {
    "claude".to_string()
}

fn default_peer_review() -> bool {
    true
}

/// Lightweight session entry for the sidebar.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SessionSummary {
    #[serde(default)]
    pub reference_count: usize,
    /// Small summary only. Full runner logs are fetched on demand.
    #[serde(default)]
    pub last_check: Option<CheckSummary>,
    /// Previous turn in the same conversation.
    #[serde(default)]
    pub parent_id: Option<String>,
    /// Session id.
    pub id: String,
    /// Original task.
    pub task: String,
    /// Current status.
    pub status: SessionStatus,
    /// Creation time (Unix ms).
    pub created_at_ms: u64,
    /// Last update time (Unix ms).
    pub updated_at_ms: u64,
    /// Final answer when completed.
    pub output: Option<String>,
    /// Agent currently executing a turn (only while running).
    pub active_agent: Option<String>,
    /// Agents that have participated in this session, in first-seen order.
    pub agents: Vec<String>,
    pub lead_id: String,
    #[serde(default)]
    pub lead_engine: String,
    #[serde(default)]
    pub error: Option<String>,
    pub lead_name: String,
    pub reviewer_id: Option<String>,
    pub reviewer_name: Option<String>,
    pub workflow_name: Option<String>,
    pub turns: usize,
    pub phase: Option<String>,
    pub attempt: Option<u8>,
    #[serde(default)]
    pub delivery: Option<crate::delivery::Plan>,
    pub usage: Option<[u64; 2]>,
    pub workspace: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CheckSummary {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub original: Option<Box<crate::delivery::Comparison>>,
    pub tests: u64,
    pub passed: bool,
    pub diagnostic: crate::delivery::Diagnostic,
}

/// Derive the currently running agent (if any) from ordered progress events.
pub fn active_agent_from_events(events: &[CollaborationEvent]) -> Option<String> {
    let mut active: Option<(usize, String)> = None;
    for event in events {
        match event {
            CollaborationEvent::TurnStarted { turn, agent, .. } => {
                active = Some((*turn, agent.clone()));
            }
            CollaborationEvent::TurnFinished { turn, .. } => {
                if active.as_ref().map(|(active_turn, _)| *active_turn) == Some(*turn) {
                    active = None;
                }
            }
            CollaborationEvent::Failed { .. } => active = None,
            _ => {}
        }
    }
    active.map(|(_, agent)| agent)
}

/// Collect the distinct agents that ran in first-seen order.
pub fn agents_from_events(events: &[CollaborationEvent]) -> Vec<String> {
    let mut agents = Vec::new();
    for event in events {
        if let CollaborationEvent::TurnStarted { agent, .. } = event {
            if !agents.contains(agent) {
                agents.push(agent.clone());
            }
        }
    }
    agents
}

/// Shared state for HTTP handlers.
#[derive(Clone)]
pub struct DesktopState {
    /// Hub configuration used for new tasks.
    pub hub: HubConfig,
    /// Directory storing session JSON files.
    pub data_dir: PathBuf,
    /// Whether mock agents are configured.
    pub mock: bool,
    /// In-memory sessions backed by JSON files.
    pub sessions: Arc<SessionStore>,
}

/// Thread-safe session store persisting one JSON file per session.
pub struct SessionStore {
    baselines: crate::delivery::Baselines,
    data_dir: PathBuf,
    projects: crate::projects::Projects,
    registry: Mutex<Result<Registry, String>>,
    lane: tokio::sync::Semaphore,
    stops: Mutex<HashMap<String, tokio::sync::oneshot::Sender<()>>>,
    sessions: Mutex<History>,
}

impl SessionStore {
    /// Load existing sessions from `<data_dir>/sessions/`.
    pub fn load(data_dir: PathBuf) -> Arc<Self> {
        let sessions_dir = data_dir.join("sessions");
        let mut sessions = HashMap::new();
        if let Ok(entries) = std::fs::read_dir(&sessions_dir) {
            for entry in entries.flatten() {
                let path = entry.path();
                if path.extension().and_then(|e| e.to_str()) != Some("json") {
                    continue;
                }
                if let Ok(text) = std::fs::read_to_string(&path) {
                    if let Ok(mut record) = serde_json::from_str::<SessionRecord>(&text) {
                        // Old runs saved the runner log before diagnostics existed.
                        if let Some(plan) = record.delivery {
                            for event in &mut record.events {
                                if let CollaborationEvent::Delivery {
                                    report: Some(report),
                                    ..
                                } = event
                                {
                                    report.restore_diagnostic(plan.suite);
                                }
                            }
                        }
                        if matches!(
                            record.status,
                            SessionStatus::Running | SessionStatus::Queued
                        ) {
                            record.status = SessionStatus::Failed;
                            record.error = Some("Service interrupted before completion".into());
                        }
                        sessions.insert(record.id.clone(), record);
                    }
                }
            }
        }
        Arc::new(Self {
            baselines: crate::delivery::Baselines::desktop(&data_dir),
            projects: crate::projects::Projects::new(&data_dir),
            registry: Mutex::new(Registry::load(&data_dir)),
            data_dir,
            lane: tokio::sync::Semaphore::new(1),
            stops: Mutex::new(HashMap::new()),
            sessions: Mutex::new(History::restore(sessions)),
        })
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, History> {
        self.sessions.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn persist(&self, record: &SessionRecord) {
        let dir = self.data_dir.join("sessions");
        if let Err(err) = std::fs::create_dir_all(&dir) {
            eprintln!(
                "navo: failed to create session dir {}: {err}",
                dir.display()
            );
            return;
        }
        let target = dir.join(format!("{}.json", record.id));
        let temp = dir.join(format!(".{}.tmp", record.id));
        match serde_json::to_vec_pretty(record) {
            Ok(bytes) => {
                if let Err(err) =
                    std::fs::write(&temp, bytes).and_then(|_| std::fs::rename(&temp, &target))
                {
                    eprintln!("navo: failed to persist session {}: {err}", record.id);
                }
            }
            Err(err) => eprintln!("navo: failed to serialize session {}: {err}", record.id),
        }
    }

    /// Publish the new turn and its cancellation handle together. The worker
    /// starts only after this returns, so the initial write can run unlocked.
    fn append(
        &self,
        record: &mut SessionRecord,
        stop: tokio::sync::oneshot::Sender<()>,
    ) -> Result<Option<String>, ApiError> {
        let wait_for = {
            let mut history = self.lock();
            let wait_for = history.append(record)?;
            self.stops.lock().unwrap().insert(record.id.clone(), stop);
            wait_for
        };
        self.persist(record);
        Ok(wait_for)
    }

    /// Clone one session.
    pub fn get(&self, id: &str) -> Option<SessionRecord> {
        self.lock().get(id).cloned()
    }

    /// List summaries, newest first.
    pub fn list(&self) -> Vec<SessionSummary> {
        let mut items: Vec<SessionSummary> = self
            .lock()
            .values()
            .map(|record| {
                let a = record.assignment.as_ref();
                let reviewer = a.and_then(|a| a.reviewer.as_ref());
                let (other, other_name) = if record.lead_agent == "claude" {
                    ("codex", "Codex")
                } else {
                    ("claude", "Claude Code")
                };
                SessionSummary {
                    last_check: record.events.iter().rev().find_map(|event| match event {
                        CollaborationEvent::Delivery {
                            report: Some(r), ..
                        } => Some(CheckSummary {
                            original: r.original.clone(),
                            tests: r.tests,
                            passed: r.passed,
                            diagnostic: r.diagnostic.clone(),
                        }),
                        _ => None,
                    }),
                    reference_count: record.references.len(),
                    parent_id: record.parent_id.clone(),
                    lead_engine: record.lead_agent.clone(),
                    error: record.error.clone(),
                    lead_id: a.map_or_else(|| record.lead_agent.clone(), |a| a.lead.id.clone()),
                    lead_name: a.map_or_else(
                        || {
                            if record.lead_agent == "navo" {
                                "Navo".into()
                            } else if record.lead_agent == "claude" {
                                "Claude Code".into()
                            } else {
                                "Codex".into()
                            }
                        },
                        |a| a.lead.name.clone(),
                    ),
                    reviewer_id: record
                        .peer_review
                        .then(|| reviewer.map_or_else(|| other.to_string(), |p| p.id.clone())),
                    reviewer_name: record.peer_review.then(|| {
                        reviewer.map_or_else(|| other_name.to_string(), |p| p.name.clone())
                    }),
                    workflow_name: a.and_then(|a| a.workflow.as_ref().map(|f| f.name.clone())),
                    turns: record
                        .events
                        .iter()
                        .filter(|e| matches!(e, CollaborationEvent::TurnFinished { .. }))
                        .count(),
                    usage: record.usage,
                    delivery: record.delivery,
                    phase: record.events.iter().rev().find_map(|e| {
                        if let CollaborationEvent::Delivery { phase, .. } = e {
                            Some(phase.clone())
                        } else {
                            None
                        }
                    }),
                    attempt: record.events.iter().rev().find_map(|e| {
                        if let CollaborationEvent::Delivery { attempt, .. } = e {
                            Some(*attempt)
                        } else {
                            None
                        }
                    }),
                    workspace: record.workspace.clone(),
                    id: record.id.clone(),
                    task: record.task.clone(),
                    status: record.status.clone(),
                    created_at_ms: record.created_at_ms,
                    updated_at_ms: record.updated_at_ms,
                    output: record.output.clone(),
                    active_agent: if record.status == SessionStatus::Running {
                        active_agent_from_events(&record.events)
                    } else {
                        None
                    },
                    agents: agents_from_events(&record.events),
                }
            })
            .collect();
        items.sort_by(|a, b| {
            b.updated_at_ms
                .cmp(&a.updated_at_ms)
                .then_with(|| b.created_at_ms.cmp(&a.created_at_ms))
        });
        items
    }

    /// Apply a progress event to a session and persist it.
    pub fn apply_event(&self, id: &str, event: CollaborationEvent) {
        let updated = {
            let mut map = self.lock();
            let Some(record) = map.get_mut(id) else {
                return;
            };
            record.live.clear();
            match &event {
                CollaborationEvent::RunStarted {
                    run_dir,
                    transcript_path,
                } => {
                    record.run_dir = Some(run_dir.clone());
                    record.transcript_path = Some(transcript_path.clone());
                }
                CollaborationEvent::Finished { output } => {
                    record.status = SessionStatus::Completed;
                    record.output = Some(output.clone());
                    record.error = None;
                }
                CollaborationEvent::Failed { error } => {
                    record.status = SessionStatus::Failed;
                    record.error = Some(error.clone());
                }
                _ => {}
            }
            record.events.push(event);
            record.updated_at_ms = now_ms();
            record.clone()
        };
        self.persist(&updated);
    }

    /// Mark a session failed if it was not already finalized.
    pub fn mark_failed_if_running(&self, id: &str, error: String) {
        let updated = {
            let mut map = self.lock();
            let Some(record) = map.get_mut(id) else {
                return;
            };
            if matches!(
                record.status,
                SessionStatus::Running | SessionStatus::Queued
            ) {
                record.status = SessionStatus::Failed;
                record.error = Some(error.clone());
                record.events.push(CollaborationEvent::Failed { error });
                record.updated_at_ms = now_ms();
            }
            record.clone()
        };
        self.persist(&updated);
    }
}

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

/// Request body for creating a session.
#[derive(Debug, Deserialize)]
pub struct CreateSessionRequest {
    #[serde(default)]
    pub references: Vec<Selection>,
    /// Task text.
    pub task: String,
    /// Optional primary agent override: `claude` or `codex`.
    #[serde(default)]
    pub lead_agent: Option<String>,
    /// Optional peer-review toggle; false runs only the primary agent.
    #[serde(default)]
    pub peer_review: Option<bool>,
    pub profile_id: Option<String>,
    pub reviewer_id: Option<String>,
    pub workflow_id: Option<String>,
    pub revision: Option<u64>,
    pub project: Option<PathBuf>,
    pub delivery: Option<crate::delivery::Plan>,
    pub parent_id: Option<String>,
}

/// API error response.
#[derive(Debug)]
pub struct ApiError(StatusCode, String);

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        (self.0, Json(json!({ "error": self.1 }))).into_response()
    }
}

impl ApiError {
    fn bad_request(message: impl Into<String>) -> Self {
        Self(StatusCode::BAD_REQUEST, message.into())
    }
    fn not_found(message: impl Into<String>) -> Self {
        Self(StatusCode::NOT_FOUND, message.into())
    }
    fn internal(message: impl Into<String>) -> Self {
        Self(StatusCode::INTERNAL_SERVER_ERROR, message.into())
    }
}

/// Build the axum router (HTML assets + JSON API).
pub fn build_router(state: DesktopState) -> Router {
    let router = assets::routes();
    #[cfg(windows)]
    let router = router.route(
        "/api/originals",
        get(originals::list).post(originals::update),
    );
    router
        .route("/api/config", get(get_config))
        .route("/api/example", post(example::run))
        .route("/api/projects", get(projects))
        .route("/api/projects/pick", post(pick_project))
        .route("/api/projects/remove", post(remove_project))
        .route("/api/memory/search", post(recall::search))
        .route("/api/registry", get(registry).post(save_registry))
        .route("/api/sessions", get(list_sessions).post(create_session))
        .route("/api/sessions/{id}/cancel", post(cancel_session))
        .route("/api/sessions/{id}", get(get_session))
        .route("/api/sessions/{id}/files", get(files::list_files))
        .route("/api/sessions/{id}/file", get(files::read_file))
        .route("/api/sessions/{id}/transcript", get(files::read_transcript))
        .route("/api/shutdown", post(shutdown))
        .with_state(state)
}

async fn cancel_session(
    State(state): State<DesktopState>,
    AxumPath(id): AxumPath<String>,
) -> Result<StatusCode, ApiError> {
    let tx = state
        .sessions
        .stops
        .lock()
        .unwrap()
        .remove(&id)
        .ok_or_else(|| ApiError(StatusCode::CONFLICT, "Task is no longer active".into()))?;
    let _ = tx.send(());
    Ok(StatusCode::ACCEPTED)
}

async fn shutdown(State(state): State<DesktopState>) -> Result<Json<serde_json::Value>, ApiError> {
    if state
        .sessions
        .lock()
        .values()
        .any(|s| matches!(s.status, SessionStatus::Running | SessionStatus::Queued))
    {
        return Err(ApiError(
            StatusCode::CONFLICT,
            "Stop active tasks first".into(),
        ));
    }
    tokio::spawn(async {
        tokio::time::sleep(std::time::Duration::from_millis(120)).await;
        std::process::exit(0);
    });
    Ok(Json(json!({ "ok": true })))
}

async fn registry(State(state): State<DesktopState>) -> Result<Json<Registry>, ApiError> {
    state
        .sessions
        .registry
        .lock()
        .unwrap()
        .clone()
        .map(Json)
        .map_err(ApiError::internal)
}
async fn save_registry(
    State(state): State<DesktopState>,
    Json(mut next): Json<Registry>,
) -> Result<Json<Registry>, ApiError> {
    let mut guard = state.sessions.registry.lock().unwrap();
    let current = guard.as_mut().map_err(|e| ApiError::internal(e.clone()))?;
    if current.revision != next.revision {
        return Err(ApiError(
            StatusCode::CONFLICT,
            "Configuration changed. Reload before editing.".into(),
        ));
    }
    next.validate().map_err(ApiError::bad_request)?;
    next.revision += 1;
    next.save(&state.data_dir)
        .map_err(|e| ApiError::internal(e.to_string()))?;
    *current = next.clone();
    Ok(Json(next))
}

async fn projects(State(state): State<DesktopState>) -> Result<Json<Vec<PathBuf>>, ApiError> {
    state
        .sessions
        .projects
        .list(&state.hub.workspace)
        .map(Json)
        .map_err(|e| ApiError::internal(e.to_string()))
}
async fn pick_project(
    State(state): State<DesktopState>,
    Json(body): Json<serde_json::Value>,
) -> Result<Json<Option<PathBuf>>, ApiError> {
    let projects = &state.sessions.projects;
    let _permit = projects
        .picker
        .try_acquire()
        .map_err(|_| ApiError::bad_request("Folder picker already open"))?;
    let current = resolve_project(
        &state,
        body.get("project").and_then(|p| p.as_str()).map(Path::new),
    )
    .unwrap_or_else(|_| state.hub.workspace.clone());
    let path = crate::projects::pick(
        crate::projects::browse_from(&current),
        body["locale"].as_str() == Some("zh-CN"),
    )
    .await
    .map_err(|e| ApiError::internal(e.to_string()))?;
    path.map(|p| projects.update(&state.hub.workspace, &p, false))
        .transpose()
        .map(Json)
        .map_err(|e| ApiError::internal(e.to_string()))
}
#[derive(Deserialize)]
struct Folder {
    project: PathBuf,
}
async fn remove_project(
    State(state): State<DesktopState>,
    Json(folder): Json<Folder>,
) -> Result<Json<PathBuf>, ApiError> {
    state
        .sessions
        .projects
        .update(&state.hub.workspace, &folder.project, true)
        .map(Json)
        .map_err(|e| ApiError::bad_request(e.to_string()))
}
fn resolve_project(state: &DesktopState, path: Option<&Path>) -> Result<PathBuf, ApiError> {
    state
        .sessions
        .projects
        .resolve(&state.hub.workspace, path)
        .map_err(|e| ApiError::bad_request(e.to_string()))
}
async fn get_config(State(state): State<DesktopState>) -> Json<serde_json::Value> {
    let available = |program: &str| {
        state.mock
            || crate::config::locate(program).is_some()
            || (cfg!(windows)
                && std::path::Path::new(program).extension().is_none()
                && crate::config::locate(&format!("{program}.exe")).is_some())
    };
    Json(json!({
        "app":"navo",
        "can_keep_originals": cfg!(windows),
        "pilot": cfg!(feature = "pilot"),
        "tools": {
            "claude": available(&state.hub.claude.program),
            "codex": available(&state.hub.codex.program),
            "node": crate::delivery::executable("node").is_ok(),
            "python": crate::delivery::executable("python").is_ok(),
            "cargo": crate::delivery::executable("cargo").is_ok(),
        },
        "workspace": state.hub.workspace.display().to_string(),
        "mock": state.mock,
        "max_rounds": state.hub.max_rounds,
        "lead_agent": state.hub.lead_agent,
        "peer_review": state.hub.peer_review,
        "turn_timeout_secs": state.hub.turn_timeout.as_secs(),
        "claude_program": state.hub.claude.program,
        "codex_program": state.hub.codex.program,
    }))
}

async fn list_sessions(State(state): State<DesktopState>) -> Json<Vec<SessionSummary>> {
    Json(state.sessions.list())
}

async fn create_session(
    State(state): State<DesktopState>,
    Json(request): Json<CreateSessionRequest>,
) -> Result<(StatusCode, Json<SessionRecord>), ApiError> {
    let plan = request.delivery;
    let check_only = plan.is_some_and(|p| p.check_only);
    if check_only
        && (plan.is_some_and(|p| p.repairs != 0)
            || !request.references.is_empty()
            || request.peer_review == Some(true)
            || request.workflow_id.is_some())
    {
        return Err(ApiError::bad_request(
            "Local tests cannot use agents, repairs or references",
        ));
    }
    if plan.is_some_and(|p| p.repairs > 3) {
        return Err(ApiError::bad_request("Maximum 3 repair attempts"));
    }
    let task = request.task.trim().to_string();
    if task.is_empty() {
        return Err(ApiError::bad_request("task must not be empty"));
    }
    if task.chars().count() > MAX_SESSION_TASK_CHARS {
        return Err(ApiError::bad_request(format!(
            "task exceeds {MAX_SESSION_TASK_CHARS} characters"
        )));
    }
    let lead_agent = request
        .lead_agent
        .unwrap_or_else(|| state.hub.lead_agent.clone());
    if lead_agent != "claude" && lead_agent != "codex" {
        return Err(ApiError::bad_request(
            "lead_agent must be 'claude' or 'codex'",
        ));
    }
    let peer_review = request.peer_review.unwrap_or(state.hub.peer_review);
    let assignment = if check_only {
        None
    } else {
        let guard = state.sessions.registry.lock().unwrap();
        let registry = guard.as_ref().map_err(|e| ApiError::internal(e.clone()))?;
        if request.revision.is_some_and(|rev| rev != registry.revision) {
            return Err(ApiError(
                StatusCode::CONFLICT,
                "Agent configuration changed. Refresh before submitting.".into(),
            ));
        }
        Some(
            registry
                .assign(
                    request.profile_id.as_deref().unwrap_or(&lead_agent),
                    peer_review,
                    request.reviewer_id.as_deref(),
                    request.workflow_id.as_deref(),
                )
                .map_err(ApiError::bad_request)?,
        )
    };
    let lead_agent = assignment
        .as_ref()
        .map_or_else(|| "navo".to_owned(), |a| a.lead.engine.clone());
    let peer_review = assignment.as_ref().is_some_and(|a| a.reviewer.is_some());
    let project = resolve_project(&state, request.project.as_deref())?;
    let workspace = project.display().to_string();
    let references = recall::resolve(&state.sessions.lock(), &workspace, &request.references)?;
    let now = now_ms();
    let mut record = SessionRecord {
        references: references.clone(),
        id: uuid::Uuid::new_v4().to_string(),
        task: task.clone(),
        parent_id: request.parent_id,
        live: String::new(),
        usage: None,
        delivery: plan,
        assignment: assignment.clone(),
        status: SessionStatus::Queued,
        created_at_ms: now,
        updated_at_ms: now,
        workspace,
        run_dir: None,
        transcript_path: None,
        output: None,
        error: None,
        lead_agent: lead_agent.clone(),
        peer_review,
        events: Vec::new(),
    };
    let (stop, mut stopped) = tokio::sync::oneshot::channel();
    let wait_for = state.sessions.append(&mut record, stop)?;
    let parent_id = record.parent_id.clone();

    let session_id = record.id.clone();
    let mut hub = state.hub.clone();
    let prompt_workspace = record.workspace.clone();
    hub.workspace = project;
    if let Some(assignment) = assignment {
        assignment.configure(&mut hub, state.mock);
    }
    let sessions = state.sessions.clone();
    tokio::spawn(async move {
        let observer_id = session_id.clone();
        let observer_sessions = sessions.clone();
        let sink: EventSink = Arc::new(move |event| {
            observer_sessions.apply_event(&observer_id, event);
        });
        let progress = sessions.clone();
        let id = session_id.clone();
        let stream: crate::runtime::Progress = Arc::new(move |text| {
            if let Some(r) = progress.lock().get_mut(&id) {
                r.live.push_str(text);
                if r.live.len() > 16384 {
                    let cut = r.live.ceil_char_boundary(r.live.len() - 12000);
                    r.live.drain(..cut);
                }
            }
        });
        let stats = sessions.clone();
        let meter_id = session_id.clone();
        let meter: crate::runtime::Meter = Arc::new(move |input, output| {
            if let Some(r) = stats.lock().get_mut(&meter_id) {
                let usage = r.usage.get_or_insert([0, 0]);
                usage[0] = usage[0].saturating_add(input);
                usage[1] = usage[1].saturating_add(output);
            }
        });
        let execute = async {
            // Wait outside the workspace semaphore so the preceding turn can finish.
            if let Some(parent) = wait_for {
                loop {
                    let status = sessions.lock().get(&parent).map(|r| r.status.clone());
                    match status {
                        Some(SessionStatus::Completed) => break,
                        Some(SessionStatus::Running | SessionStatus::Queued) => {
                            tokio::time::sleep(std::time::Duration::from_millis(120)).await;
                        }
                        _ => {
                            sessions.mark_failed_if_running(
                                &session_id,
                                "Previous turn stopped or failed. Retry to continue.".into(),
                            );
                            return;
                        }
                    }
                }
            }
            // Drop the history lock before updating a failed session.
            let prompt = if check_only {
                Ok(task.clone())
            } else {
                sessions
                    .lock()
                    .prompt(parent_id.as_deref(), &prompt_workspace, &task)
            };
            let prompt = match prompt {
                Ok(prompt) => recall::with_context(prompt, &references),
                Err(error) => {
                    sessions.mark_failed_if_running(&session_id, error.1);
                    return;
                }
            };
            let _permit = sessions.lane.acquire().await.unwrap();
            if let Some(r) = sessions.lock().get_mut(&session_id) {
                r.status = SessionStatus::Running;
            }
            let work = async {
                if let Some(plan) = plan {
                    let expected = sessions.lock().test_baseline(
                        parent_id.as_deref(),
                        &prompt_workspace,
                        plan.suite,
                    );
                    crate::delivery::deliver_with_baseline(
                        &hub,
                        &prompt,
                        plan,
                        sink,
                        &sessions.baselines,
                        expected.as_deref(),
                    )
                    .await
                } else {
                    run_task_observed(&hub, &prompt, sink).await.map(|_| ())
                }
            };
            if let Err(err) = crate::runtime::PROGRESS
                .scope(stream, crate::runtime::METER.scope(meter, work))
                .await
            {
                sessions.mark_failed_if_running(&session_id, format!("{err:#}"));
            }
        };
        let cancelled = tokio::select! {
            biased;
            _=&mut stopped=>true,
            _=execute=>false,
        };
        if cancelled {
            let mut map = sessions.lock();
            if let Some(r) = map.get_mut(&session_id) {
                if matches!(r.status, SessionStatus::Running | SessionStatus::Queued) {
                    r.status = SessionStatus::Cancelled;
                    r.live.clear();
                    r.updated_at_ms = now_ms();
                    sessions.persist(r);
                }
            }
        }
        sessions.stops.lock().unwrap().remove(&session_id);
    });

    Ok((StatusCode::CREATED, Json(record)))
}

async fn get_session(
    State(state): State<DesktopState>,
    AxumPath(id): AxumPath<String>,
) -> Result<Json<SessionRecord>, ApiError> {
    state
        .sessions
        .get(&id)
        .map(Json)
        .ok_or_else(|| ApiError::not_found("session not found"))
}

/// Start the desktop web UI (and optionally the A2A endpoint is served separately).
pub async fn serve_desktop(
    hub: HubConfig,
    data_dir: PathBuf,
    port: u16,
    mock: bool,
    open_browser: bool,
) -> Result<()> {
    let workspace_display = hub.workspace.display().to_string();
    let listener = TcpListener::bind(("127.0.0.1", port))
        .await
        .with_context(|| format!("failed to bind 127.0.0.1:{port}"))?;
    let state = DesktopState {
        hub,
        data_dir: data_dir.clone(),
        mock,
        sessions: SessionStore::load(data_dir.clone()),
    };
    let router = build_router(state);
    let url = format!("http://127.0.0.1:{}", listener.local_addr()?.port());
    println!("Navo: {url}");
    println!("Workspace: {workspace_display}");
    if open_browser {
        open_url(&url, &data_dir);
    }
    axum::serve(listener, router)
        .await
        .map_err(|err| anyhow!("desktop server failed: {err}"))
}

fn find_app_browser() -> Option<PathBuf> {
    if !cfg!(target_os = "windows") {
        return None;
    }
    let mut candidates = Vec::new();
    for env_name in ["ProgramFiles(x86)", "ProgramFiles", "LOCALAPPDATA"] {
        if let Some(base) = std::env::var_os(env_name) {
            let base = PathBuf::from(base);
            candidates.push(base.join("Microsoft/Edge/Application/msedge.exe"));
            candidates.push(base.join("Google/Chrome/Application/chrome.exe"));
        }
    }
    candidates.into_iter().find(|path| path.is_file())
}

fn open_url(url: &str, data_dir: &Path) {
    // Prefer a chromeless Edge/Chrome app window so the UI feels like a
    // desktop application instead of a browser tab.
    if let Some(browser) = find_app_browser() {
        let profile = data_dir.join("app-profile");
        let _ = std::fs::create_dir_all(&profile);
        let args = vec![
            format!("--app={url}"),
            "--window-size=1440,940".to_string(),
            "--no-first-run".to_string(),
            "--no-default-browser-check".to_string(),
            format!("--user-data-dir={}", profile.display()),
        ];
        match std::process::Command::new(&browser).args(&args).spawn() {
            Ok(_) => return,
            Err(err) => eprintln!(
                "navo: could not open app window via {} ({err}); falling back",
                browser.display()
            ),
        }
    }
    let result = if cfg!(target_os = "windows") {
        std::process::Command::new("cmd")
            .args(["/C", "start", "", url])
            .spawn()
    } else if cfg!(target_os = "macos") {
        std::process::Command::new("open").arg(url).spawn()
    } else {
        std::process::Command::new("xdg-open").arg(url).spawn()
    };
    if let Err(err) = result {
        eprintln!("navo: could not open browser automatically ({err}); open {url} manually");
    }
}

/// Expose the A2A server on the same process (optional entrypoint for A2A clients).
pub async fn serve_a2a(hub: HubConfig) -> Result<()> {
    crate::server::serve(hub).await
}

/// Convenience for embedders: build the A2A server from hub config.
pub fn build_a2a_server(hub: HubConfig) -> lc_a2a::A2AServer {
    build_server(hub)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn started(turn: usize, agent: &str) -> CollaborationEvent {
        CollaborationEvent::TurnStarted {
            turn,
            agent: agent.to_string(),
            peer: if agent == "claude" {
                "codex".into()
            } else {
                "claude".into()
            },
            inbox: Vec::new(),
        }
    }

    fn finished(turn: usize, agent: &str) -> CollaborationEvent {
        CollaborationEvent::TurnFinished {
            turn,
            agent: agent.to_string(),
            raw_output: String::new(),
            final_text: None,
            wait: false,
            duration_ms: 1,
        }
    }

    #[test]
    fn active_agent_tracks_started_and_finished_turns() {
        let mut events = vec![started(1, "claude")];
        assert_eq!(active_agent_from_events(&events).as_deref(), Some("claude"));
        events.push(finished(1, "claude"));
        assert_eq!(active_agent_from_events(&events), None);
        events.push(started(2, "codex"));
        assert_eq!(active_agent_from_events(&events).as_deref(), Some("codex"));
        events.push(finished(2, "codex"));
        events.push(started(3, "claude"));
        assert_eq!(active_agent_from_events(&events).as_deref(), Some("claude"));
        assert_eq!(agents_from_events(&events), vec!["claude", "codex"]);
    }

    #[test]
    fn failed_event_clears_active_agent() {
        let events = vec![
            started(1, "claude"),
            CollaborationEvent::Failed {
                error: "boom".into(),
            },
        ];
        assert_eq!(active_agent_from_events(&events), None);
        assert_eq!(agents_from_events(&events), vec!["claude"]);
    }
}
