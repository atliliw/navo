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
mod workspaces;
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
use crate::delivery::Baselines;
use crate::orchestrator::{run_task_observed, CollaborationEvent, EventSink};
use crate::registry::{Assignment, Registry};
use crate::runtime::budget::{Budget, BudgetReport, RunLimits};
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
    /// Whether this verified delivery runs in an isolated Git worktree.
    #[serde(default)]
    pub isolate: bool,
    /// Execution budget report, present once a limited run starts.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub budget: Option<BudgetReport>,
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
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub budget: Option<BudgetReport>,
    #[serde(default)]
    pub isolate: bool,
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
    budgets: Mutex<HashMap<String, Arc<Budget>>>,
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
        // Reconcile interrupted isolated workspaces before serving requests.
        if let Err(error) = crate::workspace::WorkspaceManager::recover(&data_dir) {
            eprintln!("navo: workspace recovery failed: {error}");
        }
        Arc::new(Self {
            baselines: crate::delivery::Baselines::desktop(&data_dir),
            projects: crate::projects::Projects::new(&data_dir),
            registry: Mutex::new(Registry::load(&data_dir)),
            data_dir,
            lane: tokio::sync::Semaphore::new(1),
            stops: Mutex::new(HashMap::new()),
            budgets: Mutex::new(HashMap::new()),
            sessions: Mutex::new(History::restore(sessions)),
        })
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, History> {
        self.sessions.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn active_budget(&self, id: &str) -> Option<Arc<Budget>> {
        self.budgets
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(id)
            .cloned()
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
                    budget: record.budget.clone(),
                    isolate: record.isolate,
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
        let budget = self.active_budget(id);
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
            // Refresh live progress with the current budget snapshot.
            if let Some(budget) = &budget {
                record.budget = Some(budget.report());
            }
            record.events.push(event);
            record.updated_at_ms = now_ms();
            record.clone()
        };
        self.persist(&updated);
    }

    /// Force a session into the failed state, including after a provisional
    /// completion that could not record its candidate changes.
    pub fn fail_session(&self, id: &str, error: String) {
        let updated = {
            let mut map = self.lock();
            let Some(record) = map.get_mut(id) else {
                return;
            };
            if record.status != SessionStatus::Failed {
                record.status = SessionStatus::Failed;
                record.error = Some(error.clone());
                record.events.push(CollaborationEvent::Failed { error });
                record.updated_at_ms = now_ms();
            }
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
    /// Run a verified delivery in an isolated Git worktree. Legacy clients
    /// omit this field and keep executing directly in the project directory.
    #[serde(default)]
    pub isolate: bool,
    /// Optional execution limits; omitted fields stay unlimited.
    #[serde(default)]
    pub limits: Option<RunLimits>,
    /// Resume the parent's candidate changes for an explicit repair handoff.
    #[serde(default)]
    pub resume_candidate: bool,
    /// Confirm a fresh original-test baseline after local test edits.
    #[serde(default)]
    pub new_baseline: bool,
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

/// Resolve execution limits for an explicit repair handoff. Omitted limits
/// inherit the parent limits unchanged; explicit limits may only tighten them
/// and must not drop any limit the parent configured.
fn resolve_handoff_limits(
    requested: Option<RunLimits>,
    parent: Option<&BudgetReport>,
) -> Result<RunLimits, String> {
    let inherited = parent.map(|report| report.limits).unwrap_or_default();
    let Some(requested) = requested else {
        return Ok(inherited);
    };
    if let (Some(next), Some(previous)) = (requested.max_seconds, inherited.max_seconds) {
        if next > previous {
            return Err("A repair handoff cannot increase the previous max_seconds limit".into());
        }
    }
    if let (Some(next), Some(previous)) = (requested.max_agent_calls, inherited.max_agent_calls) {
        if next > previous {
            return Err(
                "A repair handoff cannot increase the previous max_agent_calls limit".into(),
            );
        }
    }
    if let (Some(next), Some(previous)) =
        (requested.max_reported_tokens, inherited.max_reported_tokens)
    {
        if next > previous {
            return Err(
                "A repair handoff cannot increase the previous max_reported_tokens limit".into(),
            );
        }
    }
    if inherited.max_seconds.is_some() && requested.max_seconds.is_none() {
        return Err("A repair handoff cannot clear the previous max_seconds limit".into());
    }
    if inherited.max_agent_calls.is_some() && requested.max_agent_calls.is_none() {
        return Err("A repair handoff cannot clear the previous max_agent_calls limit".into());
    }
    if inherited.max_reported_tokens.is_some() && requested.max_reported_tokens.is_none() {
        return Err("A repair handoff cannot clear the previous max_reported_tokens limit".into());
    }
    Ok(RunLimits {
        max_seconds: requested.max_seconds.or(inherited.max_seconds),
        max_agent_calls: requested.max_agent_calls.or(inherited.max_agent_calls),
        max_reported_tokens: requested
            .max_reported_tokens
            .or(inherited.max_reported_tokens),
    })
}

/// Only an explicit repair handoff inherits the parent's remaining budget.
/// Unrelated continuation turns ignore the parent budget so an exhausted
/// previous run cannot block them.
fn handoff_prior_budget(
    resume_candidate: bool,
    load_parent: impl FnOnce() -> Option<BudgetReport>,
) -> Option<BudgetReport> {
    if resume_candidate {
        load_parent()
    } else {
        None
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
        .route("/api/preflight", get(workspaces::preflight))
        .route("/api/sessions/{id}/cancel", post(cancel_session))
        .route("/api/sessions/{id}/changes", get(workspaces::changes))
        .route("/api/sessions/{id}/apply", post(workspaces::apply))
        .route("/api/sessions/{id}/undo", post(workspaces::undo))
        .route("/api/sessions/{id}/discard", post(workspaces::discard))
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
    if request.isolate && !plan.is_some_and(|p| !p.check_only) {
        return Err(ApiError::bad_request(
            "Isolation requires a verified delivery task",
        ));
    }
    if let Some(limits) = &request.limits {
        limits
            .validate()
            .map_err(|err| ApiError::bad_request(format!("{err:#}")))?;
    }
    if request.resume_candidate && request.parent_id.is_none() {
        return Err(ApiError::bad_request("resume_candidate requires parent_id"));
    }
    if request.resume_candidate && !request.isolate {
        return Err(ApiError::bad_request(
            "resume_candidate requires an isolated verified task",
        ));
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
    if request.resume_candidate {
        let parent_id = request
            .parent_id
            .as_deref()
            .ok_or_else(|| ApiError::bad_request("resume_candidate requires parent_id"))?;
        let parent = state
            .sessions
            .get(parent_id)
            .ok_or_else(|| ApiError::not_found("Previous session missing"))?;
        if parent.workspace != workspace {
            return Err(ApiError::bad_request(
                "Continue a task in the same workspace",
            ));
        }
        let Some(parent_plan) = parent.delivery else {
            return Err(ApiError::bad_request(
                "Previous session has no isolated candidate changes",
            ));
        };
        if !parent.isolate {
            return Err(ApiError::bad_request(
                "Previous session has no isolated candidate changes",
            ));
        }
        let Some(next_plan) = plan else {
            return Err(ApiError::bad_request(
                "resume_candidate requires an isolated verified task",
            ));
        };
        if parent_plan.suite != next_plan.suite {
            return Err(ApiError::bad_request(
                "Previous candidate uses a different test runner",
            ));
        }
        if request.new_baseline {
            return Err(ApiError::bad_request(
                "A repair handoff cannot reset the original test baseline",
            ));
        }
        resolve_handoff_limits(request.limits, parent.budget.as_ref())
            .map_err(ApiError::bad_request)?;
        workspaces::ensure_resumable(&state, &parent)?;
    }
    if request.isolate {
        let suite = plan.expect("isolation requires a plan").suite;
        // A resume handoff reuses the parent's candidate baseline; only fresh
        // isolation requires an explicit choice for uncommitted test edits.
        workspaces::check_available(
            &state.data_dir,
            &project,
            suite,
            request.new_baseline || request.resume_candidate,
        )?;
    }
    let references = recall::resolve(&state.sessions.lock(), &workspace, &request.references)?;
    let now = now_ms();
    let isolated = request.isolate;
    let request_limits = request.limits;
    let report_budget = request.limits.is_some() || plan.is_some_and(|p| !p.check_only);
    let resume_candidate = request.resume_candidate;
    let new_baseline = request.new_baseline;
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
        isolate: isolated,
        budget: None,
    };
    let (stop, mut stopped) = tokio::sync::oneshot::channel();
    let wait_for = state.sessions.append(&mut record, stop)?;
    let parent_id = record.parent_id.clone();

    let session_id = record.id.clone();
    let mut hub = state.hub.clone();
    let prompt_workspace = record.workspace.clone();
    let project_path = project.clone();
    let data_dir = state.data_dir.clone();
    hub.workspace = project;
    if let Some(assignment) = assignment {
        assignment.configure(&mut hub, state.mock);
    }
    let sessions = state.sessions.clone();
    tokio::spawn(async move {
        let observer_id = session_id.clone();
        let observer_sessions = sessions.clone();
        // For isolated runs, hold back the completion event until the
        // candidate patch and review state are recorded, so a completed
        // session always has reviewable changes ready.
        let deferred_finished: Arc<Mutex<Option<CollaborationEvent>>> = Arc::new(Mutex::new(None));
        let deferred_sink = deferred_finished.clone();
        let sink: EventSink = Arc::new(move |event| {
            if isolated && matches!(event, CollaborationEvent::Finished { .. }) {
                *deferred_sink.lock().unwrap_or_else(|e| e.into_inner()) = Some(event);
                return;
            }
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
        let mut active_budget: Option<Arc<Budget>> = None;
        let mut candidate_handled = false;
        // Box the outer execution state machine; nested delivery, verification
        // and test-check futures are boxed as well so debug builds do not
        // overflow a tokio worker stack while polling this task.
        let execute = Box::pin(async {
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
            // Only an explicit repair handoff inherits the parent's remaining
            // budget. Unrelated continuation turns start fresh instead of
            // inheriting an exhausted parent budget.
            let prior = handoff_prior_budget(resume_candidate, || {
                parent_id.as_deref().and_then(|pid| {
                    let history = sessions.lock();
                    history.get(pid).and_then(|p| p.budget.clone())
                })
            });
            let limits = if resume_candidate {
                match resolve_handoff_limits(request_limits, prior.as_ref()) {
                    Ok(limits) => limits,
                    Err(message) => {
                        sessions.mark_failed_if_running(&session_id, message);
                        return;
                    }
                }
            } else {
                request_limits.unwrap_or_default()
            };
            let budget = match Budget::new(limits, prior) {
                Ok(budget) => Arc::new(budget),
                Err(err) => {
                    sessions.mark_failed_if_running(&session_id, format!("{err:#}"));
                    return;
                }
            };
            if report_budget {
                active_budget = Some(budget.clone());
                sessions
                    .budgets
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .insert(session_id.clone(), budget.clone());
            }
            let work = Box::pin(async {
                let mut execution_hub = hub.clone();
                if isolated {
                    let prepared = workspaces::prepare(
                        &data_dir,
                        &session_id,
                        &project_path,
                        plan.expect("isolation requires a plan").suite,
                        parent_id.as_deref(),
                        resume_candidate,
                    )
                    .map_err(|err| anyhow!("Cannot isolate workspace: {err:#}"))?;
                    execution_hub.workspace = prepared.execution;
                }
                if let Some(plan) = plan {
                    let expected = if new_baseline {
                        None
                    } else {
                        sessions.lock().test_baseline(
                            parent_id.as_deref(),
                            &prompt_workspace,
                            plan.suite,
                        )
                    };
                    let result = Box::pin(crate::delivery::deliver_with_baseline(
                        &execution_hub,
                        &prompt,
                        plan,
                        sink,
                        &sessions.baselines,
                        expected.as_deref(),
                    ))
                    .await;
                    if isolated {
                        let accepted = result.is_ok();
                        let events = sessions
                            .get(&session_id)
                            .map(|record| record.events)
                            .unwrap_or_default();
                        let input = workspaces::acceptance_input(&events);
                        let finish_result =
                            workspaces::finish(&data_dir, &session_id, accepted, input);
                        candidate_handled = finish_result.is_ok();
                        finish_result
                            .map_err(|err| anyhow!("Cannot record candidate changes: {err:#}"))?;
                        if let Some(event) = deferred_finished
                            .lock()
                            .unwrap_or_else(|e| e.into_inner())
                            .take()
                        {
                            sessions.apply_event(&session_id, event);
                        }
                    }
                    result
                } else {
                    Box::pin(run_task_observed(&execution_hub, &prompt, sink))
                        .await
                        .map(|_| ())
                }
            });
            // Budget scope starts after the semaphore, around actual execution.
            let future = Baselines::scope(project_path.clone(), budget.scope(work));
            if let Err(err) = crate::runtime::PROGRESS
                .scope(stream, crate::runtime::METER.scope(meter, future))
                .await
            {
                let message = format!("{err:#}");
                if isolated
                    && sessions
                        .get(&session_id)
                        .is_some_and(|r| r.status == SessionStatus::Completed)
                {
                    sessions.fail_session(&session_id, message);
                } else {
                    sessions.mark_failed_if_running(&session_id, message);
                }
            }
            // Persist the final budget before the lane permit is released so
            // a handoff child reads the completed parent report.
            if report_budget {
                let updated = {
                    let mut map = sessions.lock();
                    if let Some(r) = map.get_mut(&session_id) {
                        r.budget = Some(budget.report());
                        r.updated_at_ms = now_ms();
                        Some(r.clone())
                    } else {
                        None
                    }
                };
                if let Some(r) = updated {
                    sessions.persist(&r);
                }
            }
        });
        let cancelled = tokio::select! {
            biased;
            _=&mut stopped=>true,
            _=execute=>false,
        };
        sessions
            .budgets
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(&session_id);
        let report = if report_budget {
            active_budget.as_ref().map(|budget| budget.report())
        } else {
            None
        };
        if isolated && !candidate_handled {
            // An interrupted, cancelled or timed-out candidate must not stay
            // in the running state.
            workspaces::settle(&data_dir, &session_id);
        }
        {
            let mut map = sessions.lock();
            if let Some(r) = map.get_mut(&session_id) {
                let mut changed = false;
                if cancelled && matches!(r.status, SessionStatus::Running | SessionStatus::Queued) {
                    r.status = SessionStatus::Cancelled;
                    r.live.clear();
                    changed = true;
                }
                if let Some(report) = report {
                    r.budget = Some(report);
                    changed = true;
                }
                if changed {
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

    #[test]
    fn handoff_limits_inherit_tighten_and_reject_increase_or_clear() {
        let parent = BudgetReport {
            limits: RunLimits {
                max_seconds: Some(60),
                max_agent_calls: Some(2),
                max_reported_tokens: None,
            },
            ..BudgetReport::default()
        };
        let inherited = resolve_handoff_limits(None, Some(&parent)).unwrap();
        assert_eq!(inherited, parent.limits);

        let tightened = resolve_handoff_limits(
            Some(RunLimits {
                max_seconds: Some(30),
                max_agent_calls: Some(1),
                max_reported_tokens: Some(500),
            }),
            Some(&parent),
        )
        .unwrap();
        assert_eq!(
            tightened,
            RunLimits {
                max_seconds: Some(30),
                max_agent_calls: Some(1),
                max_reported_tokens: Some(500),
            }
        );

        let increased = resolve_handoff_limits(
            Some(RunLimits {
                max_seconds: Some(61),
                max_agent_calls: Some(2),
                max_reported_tokens: None,
            }),
            Some(&parent),
        )
        .unwrap_err();
        assert!(increased.contains("max_seconds"), "{increased}");

        let cleared = resolve_handoff_limits(
            Some(RunLimits {
                max_seconds: Some(60),
                max_agent_calls: None,
                max_reported_tokens: None,
            }),
            Some(&parent),
        )
        .unwrap_err();
        assert!(cleared.contains("max_agent_calls"), "{cleared}");

        let unlimited = BudgetReport::default();
        let added = resolve_handoff_limits(
            Some(RunLimits {
                max_seconds: Some(5),
                max_agent_calls: None,
                max_reported_tokens: None,
            }),
            Some(&unlimited),
        )
        .unwrap();
        assert_eq!(added.max_seconds, Some(5));
        assert_eq!(added.max_agent_calls, None);

        // Legacy parents without a budget report keep working.
        let legacy = resolve_handoff_limits(Some(RunLimits::default()), None).unwrap();
        assert_eq!(legacy, RunLimits::default());
    }

    #[test]
    fn non_repair_turns_do_not_inherit_an_exhausted_parent_budget() {
        let exhausted = BudgetReport {
            limits: RunLimits {
                max_agent_calls: Some(2),
                ..RunLimits::default()
            },
            calls: 2,
            stop_reason: Some("max_agent_calls".into()),
            ..BudgetReport::default()
        };
        let mut loads = 0;
        let prior = handoff_prior_budget(false, || {
            loads += 1;
            Some(exhausted.clone())
        });
        assert!(prior.is_none());
        assert_eq!(loads, 0);

        let handoff = handoff_prior_budget(true, || Some(exhausted)).unwrap();
        assert_eq!(handoff.calls, 2);
        assert_eq!(handoff.limits.max_agent_calls, Some(2));
    }
}
