//! Navo desktop API, session persistence and task scheduling.
//!
//! Session records track individual runs. The history index determines the
//! order of turns, while the workspace lane controls when a run may execute.

mod agent_metrics;
mod api_files;
mod assets;
pub mod connections_api;
#[cfg(all(windows, feature = "desktop"))]
pub mod desktop;
mod example;
mod files;
mod handoffs;
mod history;
mod instance;
mod local_checks;
mod local_reports;
#[cfg(windows)]
mod originals;
mod plan_review;
mod plan_store;
mod project_policy;
mod recall;
mod recheck;
pub(crate) mod recovery;
mod regression_demo;
mod usage;
mod workspaces;
pub use recall::{Excerpt, Selection};

pub use agent_metrics::{
    AgentMetrics, AgentMetricsCoverage, AgentMetricsResponse, AgentSessionMetrics, AgentTaskSummary,
};
pub use files::FileEntry;

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{SystemTime, UNIX_EPOCH};

use anyhow::{anyhow, Context, Result};
use axum::extract::{Path as AxumPath, Request, State};
use axum::http::{HeaderMap, Method, StatusCode};
use axum::middleware::{self, Next};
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
use crate::registry::{Assignment, Profile, Registry};
use crate::runtime::budget::{Budget, BudgetReport, RunLimits};
use crate::server::build_server;

const MAX_SESSION_TASK_CHARS: usize = 32 * 1024;

/// Stable path identity shared by startup, projects, sessions and baselines.
fn stable_workspace_path(path: &Path) -> PathBuf {
    crate::workspace::stable_project_identity(path)
}

/// Normalize a stored workspace path while preserving non-absolute or missing
/// project history so old sessions remain visible but never gain access.
fn stable_workspace_text(workspace: &str) -> String {
    let path = Path::new(workspace);
    if workspace.is_empty() || !path.is_absolute() {
        return workspace.to_owned();
    }
    stable_workspace_path(path).display().to_string()
}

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
    /// Handoff purpose for a child session (`diagnose` or `repair`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub purpose: Option<String>,
    /// Candidate workspace identity shared by a candidate and its handoffs.
    #[serde(default)]
    pub candidate_id: String,
    /// First implementer profile id, kept stable across repair handoffs.
    #[serde(default)]
    pub implementer_id: String,
    /// Client idempotency key for a confirmed handoff, persisted with the child.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub idempotency_key: Option<String>,
    /// Whether this session was created with the opt-in Codex app-server
    /// single-agent chat runner and can accept same-turn steering while active.
    #[serde(default)]
    pub steerable: bool,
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
    /// Handoff purpose for a child session (`diagnose` or `repair`), if any.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub purpose: Option<String>,
    /// Candidate workspace identity shared by a candidate and its handoffs.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub candidate_id: String,
    /// Session id.
    pub id: String,
    /// Whether the active turn can accept same-turn steering.
    #[serde(default)]
    pub steerable: bool,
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
    /// Effective reviewed-plan status for this session or its linked plan.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub plan_status: Option<String>,
    /// Requested verification mode for a plan-backed session. Omitted for
    /// legacy sessions.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub verification_mode: Option<String>,
    /// Current plan revision used by the recheck UI.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub plan_revision: Option<u32>,
    pub workspace: String,
}

/// One selectable executor for a paused project-scope API request.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub(crate) struct RecoveryOption {
    pub id: String,
    pub name: String,
}

/// One paused project-scope API request exposed in session detail while it
/// waits for an explicit recovery choice.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub(crate) struct PendingRecovery {
    pub id: String,
    pub agent_id: String,
    pub options: Vec<RecoveryOption>,
}

/// Why a recovery decision could not be delivered.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum RecoveryResolveError {
    /// The recovery id is unknown, expired, cancelled or already used.
    Stale,
    /// The requested profile is not one of the approved options.
    NotAllowed,
}

struct PendingRecoveryEntry {
    session_id: String,
    pending: PendingRecovery,
    responder: tokio::sync::oneshot::Sender<String>,
}

/// Transient registry of paused API requests and their durable recovery state.
pub(crate) struct RecoveryBroker {
    entries: Mutex<Vec<PendingRecoveryEntry>>,
    durable: Arc<recovery::RecoveryManager>,
}

impl Default for RecoveryBroker {
    fn default() -> Self {
        Self {
            entries: Mutex::new(Vec::new()),
            durable: Arc::new(recovery::RecoveryManager::default()),
        }
    }
}

impl RecoveryBroker {
    /// Load a broker with any durable recovery journals under `data_dir`.
    pub(crate) fn load(data_dir: &Path) -> Self {
        Self {
            entries: Mutex::new(Vec::new()),
            durable: Arc::new(recovery::RecoveryManager::load(data_dir)),
        }
    }

    /// Shared durable manager used by coordinators and handlers.
    pub(crate) fn manager(&self) -> Arc<recovery::RecoveryManager> {
        self.durable.clone()
    }

    pub(crate) fn install_coordinator(
        &self,
        session_id: &str,
        coordinator: Arc<recovery::RecoveryCoordinator>,
    ) {
        self.durable.install_coordinator(session_id, coordinator);
    }

    pub(crate) fn coordinator(
        &self,
        session_id: &str,
    ) -> Option<Arc<recovery::RecoveryCoordinator>> {
        self.durable.coordinator(session_id)
    }

    pub(crate) fn journal_for(&self, session_id: &str) -> Option<recovery::RecoveryJournal> {
        self.durable.journal_for(session_id)
    }

    pub(crate) fn restart_pending_for(&self, session_id: &str) -> Vec<PendingRecovery> {
        self.durable.restart_pending_for(session_id)
    }

    pub(crate) fn has_journal(&self, session_id: &str) -> bool {
        self.durable.has_journal(session_id)
    }

    pub(crate) fn claim_restart(
        &self,
        session_id: &str,
        recovery_id: &str,
        profile_id: &str,
    ) -> std::result::Result<recovery::RecoveryJournal, recovery::ClaimError> {
        self.durable.claim(session_id, recovery_id, profile_id)
    }

    pub(crate) fn prune_journals(&self, keep: impl Fn(&str) -> bool) {
        self.durable.prune(keep);
    }
    /// Register one paused request and return its public descriptor plus the
    /// receiver that resolves with the selected profile id.
    pub(crate) fn register(
        &self,
        session_id: &str,
        agent_id: &str,
        options: Vec<RecoveryOption>,
    ) -> (PendingRecovery, tokio::sync::oneshot::Receiver<String>) {
        let pending = PendingRecovery {
            id: uuid::Uuid::new_v4().to_string(),
            agent_id: agent_id.to_string(),
            options,
        };
        let (responder, receiver) = tokio::sync::oneshot::channel();
        self.entries
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .push(PendingRecoveryEntry {
                session_id: session_id.to_string(),
                pending: pending.clone(),
                responder,
            });
        (pending, receiver)
    }

    /// Remove one paused request, ignoring absent or already-resolved ids.
    pub(crate) fn remove(&self, session_id: &str, recovery_id: &str) {
        let mut entries = self
            .entries
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        if let Some(index) = entries
            .iter()
            .position(|entry| entry.session_id == session_id && entry.pending.id == recovery_id)
        {
            entries.remove(index);
        }
    }

    /// Drop every paused request and durable journal for a cancelled or
    /// finished session.
    pub(crate) fn clear_session(&self, session_id: &str) {
        self.entries
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .retain(|entry| entry.session_id != session_id);
        self.durable.cancel_session(session_id);
    }

    /// Pending requests for one session in registration order.
    pub(crate) fn pending_for(&self, session_id: &str) -> Vec<PendingRecovery> {
        self.entries
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .iter()
            .filter(|entry| entry.session_id == session_id)
            .map(|entry| entry.pending.clone())
            .collect()
    }

    /// Resolve one paused request and wake its waiter with the chosen profile.
    pub(crate) fn resolve(
        &self,
        session_id: &str,
        recovery_id: &str,
        profile_id: &str,
    ) -> Result<String, RecoveryResolveError> {
        let mut entries = self
            .entries
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        let Some(index) = entries
            .iter()
            .position(|entry| entry.session_id == session_id && entry.pending.id == recovery_id)
        else {
            return Err(RecoveryResolveError::Stale);
        };
        if !entries[index]
            .pending
            .options
            .iter()
            .any(|option| option.id == profile_id)
        {
            return Err(RecoveryResolveError::NotAllowed);
        }
        let entry = entries.remove(index);
        // A dropped receiver means the waiter is gone, so treat the request as stale.
        entry
            .responder
            .send(profile_id.to_string())
            .map_err(|_| RecoveryResolveError::Stale)?;
        Ok(profile_id.to_string())
    }
}

/// Task-local context installed for project-scope parallel coding so API
/// runner calls can pause and recover inside the exact session.
#[derive(Clone)]
pub(crate) struct RecoveryScope {
    pub(crate) broker: Arc<RecoveryBroker>,
    pub(crate) session_id: String,
    /// Lead and worker profiles authorized for the original request.
    pub(crate) team: Vec<Profile>,
}

tokio::task_local! {
    static RECOVERY_SCOPE: RecoveryScope;
}

/// Run `future` with an optional recovery context.
pub(crate) async fn with_recovery_scope<F>(scope: Option<RecoveryScope>, future: F) -> F::Output
where
    F: std::future::Future,
{
    match scope {
        Some(scope) => RECOVERY_SCOPE.scope(scope, future).await,
        None => future.await,
    }
}

/// Current task's recovery context, if any.
pub(crate) fn current_recovery_scope() -> Option<RecoveryScope> {
    RECOVERY_SCOPE.try_with(Clone::clone).ok()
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
    lane: Arc<tokio::sync::Semaphore>,
    stops: Mutex<HashMap<String, tokio::sync::oneshot::Sender<()>>>,
    budgets: Mutex<HashMap<String, Arc<Budget>>>,
    /// Active Codex app-server turn handles keyed by session id.
    steers: Mutex<HashMap<String, crate::codex::SteerHandle>>,
    handoffs: Mutex<handoffs::HandoffStore>,
    recoveries: Arc<RecoveryBroker>,
    /// Durable reviewed-plan state and per-plan operation locks.
    plans: Arc<plan_review::PlanManager>,
    /// Stable per-data-directory service instance identifier.
    instance_id: String,
    /// Local pre-commit checks, previews and persisted minimal reports.
    local_checks: Arc<local_checks::LocalChecks>,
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
                        // Restore Windows path aliases to the same stable
                        // project key used for startup, projects and new runs.
                        record.workspace = stable_workspace_text(&record.workspace);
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
        let recoveries = Arc::new(RecoveryBroker::load(&data_dir));
        // Only interrupted failed sessions may expose restart-pending journals.
        recoveries.prune_journals(|id| {
            sessions
                .get(id)
                .is_some_and(|record| record.status == SessionStatus::Failed)
        });
        let plans = Arc::new(plan_review::PlanManager::load(&data_dir));
        // Fail closed on interrupted executions without a valid recovery
        // journal while preserving plans whose bound session can still resume.
        plans.reconcile_startup(
            |id| sessions.get(id).map(|record| record.status.clone()),
            |id| recoveries.has_journal(id),
        );
        let instance_id = instance::load_or_create(&data_dir);
        let local_checks = local_checks::LocalChecks::load(data_dir.clone());
        Arc::new(Self {
            baselines: crate::delivery::Baselines::desktop(&data_dir),
            projects: crate::projects::Projects::new(&data_dir),
            registry: Mutex::new(Registry::load(&data_dir)),
            data_dir,
            lane: Arc::new(tokio::sync::Semaphore::new(1)),
            stops: Mutex::new(HashMap::new()),
            budgets: Mutex::new(HashMap::new()),
            steers: Mutex::new(HashMap::new()),
            handoffs: Mutex::new(handoffs::HandoffStore::default()),
            recoveries,
            plans,
            instance_id,
            local_checks,
            sessions: Mutex::new(History::restore(sessions)),
        })
    }

    /// Resolve the reviewed plan owned by or explicitly linked to one session
    /// id: plan owner, approved execution id or bound recovery continuation id.
    /// Arbitrary session ancestry is intentionally never consulted.
    pub(crate) fn plan_for_session(&self, id: &str) -> Option<plan_store::PlanRecord> {
        self.plans.store().find_direct(id)
    }

    /// Current status of one session without cloning its record.
    pub(crate) fn session_status(&self, id: &str) -> Option<SessionStatus> {
        self.lock().get(id).map(|record| record.status.clone())
    }

    /// Mark a planning session complete before its approval child is appended
    /// to the conversation thread.
    pub(crate) fn complete_planning_session(&self, id: &str) {
        let updated = {
            let mut map = self.lock();
            if let Some(record) = map.get_mut(id) {
                if matches!(
                    record.status,
                    SessionStatus::Running | SessionStatus::Queued
                ) {
                    record.status = SessionStatus::Completed;
                    record.live.clear();
                    record.updated_at_ms = now_ms();
                    Some(record.clone())
                } else {
                    None
                }
            } else {
                None
            }
        };
        if let Some(record) = updated {
            self.persist(&record);
        }
    }

    /// Build bounded conversation context for a follow-up while skipping the
    /// plan-preparation parent turn. The planning session repeats the original
    /// task without a user-facing answer, and its internal plan data must not
    /// leak into later chat context.
    fn conversation_prompt(
        &self,
        parent: Option<&str>,
        workspace: &str,
        task: &str,
    ) -> Result<String, ApiError> {
        // Snapshot plan owner ids before locking history. Plan store
        // reconciliation calls back into session statuses while holding its
        // own lock, so querying the plan store under the history lock would
        // invert that lock order. Only the bounded ancestor chain can be
        // skipped, and is_owner runs while no history lock is held.
        let candidates = {
            let history = self.lock();
            let mut ids = Vec::new();
            let mut cursor = parent.map(str::to_owned);
            while ids.len() < history::MAX_PRIOR_TURNS {
                let Some(id) = cursor.take() else { break };
                let Some(record) = history.get(&id) else {
                    break;
                };
                cursor = record.parent_id.clone();
                ids.push(id);
            }
            ids
        };
        let owner_ids: HashSet<String> = candidates
            .into_iter()
            .filter(|id| self.plans.store().is_owner(id))
            .collect();
        // Plan preparation is represented by its plan card, not as a completed
        // chat exchange, and its internal plan data must not leak into context.
        self.lock()
            .prompt_filtered(parent, workspace, task, |id| owner_ids.contains(id))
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
                // Only the two built-in CLI engines have an implicit peer.
                // API and other profiles must name their reviewer explicitly.
                let (other, other_name) = match record.lead_agent.as_str() {
                    "claude" => ("codex", "Codex"),
                    "codex" => ("claude", "Claude Code"),
                    _ => ("", ""),
                };
                let lead_name = a.map_or_else(
                    || lead_agent_label(&record.lead_agent),
                    |a| a.lead.name.clone(),
                );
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
                    // Copy handoff lineage fields verbatim so the client can trace
                    // repair and diagnose children back to their candidate.
                    purpose: record.purpose.clone(),
                    candidate_id: record.candidate_id.clone(),
                    lead_engine: record.lead_agent.clone(),
                    error: record.error.clone(),
                    lead_id: a.map_or_else(|| record.lead_agent.clone(), |a| a.lead.id.clone()),
                    lead_name,
                    reviewer_id: if record.peer_review {
                        reviewer
                            .map(|p| p.id.clone())
                            .or_else(|| (!other.is_empty()).then(|| other.to_owned()))
                    } else {
                        None
                    },
                    reviewer_name: if record.peer_review {
                        reviewer
                            .map(|p| p.name.clone())
                            .or_else(|| (!other_name.is_empty()).then(|| other_name.to_owned()))
                    } else {
                        None
                    },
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
                    plan_status: None,
                    verification_mode: None,
                    plan_revision: None,
                    steerable: record.steerable,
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

/// Display label for legacy records without a recorded assignment.
fn lead_agent_label(agent: &str) -> String {
    match agent {
        "navo" => "Navo".into(),
        "claude" => "Claude Code".into(),
        "codex" => "Codex".into(),
        "api" => "API".into(),
        other => other.to_owned(),
    }
}

/// One selected file from the API file preview. The server re-approves the
/// path from the candidate worktree and checks this digest before execution.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ApiFileRef {
    pub path: String,
    pub sha256: String,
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
    /// Approved file selections for an isolated API implementer.
    #[serde(default)]
    pub api_files: Option<Vec<ApiFileRef>>,
    /// Explicitly authorize parallel coding to inspect the filtered tracked
    /// project snapshot and edit or create safe source and test files instead
    /// of sending digest-pinned api_files. Only valid for isolated parallel
    /// coding with no api_files; supports automatic repair attempts (0 to 3).
    #[serde(default)]
    pub project_scope: bool,
    /// Exact connection revisions pinned by the client for API agents.
    #[serde(default)]
    pub connection_revisions: Option<HashMap<String, u64>>,
    /// Worker profile ids for parallel ordinary chat (2 to 8 distinct enabled
    /// profiles, none equal to the lead). Omitted for normal sessions.
    #[serde(default)]
    pub parallel_ids: Option<Vec<String>>,
    /// Whether automatic project-scope parallel coding must first generate a
    /// reviewed plan and wait for explicit approval before dispatching workers.
    #[serde(default)]
    pub review_plan: bool,
    /// Optional reviewed verification mode: `targeted` (Node/Cargo) or
    /// `regression` (Node only). Absent keeps legacy full-suite behavior.
    #[serde(default)]
    pub verification_mode: Option<String>,
    /// Explicit one-time confirmation that an ordinary request may run the
    /// project's full test suite. Targeted and regression plans never widen to
    /// the full suite without this confirmation.
    #[serde(default)]
    pub full_suite_confirmed: bool,
}

/// Maximum number of parallel worker profiles allowed in one chat.
const MAX_PARALLEL_WORKERS: usize = 8;
/// Minimum number of parallel worker profiles allowed in one chat.
const MIN_PARALLEL_WORKERS: usize = 2;

/// Validate worker profile ids for a parallel chat request.
///
/// The list must contain 2 to 8 non-empty, distinct profile ids. Registry
/// existence, enabled state and separation from the lead are checked later
/// while holding the registry lock.
fn validate_parallel_worker_ids(ids: &[String]) -> Result<(), String> {
    if !(MIN_PARALLEL_WORKERS..=MAX_PARALLEL_WORKERS).contains(&ids.len()) {
        return Err(format!(
            "Parallel chat requires {MIN_PARALLEL_WORKERS} to {MAX_PARALLEL_WORKERS} worker profiles"
        ));
    }
    let mut seen = HashSet::new();
    for raw in ids {
        let id = raw.trim();
        if id.is_empty() {
            return Err("Parallel worker profile ids must not be empty".into());
        }
        if !seen.insert(id) {
            return Err("Parallel worker profiles must be distinct".into());
        }
    }
    Ok(())
}

/// Normalize an optional requested verification mode.
///
/// Only `targeted` and `regression` are recognized; any other value is a
/// request error rather than a silent fallback to legacy full-suite mode.
fn parse_verification_mode(raw: Option<&str>) -> Result<Option<String>, String> {
    let Some(raw) = raw else {
        return Ok(None);
    };
    let mode = raw.trim().to_ascii_lowercase();
    match mode.as_str() {
        "targeted" | "regression" => Ok(Some(mode)),
        _ => Err("verification_mode must be 'targeted' or 'regression'".into()),
    }
}

/// Whether an execution request would run the legacy full test suite without
/// explicit one-time consent.
///
/// Targeted/regression requests and targeted specifications stay scoped, while
/// legacy plans (and suite-scoped specs) need the confirmation flag. Recovery
/// continuations and approved-plan dispatches pass through the same check so a
/// missing legacy authorization can never widen into a full-suite run.
fn requires_full_suite_consent(
    has_delivery_plan: bool,
    verification_mode: Option<&str>,
    verification_scope: Option<&str>,
    full_suite_confirmed: bool,
) -> bool {
    if !has_delivery_plan || full_suite_confirmed {
        return false;
    }
    if verification_scope == Some("suite") {
        return true;
    }
    if matches!(verification_mode, Some("targeted" | "regression")) {
        return false;
    }
    !matches!(verification_scope, Some("targeted"))
}

/// Reject request options that cannot be combined with parallel runs.
///
/// Without a delivery plan parallel chat is read-only analysis. With a
/// non-check delivery plan the same roster performs parallel coding inside an
/// isolated verified candidate. Coding requires an isolated task, at most three
/// repair attempts (zero for legacy approved-file mode; project_scope may use
/// automatic repair), no reviewer, no workflow and no handoff or candidate
/// continuation. Participants either use digest-pinned api_files (legacy
/// manual protocol) or explicitly opt into project_scope instead of api_files
/// (P1-07).
fn validate_parallel_options(
    request: &CreateSessionRequest,
    default_peer_review: bool,
) -> Result<(), String> {
    let ids = request
        .parallel_ids
        .as_deref()
        .ok_or_else(|| "Missing parallel_ids".to_string())?;
    validate_parallel_worker_ids(ids)?;
    if request
        .profile_id
        .as_deref()
        .map(str::trim)
        .unwrap_or("")
        .is_empty()
    {
        return Err("Parallel chat requires profile_id for the lead agent".into());
    }
    if request.peer_review.unwrap_or(default_peer_review) {
        return Err("Parallel chat requires peer_review false".into());
    }
    if request.reviewer_id.is_some() {
        return Err("Parallel chat does not accept reviewer_id".into());
    }
    if request.workflow_id.is_some() {
        return Err("Parallel chat does not accept workflow_id".into());
    }
    if request.lead_agent.is_some() {
        return Err("Omit lead_agent when selecting parallel participants with profile_id".into());
    }
    let has_api_files = request
        .api_files
        .as_ref()
        .is_some_and(|files| !files.is_empty());
    if request.review_plan {
        let automatic_coding = request.delivery.is_some_and(|plan| !plan.check_only)
            && request.project_scope
            && request.isolate;
        if !automatic_coding {
            return Err(
                "review_plan requires isolated project_scope parallel coding without digest-pinned api_files"
                    .into(),
            );
        }
        if has_api_files {
            return Err("review_plan cannot include api_files".into());
        }
    }
    if let Some(mode) = parse_verification_mode(request.verification_mode.as_deref())? {
        let automatic_coding = request.review_plan
            && request.delivery.is_some_and(|plan| !plan.check_only)
            && request.project_scope
            && request.isolate
            && !has_api_files;
        if !automatic_coding {
            return Err(
                "verification_mode requires reviewed automatic isolated project_scope parallel coding"
                    .into(),
            );
        }
        let suite = request.delivery.map(|plan| plan.suite);
        match (mode.as_str(), suite) {
            ("regression", Some(crate::delivery::Suite::Node)) => {}
            ("regression", _) => {
                return Err(
                    "Regression verification is only available for the Node test suite".into(),
                )
            }
            ("targeted", Some(crate::delivery::Suite::Node))
            | ("targeted", Some(crate::delivery::Suite::Cargo)) => {}
            _ => {
                return Err(
                    "Targeted verification supports only the Node and Cargo test suites".into(),
                )
            }
        }
    }
    match request.delivery {
        None => {
            if request.project_scope {
                return Err("Parallel chat does not support project_scope".into());
            }
            if request.isolate {
                return Err("Parallel chat cannot run in an isolated delivery workspace".into());
            }
            if request.resume_candidate {
                return Err("Parallel chat does not support candidate continuation".into());
            }
            if request.new_baseline {
                return Err("Parallel chat does not use test baselines".into());
            }
            if has_api_files {
                return Err("Parallel chat cannot include api_files".into());
            }
            Ok(())
        }
        Some(plan) if plan.check_only => {
            if request.project_scope {
                return Err("Parallel project_scope requires a verified delivery".into());
            }
            Err("Parallel coding does not support local test runs".into())
        }
        Some(plan) => {
            if plan.repairs > 3 {
                return Err("Maximum 3 repair attempts".into());
            }
            // Project-scope parallel coding supports automatic repair in place.
            // Legacy approved-file parallel coding keeps its original zero-repair
            // workflow.
            if plan.repairs != 0 && !request.project_scope {
                return Err(
                    "Parallel coding without project_scope requires repairs to be 0".into(),
                );
            }
            if !request.isolate {
                return Err("Parallel coding requires an isolated verified task".into());
            }
            if request.parent_id.is_some() || request.resume_candidate {
                return Err(
                    "Parallel coding does not support handoff or candidate continuation".into(),
                );
            }
            if request.project_scope {
                if has_api_files {
                    return Err("Parallel project_scope cannot include api_files".into());
                }
                return Ok(());
            }
            if !has_api_files {
                return Err(
                    "Parallel coding requires approved api_files for every participant".into(),
                );
            }
            Ok(())
        }
    }
}

/// Resolve enabled worker profiles from the current registry.
///
/// Workers must exist, be enabled, be distinct from each other and differ from
/// the lead profile. The returned profiles keep the requested order.
fn resolve_parallel_workers(
    registry: &Registry,
    lead: &Profile,
    ids: &[String],
) -> Result<Vec<Profile>, String> {
    validate_parallel_worker_ids(ids)?;
    let mut seen = HashSet::new();
    let mut workers = Vec::with_capacity(ids.len());
    for raw in ids {
        let id = raw.trim();
        if id == lead.id {
            return Err("Parallel workers must be different from the lead profile".into());
        }
        if !seen.insert(id.to_owned()) {
            return Err("Parallel worker profiles must be distinct".into());
        }
        let profile = registry
            .profiles
            .iter()
            .find(|profile| profile.id == id)
            .ok_or_else(|| format!("Unknown worker agent: {id}"))?;
        if !profile.enabled {
            return Err(format!("Agent \"{}\" is disabled", profile.name.trim()));
        }
        workers.push(profile.clone());
    }
    Ok(workers)
}

/// Register parallel participants with the execution hub so API dispatch,
/// pinned connection checks and role instructions cover the lead and workers.
///
/// Parallel chat and parallel coding never mutate the shared `hub.claude` or
/// `hub.codex` argument lists. Each CLI profile keeps its own model for
/// per-profile argument building, and profiles without a model fall back to the
/// genuine original CLI configuration instead of another profile's model.
fn configure_parallel_participants(
    hub: &mut HubConfig,
    lead: &Profile,
    workers: &[Profile],
    _mock: bool,
) {
    // Parallel runs have one lead and never a reviewer.
    hub.lead_agent = lead.runtime_id().to_string();
    hub.reviewer_agent = None;
    hub.peer_review = false;
    let participants =
        std::iter::once((lead, "lead")).chain(workers.iter().map(|worker| (worker, "worker")));
    for (profile, role) in participants {
        let runtime = profile.runtime_id().to_string();
        if profile.engine == "api" {
            hub.api_profiles.insert(runtime.clone(), profile.clone());
        }
        let assignment = format!(
            "Your assignment: {} ({role}).\n{}",
            profile.name, profile.instructions
        );
        hub.roles.insert(runtime.clone(), assignment.clone());
        if profile.id != runtime {
            // Events carry the stable profile id, so also key the role by it
            // for CLI profiles whose runtime id is their engine name.
            hub.roles.insert(profile.id.clone(), assignment);
        }
    }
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
    fn conflict(message: impl Into<String>) -> Self {
        Self(StatusCode::CONFLICT, message.into())
    }
    fn internal(message: impl Into<String>) -> Self {
        Self(StatusCode::INTERNAL_SERVER_ERROR, message.into())
    }
}

/// Convert a failed precondition into a conflict response during confirmation.
fn as_conflict(error: ApiError) -> ApiError {
    ApiError::conflict(error.1)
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

fn demo_single_header<'a>(headers: &'a HeaderMap, name: &str) -> Result<Option<&'a str>, ApiError> {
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

/// Validate a browser Origin header against the loopback Host authority.
fn validate_demo_origin(raw: &str, host: &str, host_port: u16) -> Result<(), ApiError> {
    let forbidden = |message: &str| ApiError(StatusCode::FORBIDDEN, message.into());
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

/// Apply the same loopback, Origin, Sec-Fetch-Site and JSON body checks used
/// by the connection management endpoints to the regression demo route.
fn check_demo_request(method: &Method, headers: &HeaderMap) -> Result<(), ApiError> {
    let host_raw = demo_single_header(headers, "host")?
        .ok_or_else(|| ApiError::bad_request("Missing Host header"))?;
    let (host, port) =
        crate::connections::parse_loopback_authority(host_raw).map_err(|message| {
            ApiError(
                StatusCode::FORBIDDEN,
                format!("Invalid Host header: {message}"),
            )
        })?;
    let host_port = port.unwrap_or(80);
    let is_read = matches!(method.as_str(), "GET" | "HEAD");
    if let Some(origin) = demo_single_header(headers, "origin")? {
        validate_demo_origin(origin, &host, host_port)?;
    } else if !is_read {
        return Err(ApiError(
            StatusCode::FORBIDDEN,
            "Origin header is required".into(),
        ));
    }
    if let Some(site) = demo_single_header(headers, "sec-fetch-site")? {
        if site.trim().eq_ignore_ascii_case("cross-site") {
            return Err(ApiError(
                StatusCode::FORBIDDEN,
                "Cross-site requests are not allowed".into(),
            ));
        }
    }
    if !is_read {
        let content_type = demo_single_header(headers, "content-type")?.ok_or_else(|| {
            ApiError(
                StatusCode::UNSUPPORTED_MEDIA_TYPE,
                "Content-Type must be application/json".into(),
            )
        })?;
        let media = content_type.split(';').next().unwrap_or("").trim();
        if !media.eq_ignore_ascii_case("application/json") {
            return Err(ApiError(
                StatusCode::UNSUPPORTED_MEDIA_TYPE,
                "Content-Type must be application/json".into(),
            ));
        }
    }
    Ok(())
}

async fn regression_demo_guard(request: Request, next: Next) -> Response {
    match check_demo_request(request.method(), request.headers()) {
        Ok(()) => next.run(request).await,
        Err(error) => error.into_response(),
    }
}

fn regression_demo_routes() -> Router<DesktopState> {
    Router::new()
        .route("/api/regression-demo", post(regression_demo::demo))
        .layer(middleware::from_fn(regression_demo_guard))
}

/// Build the axum router (HTML assets + JSON API).
pub fn build_router(mut state: DesktopState) -> Router {
    // The desktop state owns the authoritative data directory used by
    // connection storage and pinned credentials.
    state.hub.data_dir = state.data_dir.clone();
    let router = assets::routes();
    #[cfg(windows)]
    let router = router.route(
        "/api/originals",
        get(originals::list).post(originals::update),
    );
    router
        .route("/api/config", get(get_config))
        .route("/api/example", post(example::run))
        .merge(regression_demo_routes())
        .route("/api/api-files", post(api_files::approve))
        .route("/api/projects", get(projects))
        .route("/api/projects/pick", post(pick_project))
        .route("/api/projects/remove", post(remove_project))
        .route("/api/memory/search", post(recall::search))
        .route("/api/registry", get(registry).post(save_registry))
        .route("/api/sessions", get(list_sessions).post(create_session))
        .route("/api/agent-metrics", get(agent_metrics::agent_metrics))
        .route("/api/preflight", get(workspaces::preflight))
        .route(
            "/api/project-policy",
            get(project_policy::get).put(project_policy::put),
        )
        .route("/api/sessions/{id}/cancel", post(cancel_session))
        .route(
            "/api/sessions/{id}/plan",
            get(plan_review::get_plan).patch(plan_review::patch_plan),
        )
        .route(
            "/api/sessions/{id}/plan/approve",
            post(plan_review::approve_plan),
        )
        .route("/api/sessions/{id}/recheck", post(recheck::recheck))
        .route("/api/sessions/{id}/recover", post(recover_session))
        .route("/api/sessions/{id}/steer", post(steer_session))
        .route("/api/sessions/{id}/changes", get(workspaces::changes))
        .route("/api/sessions/{id}/apply", post(workspaces::apply))
        .route("/api/sessions/{id}/undo", post(workspaces::undo))
        .route("/api/sessions/{id}/discard", post(workspaces::discard))
        .route(
            "/api/sessions/{id}/handoff-preview",
            post(handoffs::preview),
        )
        .route("/api/sessions/{id}/handoffs", post(handoffs::confirm))
        .route("/api/sessions/{id}/usage", get(usage::get))
        .route("/api/sessions/{id}", get(get_session))
        .route("/api/sessions/{id}/files", get(files::list_files))
        .route("/api/sessions/{id}/file", get(files::read_file))
        .route("/api/sessions/{id}/transcript", get(files::read_transcript))
        .route("/api/shutdown", post(shutdown))
        .merge(connections_api::routes())
        .merge(local_checks::routes())
        .with_state(state)
}

async fn cancel_session(
    State(state): State<DesktopState>,
    AxumPath(id): AxumPath<String>,
) -> Result<StatusCode, ApiError> {
    // A reviewed plan can be cancelled before dispatch (awaiting review) or
    // through either its planning session id or linked execution id.
    if let Some(plan) = state.sessions.plan_for_session(&id) {
        return plan_review::cancel_plan_session(&state, &id, &plan.session_id).await;
    }
    let tx = state.sessions.stops.lock().unwrap().remove(&id);
    let Some(tx) = tx else {
        // A restarted failed session has no live task, but cancelling its
        // durable pending recovery must still reject later stale requests.
        if state.sessions.recoveries.has_journal(&id) {
            state.sessions.recoveries.clear_session(&id);
            return Ok(StatusCode::ACCEPTED);
        }
        return Err(ApiError(
            StatusCode::CONFLICT,
            "Task is no longer active".into(),
        ));
    };
    // Close the steering handle immediately so a concurrent steer cannot bind
    // to a turn that is already being cancelled.
    if let Some(handle) = state
        .sessions
        .steers
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .remove(&id)
    {
        handle.close();
    }
    let _ = tx.send(());
    // Drop any paused recovery wait and durable journal immediately.
    state.sessions.recoveries.clear_session(&id);
    Ok(StatusCode::ACCEPTED)
}

/// Request body for resolving one paused project-scope API request.
#[derive(Debug, Deserialize)]
struct RecoverRequest {
    recovery_id: String,
    profile_id: String,
}

async fn recover_session(
    State(state): State<DesktopState>,
    AxumPath(id): AxumPath<String>,
    Json(body): Json<RecoverRequest>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let recovery_id = body.recovery_id.trim().to_string();
    let profile_id = body.profile_id.trim().to_string();
    if recovery_id.is_empty() || profile_id.is_empty() {
        return Err(ApiError::bad_request(
            "recovery_id and profile_id are required",
        ));
    }
    let record = state
        .sessions
        .get(&id)
        .ok_or_else(|| ApiError::not_found("session not found"))?;
    // A live waiter resolves in place exactly as before.
    match state
        .sessions
        .recoveries
        .resolve(&id, &recovery_id, &profile_id)
    {
        Ok(profile_id) => {
            if let Some(coordinator) = state.sessions.recoveries.coordinator(&id) {
                if let Err(error) = coordinator.remove_pending(&recovery_id) {
                    eprintln!("navo: cannot update recovery journal: {error}");
                }
            }
            return Ok(Json(json!({
                "ok": true,
                "recovery_id": recovery_id,
                "profile_id": profile_id,
            })));
        }
        Err(RecoveryResolveError::NotAllowed) => {
            return Err(ApiError::bad_request(
                "Selected recovery profile is not an approved editable API teammate",
            ))
        }
        Err(RecoveryResolveError::Stale) => {}
    }
    // After a restart there is no live waiter: a matching journal entry launches
    // one linked continuation through the validated create path.
    let Some(journal) = state.sessions.recoveries.journal_for(&id) else {
        return Err(ApiError::conflict("Recovery request is no longer pending"));
    };
    let Some(pending) = journal
        .pending
        .iter()
        .find(|pending| pending.id == recovery_id)
        .cloned()
    else {
        return Err(ApiError::conflict("Recovery request is no longer pending"));
    };
    if !pending.options.iter().any(|option| option.id == profile_id) {
        return Err(ApiError::bad_request(
            "Selected recovery profile is not an approved editable API teammate",
        ));
    }
    recovery::validate_restart_continuation(&state, &record, &journal)?;
    let journal = match state
        .sessions
        .recoveries
        .claim_restart(&id, &recovery_id, &profile_id)
    {
        Ok(journal) => journal,
        Err(recovery::ClaimError::Stale) => {
            return Err(ApiError::conflict("Recovery request is no longer pending"))
        }
        Err(recovery::ClaimError::NotAllowed) => {
            return Err(ApiError::bad_request(
                "Selected recovery profile is not an approved editable API teammate",
            ))
        }
        Err(recovery::ClaimError::Store(error)) => {
            eprintln!("navo: cannot consume recovery journal: {error}");
            return Err(ApiError::internal("Cannot consume recovery journal"));
        }
    };
    let continuation = journal
        .continuation(&pending, profile_id)
        .map_err(ApiError::conflict)?;
    let raw_request = journal.request.clone();
    // Box the large continuation future for the same stack reason as create_session.
    let record = Box::pin(create_session_inner(
        state,
        raw_request,
        Some(continuation),
        None,
    ))
    .await?;
    Ok(Json(json!({ "session_id": record.id })))
}

/// Request body for a same-turn steering instruction. `task` and `message`
/// are compatibility aliases for clients that reuse another payload name.
#[derive(Debug, Deserialize)]
struct SteerBody {
    #[serde(default)]
    text: Option<String>,
    #[serde(default)]
    task: Option<String>,
    #[serde(default)]
    message: Option<String>,
}

async fn steer_session(
    State(state): State<DesktopState>,
    AxumPath(id): AxumPath<String>,
    Json(body): Json<SteerBody>,
) -> Result<Response, ApiError> {
    let raw = body.text.or(body.task).or(body.message);
    let text = raw.unwrap_or_default().trim().to_string();
    if text.is_empty() {
        return Err(ApiError::bad_request("Steering message must not be empty"));
    }
    if text.chars().count() > MAX_SESSION_TASK_CHARS {
        return Err(ApiError::bad_request(format!(
            "Steering message exceeds {MAX_SESSION_TASK_CHARS} characters"
        )));
    }
    let session = state
        .sessions
        .get(&id)
        .ok_or_else(|| ApiError::not_found("session not found"))?;
    let handle = state
        .sessions
        .steers
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .get(&id)
        .cloned();
    let Some(handle) = handle else {
        if matches!(
            session.status,
            SessionStatus::Running | SessionStatus::Queued
        ) {
            return Err(ApiError::conflict(
                "This active run does not support same-turn steering",
            ));
        }
        return Err(ApiError::conflict("Session is not running"));
    };
    let (thread_id, turn_id) = handle
        .wait_binding(crate::codex::STEER_BINDING_TIMEOUT)
        .await
        .map_err(ApiError::conflict)?;
    state.sessions.apply_event(
        &id,
        CollaborationEvent::Steer {
            text: text.clone(),
            status: "accepted".into(),
            thread_id: thread_id.clone(),
            turn_id: turn_id.clone(),
            error: None,
        },
    );
    let outcome = handle.steer(text.clone()).await;
    match outcome {
        crate::codex::SteerOutcome::Delivered {
            turn_id: delivered_turn,
        } => {
            state.sessions.apply_event(
                &id,
                CollaborationEvent::Steer {
                    text,
                    status: "delivered".into(),
                    thread_id: thread_id.clone(),
                    turn_id: delivered_turn.clone(),
                    error: None,
                },
            );
            Ok((
                StatusCode::OK,
                Json(json!({
                    "status": "delivered",
                    "accepted": true,
                    "confirmed": true,
                    "thread_id": thread_id,
                    "turn_id": delivered_turn,
                })),
            )
                .into_response())
        }
        crate::codex::SteerOutcome::Unknown { reason } => {
            state.sessions.apply_event(
                &id,
                CollaborationEvent::Steer {
                    text,
                    status: "unknown".into(),
                    thread_id: thread_id.clone(),
                    turn_id: turn_id.clone(),
                    error: Some(reason.clone()),
                },
            );
            Ok((
                StatusCode::OK,
                Json(json!({
                    "status": "unknown",
                    "accepted": true,
                    "confirmed": false,
                    "thread_id": thread_id,
                    "turn_id": turn_id,
                    "message": reason,
                })),
            )
                .into_response())
        }
        crate::codex::SteerOutcome::Rejected { reason } => {
            state.sessions.apply_event(
                &id,
                CollaborationEvent::Steer {
                    text,
                    status: "rejected".into(),
                    thread_id: thread_id.clone(),
                    turn_id: turn_id.clone(),
                    error: Some(reason.clone()),
                },
            );
            Ok((
                StatusCode::CONFLICT,
                Json(json!({
                    "error": reason,
                    "status": "rejected",
                    "accepted": true,
                    "confirmed": false,
                    "thread_id": thread_id,
                    "turn_id": turn_id,
                })),
            )
                .into_response())
        }
    }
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
    validate_registry_connections(&state.data_dir, &next).map_err(ApiError::bad_request)?;
    next.revision += 1;
    next.save(&state.data_dir)
        .map_err(|e| ApiError::internal(e.to_string()))?;
    *current = next.clone();
    Ok(Json(next))
}

/// Every API profile must reference an existing saved connection.
fn validate_registry_connections(data_dir: &Path, registry: &Registry) -> Result<(), String> {
    for profile in &registry.profiles {
        if profile.engine != "api" {
            continue;
        }
        if profile.connection_id.trim().is_empty() {
            return Err(format!(
                "Agent \"{}\" requires a connection",
                profile.name.trim()
            ));
        }
        crate::connections::get(data_dir, &profile.connection_id).map_err(|_| {
            format!(
                "Agent \"{}\" references an unavailable connection",
                profile.name.trim()
            )
        })?;
    }
    Ok(())
}

/// Validate the digest-pinned file selections sent with a new session.
fn validate_api_file_refs(refs: &[ApiFileRef]) -> Result<(), ApiError> {
    if refs.len() > 32 {
        return Err(ApiError::bad_request("Select at most 32 files"));
    }
    let mut seen = HashSet::new();
    for file in refs {
        if file.path.trim().is_empty() || file.sha256.trim().is_empty() {
            return Err(ApiError::bad_request(
                "api_files entries require path and sha256",
            ));
        }
        if file.path.len() > 512 || file.sha256.len() > 128 {
            return Err(ApiError::bad_request("Invalid api_files entry"));
        }
        crate::delivery::api_patch::validate_path(&file.path)
            .map_err(|err| ApiError::bad_request(format!("Invalid api_files entry: {err:#}")))?;
        if !seen.insert(file.path.as_str()) {
            return Err(ApiError::bad_request("Duplicate selected file path"));
        }
    }
    Ok(())
}

/// Approve the selected files against the project preview and verify every
/// digest. Shared by API-only deliveries and parallel coding, where CLI
/// participants also edit only the approved file set.
fn approve_selected_files(project: &Path, refs: &[ApiFileRef]) -> Result<(), ApiError> {
    let paths: Vec<String> = refs.iter().map(|file| file.path.clone()).collect();
    let approved = crate::delivery::api_patch::approve(project, &paths)
        .map_err(|err| ApiError::bad_request(format!("Cannot approve selected files: {err:#}")))?;
    for requested in refs {
        let Some(file) = approved.iter().find(|file| file.path == requested.path) else {
            return Err(ApiError::bad_request(format!(
                "Selected file is unavailable: {}",
                requested.path
            )));
        };
        if !file.sha256.eq_ignore_ascii_case(&requested.sha256) {
            return Err(ApiError::conflict(format!(
                "Selected file changed since preview: {}",
                requested.path
            )));
        }
    }
    Ok(())
}

/// Validate exact connection revisions, availability and credentials for every
/// API agent involved in a new session. Returns the pinned revision map for
/// the execution hub and never exposes or stores secret values.
fn validate_api_connections(
    state: &DesktopState,
    assignment: Option<&Assignment>,
    workers: &[Profile],
    requested: &HashMap<String, u64>,
) -> Result<HashMap<String, u64>, ApiError> {
    let mut validated = HashMap::new();
    // Validate every revision the client pinned, including connections outside
    // the current assignment, so a stale client cannot send a silent update.
    for (id, revision) in requested {
        let connection = crate::connections::get(&state.data_dir, id)
            .map_err(|_| ApiError::bad_request("Unknown connection"))?;
        if connection.revision != *revision {
            return Err(ApiError::conflict(
                "Connection changed. Refresh before submitting.",
            ));
        }
        validated.insert(connection.id.clone(), connection.revision);
    }
    let mut profiles: Vec<&Profile> = Vec::new();
    if let Some(assignment) = assignment {
        profiles.push(&assignment.lead);
        if let Some(reviewer) = assignment.reviewer.as_ref() {
            profiles.push(reviewer);
        }
    }
    profiles.extend(workers.iter());
    for profile in profiles {
        if profile.engine != "api" {
            continue;
        }
        let connection =
            crate::connections::get(&state.data_dir, &profile.connection_id).map_err(|_| {
                ApiError::bad_request(format!(
                    "Connection for agent \"{}\" is unavailable",
                    profile.name.trim()
                ))
            })?;
        if !connection.enabled {
            return Err(ApiError::bad_request(format!(
                "Connection \"{}\" is disabled",
                connection.name.trim()
            )));
        }
        let Some(revision) = requested.get(&connection.id) else {
            return Err(ApiError::bad_request(format!(
                "Connection revision is required for agent \"{}\"",
                profile.name.trim()
            )));
        };
        if *revision != connection.revision {
            return Err(ApiError::conflict(
                "Connection changed. Refresh before submitting.",
            ));
        }
        let secret = crate::connections::secret(&state.data_dir, &connection).map_err(|_| {
            ApiError::conflict(format!(
                "Credentials for connection \"{}\" could not be verified. Refresh before submitting.",
                connection.name.trim()
            ))
        })?;
        if connection.auth_mode != "none" && secret.is_none() {
            return Err(ApiError::bad_request(format!(
                "Connection \"{}\" has no API key",
                connection.name.trim()
            )));
        }
        validated.insert(connection.id.clone(), connection.revision);
    }
    Ok(validated)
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
    .unwrap_or_else(|_| stable_workspace_path(&state.hub.workspace));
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
    let workspace = stable_workspace_path(&state.hub.workspace);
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
        "workspace": workspace.display().to_string(),
        "mock": state.mock,
        "max_rounds": state.hub.max_rounds,
        "lead_agent": state.hub.lead_agent,
        "peer_review": state.hub.peer_review,
        "turn_timeout_secs": state.hub.turn_timeout.as_secs(),
        "claude_program": state.hub.claude.program,
        "codex_program": state.hub.codex.program,
        "instance_id": state.sessions.instance_id.clone(),
    }))
}

async fn list_sessions(State(state): State<DesktopState>) -> Json<Vec<SessionSummary>> {
    let mut items = state.sessions.list();
    let hints = state.sessions.plans.store().status_hints();
    for item in &mut items {
        if let Some(hint) = hints.get(&item.id) {
            item.plan_status = Some(
                plan_review::hint_status(hint, &item.status)
                    .as_str()
                    .to_string(),
            );
            item.verification_mode = hint.verification_mode.clone();
            item.plan_revision = Some(hint.revision);
        }
    }
    Json(items)
}

async fn create_session(
    State(state): State<DesktopState>,
    Json(raw_request): Json<serde_json::Value>,
) -> Result<(StatusCode, Json<SessionRecord>), ApiError> {
    // Box the large session creation future so debug builds do not overflow
    // the worker stack while polling it.
    let record = Box::pin(create_session_inner(state, raw_request, None, None)).await?;
    Ok((StatusCode::CREATED, Json(record)))
}

/// Maximum characters accepted for one runtime parallel assignment task.
/// Matches the planner assignment limit so appended regression details still
/// pass the same validation inside parallel coding.
const RUNTIME_ASSIGNMENT_MAX_CHARS: usize = 4_000;

fn clip_runtime_text(text: &str, max_chars: usize) -> String {
    if text.chars().count() <= max_chars {
        text.to_owned()
    } else {
        text.chars().take(max_chars).collect()
    }
}

/// Append the approved regression case to the designated worker's runtime
/// assignment. Only the copy passed to delivery changes; the saved plan
/// snapshot stays exactly as approved. This keeps PATCH edits to the
/// regression path, name and expected behavior reaching the actual worker.
fn runtime_assignments_with_regression(
    assignments: &[crate::parallel::Assignment],
    verification: Option<&crate::delivery::targets::VerificationSpec>,
) -> Vec<crate::parallel::Assignment> {
    let mut runtime = assignments.to_vec();
    let Some(regression) = verification.and_then(|spec| spec.regression.as_ref()) else {
        return runtime;
    };
    let Some(assignment) = runtime
        .iter_mut()
        .find(|assignment| assignment.agent_id == regression.worker_id)
    else {
        return runtime;
    };
    let suffix = format!(
        "\n\nApproved regression test for worker {}:\n- Test file: {}\n- Case name: {}\n- Expected behavior: {}\nCreate or update this test in the assigned work so it fails on the original code and passes once the fix is applied.",
        regression.worker_id, regression.path, regression.name, regression.expected
    );
    let suffix = clip_runtime_text(&suffix, RUNTIME_ASSIGNMENT_MAX_CHARS);
    if assignment.task.contains(&suffix) {
        return runtime;
    }
    let remaining = RUNTIME_ASSIGNMENT_MAX_CHARS.saturating_sub(suffix.chars().count());
    let prefix = clip_runtime_text(assignment.task.trim_end(), remaining);
    assignment.task = format!("{prefix}{suffix}");
    runtime
}

/// Approved plan context used while validating an execution session.
struct ApprovedPlanBinding {
    plan_session_id: String,
    assignments: Vec<crate::parallel::Assignment>,
    team: Vec<Profile>,
    budget: BudgetReport,
    project_head: String,
    workspace: String,
    verification: Option<crate::delivery::targets::VerificationSpec>,
}

/// Shared validated session creation used by HTTP, plan approval and restart
/// continuations.
async fn create_session_inner(
    state: DesktopState,
    raw_request: serde_json::Value,
    continuation: Option<recovery::RecoveryContinuation>,
    mut plan_approval: Option<plan_review::PlanApproval>,
) -> Result<SessionRecord, ApiError> {
    let snapshot_request = recovery::sanitize_request_json(&raw_request)?;
    let mut request: CreateSessionRequest = serde_json::from_value(raw_request)
        .map_err(|err| ApiError(StatusCode::UNPROCESSABLE_ENTITY, err.to_string()))?;
    let mut requested_verification_mode =
        parse_verification_mode(request.verification_mode.as_deref())
            .map_err(ApiError::bad_request)?;
    let full_suite_confirmed = request.full_suite_confirmed;
    if let Some(cont) = &continuation {
        // Internal recovery args pin the original validated snapshot without
        // trusting new client choices. Parent linkage is applied after normal
        // parallel validation, which forbids handoff parents.
        request.project = Some(PathBuf::from(&cont.workspace));
        request.revision = Some(cont.registry_revision);
        request.connection_revisions = Some(cont.connection_revisions.clone());
    }
    if let Some(approval) = &plan_approval {
        request.project = Some(PathBuf::from(&approval.workspace));
        request.revision = Some(approval.registry_revision);
        request.connection_revisions = Some(approval.connection_revisions.clone());
    }
    let plan = request.delivery;
    if request.review_plan && request.parallel_ids.is_none() {
        return Err(ApiError::bad_request(
            "review_plan requires parallel coding",
        ));
    }
    if request.parallel_ids.is_some() {
        validate_parallel_options(&request, state.hub.peer_review)
            .map_err(ApiError::bad_request)?;
    }
    let parallel_requested = request.parallel_ids.is_some();
    let parallel_coding = parallel_requested && plan.is_some_and(|p| !p.check_only);
    let project_scope = request.project_scope;
    if project_scope && !parallel_coding {
        // Project-scope edits are only exposed to isolated parallel coding.
        return Err(ApiError::bad_request(
            "project_scope requires isolated parallel coding",
        ));
    }
    let review_plan = request.review_plan && parallel_coding;
    if request.review_plan && !review_plan {
        return Err(ApiError::bad_request(
            "review_plan requires isolated project_scope parallel coding",
        ));
    }
    if requested_verification_mode.is_some()
        && !(review_plan && project_scope && request.isolate && parallel_coding)
    {
        return Err(ApiError::bad_request(
            "verification_mode requires reviewed automatic isolated project_scope parallel coding",
        ));
    }
    if plan_approval.is_some() && !review_plan {
        return Err(ApiError::internal(
            "Approved plan execution requires review_plan",
        ));
    }
    // Resolve whether this validated run prepares a reviewable plan, executes
    // an approved plan, or resumes planning after an interrupted recovery.
    let mut prep_plan = false;
    let mut plan_binding: Option<ApprovedPlanBinding> = None;
    // Verification mode saved on the plan that a recovery continuation resumes.
    // A legacy recovery snapshot without a matching saved mode must never use
    // its request mode to waive full-suite consent.
    let mut continuation_saved_mode: Option<String> = None;
    if let Some(approval) = &plan_approval {
        plan_binding = Some(ApprovedPlanBinding {
            plan_session_id: approval.plan_session_id.clone(),
            assignments: approval.assignments.clone(),
            team: approval.team.clone(),
            budget: approval.budget.clone(),
            project_head: approval.project_head.clone(),
            workspace: approval.workspace.clone(),
            verification: approval.verification.clone(),
        });
    } else if let Some(cont) = &continuation {
        // A recovery continuation of a plan-backed session must always resolve
        // its plan: execution recovery reuses approved assignments while
        // planning recovery explicitly creates a new reviewable plan.
        if let Some(record) = state.sessions.plan_for_session(&cont.original_session_id) {
            if !review_plan {
                return Err(ApiError::conflict(
                    "Plan-backed recovery requires review_plan",
                ));
            }
            continuation_saved_mode = record.verification_mode.clone();
            let approved_child = record.execution_id.as_deref()
                == Some(cont.original_session_id.as_str())
                || record
                    .continuation_ids
                    .iter()
                    .any(|id| id == &cont.original_session_id);
            if approved_child {
                if matches!(
                    record.status,
                    plan_store::PlanStatus::Starting | plan_store::PlanStatus::Running
                ) {
                    plan_binding = Some(ApprovedPlanBinding {
                        plan_session_id: record.session_id.clone(),
                        assignments: record.assignments.clone(),
                        team: record.team.clone(),
                        budget: cont.budget.clone(),
                        project_head: record.project_head.clone(),
                        workspace: record.workspace.clone(),
                        verification: record.verification.clone(),
                    });
                } else {
                    return Err(ApiError::conflict(format!(
                        "Approved plan is no longer executable (status {}).",
                        record.status.as_str()
                    )));
                }
            } else if record.status == plan_store::PlanStatus::Planning
                || (record.status == plan_store::PlanStatus::Invalidated
                    && record.revision == 0
                    && record.reason.as_deref() == Some(plan_store::PLANNING_INTERRUPTED_REASON))
            {
                // Planning recovery always creates a new plan record that
                // must pass through review again before execution.
                prep_plan = true;
            } else {
                return Err(ApiError::conflict(format!(
                    "Approved plan is no longer executable (status {}).",
                    record.status.as_str()
                )));
            }
        } else if review_plan {
            return Err(ApiError::conflict(
                "Approved plan is unavailable for recovery",
            ));
        }
    } else if review_plan {
        prep_plan = true;
    }
    // A legacy recovery snapshot must not introduce a scoped verification
    // mode that the saved plan never authorized. Dropping it here also makes
    // the consent check below treat the run as an ordinary full suite.
    if continuation.is_some()
        && plan_binding.is_none()
        && requested_verification_mode.is_some()
        && requested_verification_mode.as_deref() != continuation_saved_mode.as_deref()
    {
        requested_verification_mode = None;
    }
    // A requested verification mode must resolve to its saved specification.
    if let Some(binding) = &plan_binding {
        if requested_verification_mode.is_some() && binding.verification.is_none() {
            return Err(ApiError::conflict(
                "Requested verification mode has no saved verification plan.",
            ));
        }
        if matches!(
            requested_verification_mode.as_deref(),
            Some("targeted" | "regression")
        ) && binding
            .verification
            .as_ref()
            .is_some_and(|spec| spec.scope == "suite")
        {
            return Err(ApiError::conflict(
                "Targeted or regression verification cannot widen to the full suite",
            ));
        }
    }
    let binding_scope = plan_binding
        .as_ref()
        .and_then(|binding| binding.verification.as_ref())
        .map(|spec| spec.scope.as_str());
    // A scoped verification mode only waives full-suite consent when it is
    // backed by an actual targeted specification. A legacy recovery snapshot
    // that merely names a mode cannot widen its run without explicit consent.
    let consent_mode = requested_verification_mode
        .as_deref()
        .filter(|_| match &plan_binding {
            Some(binding) => binding
                .verification
                .as_ref()
                .is_some_and(|spec| spec.scope == "targeted"),
            None if continuation.is_some() => {
                // Planning recovery may only waive consent when the saved plan
                // was created with the same scoped mode.
                requested_verification_mode.as_deref() == continuation_saved_mode.as_deref()
                    && continuation_saved_mode.is_some()
            }
            None => true,
        });
    if requires_full_suite_consent(
        plan.is_some(),
        consent_mode,
        binding_scope,
        full_suite_confirmed,
    ) {
        return Err(ApiError::bad_request(
            "Full-suite test runs require explicit confirmation: set full_suite_confirmed to true",
        ));
    }
    let parallel_ids = request.parallel_ids.take().unwrap_or_default();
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
    let api_files_requested = request.api_files.take().unwrap_or_default();
    let requested_revisions = request.connection_revisions.take().unwrap_or_default();
    validate_api_file_refs(&api_files_requested)?;
    let explicit_lead = request.lead_agent.is_some();
    let lead_agent = request
        .lead_agent
        .take()
        .unwrap_or_else(|| state.hub.lead_agent.clone());
    if lead_agent != "claude" && lead_agent != "codex" {
        return Err(ApiError::bad_request(
            "lead_agent must be 'claude' or 'codex'",
        ));
    }
    let peer_review = request.peer_review.unwrap_or(state.hub.peer_review);
    let project = stable_workspace_path(&resolve_project(&state, request.project.as_deref())?);
    let workspace = project.display().to_string();
    if let Some(cont) = &continuation {
        if workspace != cont.workspace {
            return Err(ApiError::conflict(
                "Recovery workspace changed since the snapshot",
            ));
        }
        let current_head = crate::workspace::discover_repository(&project)
            .map(|repo| repo.head)
            .map_err(|_| ApiError::conflict("Workspace is unavailable for recovery"))?;
        if current_head != cont.project_head {
            return Err(ApiError::conflict(
                "Workspace HEAD changed since the recovery snapshot",
            ));
        }
    }
    if let Some(binding) = &plan_binding {
        if workspace != binding.workspace {
            return Err(ApiError::conflict(
                "Approved plan workspace changed since approval",
            ));
        }
        let current_head = crate::workspace::discover_repository(&project)
            .map(|repo| repo.head)
            .map_err(|_| ApiError::conflict("Workspace is unavailable for recovery"))?;
        if current_head != binding.project_head {
            return Err(ApiError::conflict(
                "Workspace HEAD changed since the plan was approved",
            ));
        }
    }
    // A fresh verified task with no explicit choice uses the project's saved
    // implementer. Explicit profile, workflow and lead choices stay manual,
    // and projects without a policy keep the original global default.
    let mut effective_profile = request.profile_id.clone();
    if !check_only
        && !request.resume_candidate
        && request.profile_id.is_none()
        && request.workflow_id.is_none()
        && !explicit_lead
        && plan.is_some_and(|p| !p.check_only)
    {
        if let Some(policy) = project_policy::load(&state, &project)? {
            let implementer = policy.implementer_id.trim();
            if !implementer.is_empty() {
                effective_profile = Some(implementer.to_owned());
            }
        }
    }
    let (assignment, parallel_workers, registry_revision) = if check_only {
        (None, Vec::new(), 0)
    } else {
        let guard = state.sessions.registry.lock().unwrap();
        let registry = guard.as_ref().map_err(|e| ApiError::internal(e.clone()))?;
        if request.revision.is_some_and(|rev| rev != registry.revision) {
            return Err(ApiError(
                StatusCode::CONFLICT,
                "Agent configuration changed. Refresh before submitting.".into(),
            ));
        }
        let registry_revision = registry.revision;
        let (peer, reviewer, workflow) = if parallel_requested {
            (false, None, None)
        } else {
            (
                peer_review,
                request.reviewer_id.as_deref(),
                request.workflow_id.as_deref(),
            )
        };
        let assignment = registry
            .assign(
                effective_profile.as_deref().unwrap_or(&lead_agent),
                peer,
                reviewer,
                workflow,
            )
            .map_err(ApiError::bad_request)?;
        let workers = if parallel_requested {
            resolve_parallel_workers(registry, &assignment.lead, &parallel_ids)
                .map_err(ApiError::bad_request)?
        } else {
            Vec::new()
        };
        (Some(assignment), workers, registry_revision)
    };
    if let Some(cont) = &continuation {
        recovery::verify_team(&cont.team, assignment.as_ref(), &parallel_workers)
            .map_err(ApiError::conflict)?;
        recovery::validate_prior_budget(&cont.budget).map_err(ApiError::conflict)?;
    }
    if let Some(binding) = &plan_binding {
        recovery::verify_team(&binding.team, assignment.as_ref(), &parallel_workers)
            .map_err(ApiError::conflict)?;
        recovery::validate_prior_budget(&binding.budget).map_err(ApiError::conflict)?;
    }
    if parallel_coding {
        let lead = assignment
            .as_ref()
            .map(|assignment| &assignment.lead)
            .ok_or_else(|| ApiError::bad_request("Parallel coding requires a lead profile"))?;
        crate::parallel::coding::validate_edit_permissions(lead, &parallel_workers)
            .map_err(ApiError::bad_request)?;
    }
    let api_lead = assignment
        .as_ref()
        .map(|a| &a.lead)
        .filter(|profile| profile.engine == "api");
    if api_lead.is_some() && explicit_lead {
        return Err(ApiError::bad_request(
            "Omit lead_agent when selecting an API agent with profile_id",
        ));
    }
    // API agents pin exact connection revisions and usable credentials before
    // any session record or candidate workspace is created. Parallel workers
    // are validated here together with the lead so every participant's
    // connection is pinned before any work is enqueued.
    let validated_revisions = validate_api_connections(
        &state,
        assignment.as_ref(),
        &parallel_workers,
        &requested_revisions,
    )?;
    let api_involved = assignment.as_ref().is_some_and(|a| {
        a.lead.engine == "api"
            || a.reviewer
                .as_ref()
                .is_some_and(|reviewer| reviewer.engine == "api")
    }) || parallel_workers.iter().any(|worker| worker.engine == "api");
    let api_edits = if parallel_coding {
        if project_scope {
            // Project-scope parallel coding builds a filtered manifest from the
            // isolated candidate instead of using digest-pinned api_files.
            false
        } else {
            // Legacy parallel coding stages the same digest-pinned file
            // selection for every participant, including local CLI profiles.
            if api_files_requested.is_empty() {
                return Err(ApiError::bad_request(
                    "Parallel coding requires approved api_files for every participant",
                ));
            }
            approve_selected_files(&project, &api_files_requested)?;
            true
        }
    } else {
        match api_lead {
            Some(lead) if plan.is_some_and(|p| !p.check_only) => {
                if !lead.allow_edits {
                    return Err(ApiError::bad_request(
                        "The selected API agent is read-only. Enable edits to implement verified changes.",
                    ));
                }
                if !request.isolate {
                    return Err(ApiError::bad_request(
                        "API agents that edit files require an isolated verified task",
                    ));
                }
                if api_files_requested.is_empty() {
                    return Err(ApiError::bad_request(
                        "Select files for the API agent to edit",
                    ));
                }
                // A fresh isolation previews the project working tree; the
                // prepared candidate is checked against these digests in both
                // cases.
                if !request.resume_candidate {
                    approve_selected_files(&project, &api_files_requested)?;
                }
                true
            }
            _ => {
                if !api_files_requested.is_empty() {
                    return Err(ApiError::bad_request(
                        "Selected files require an isolated verified task with an API agent that allows edits",
                    ));
                }
                false
            }
        }
    };
    let lead_agent = assignment
        .as_ref()
        .map_or_else(|| "navo".to_owned(), |a| a.lead.runtime_id().to_owned());
    let peer_review = assignment.as_ref().is_some_and(|a| a.reviewer.is_some());
    // Opt-in app-server chat is only for a solo Codex chat with no delivery
    // plan, parallel workers, peer review or isolated candidate. Every other
    // path keeps the existing runner and rejects same-turn steering.
    let codex_app_chat = state.hub.codex_app_server
        && !check_only
        && plan.is_none()
        && !parallel_requested
        && !peer_review
        && lead_agent == "codex";
    let implementer_id = assignment
        .as_ref()
        .map(|a| a.lead.id.clone())
        .unwrap_or_default();
    let budget_lead = assignment
        .as_ref()
        .map(|a| a.lead.id.clone())
        .unwrap_or_else(|| lead_agent.clone());
    let budget_reviewer = assignment
        .as_ref()
        .and_then(|a| a.reviewer.as_ref().map(|p| p.id.clone()));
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
    let references = if let Some(cont) = &continuation {
        cont.references.clone()
    } else if let Some(approval) = &plan_approval {
        approval.references.clone()
    } else {
        recall::resolve(&state.sessions.lock(), &workspace, &request.references)?
    };
    let project_head = if let Some(cont) = &continuation {
        cont.project_head.clone()
    } else if let Some(binding) = &plan_binding {
        binding.project_head.clone()
    } else if project_scope && parallel_coding {
        crate::workspace::discover_repository(&project)
            .map(|repo| repo.head)
            .unwrap_or_default()
    } else {
        String::new()
    };
    let now = now_ms();
    let isolated = request.isolate;
    let request_limits = request.limits;
    // API and parallel chats must persist their usage ledger even without a
    // delivery plan.
    let report_budget = request.limits.is_some()
        || plan.is_some_and(|p| !p.check_only)
        || api_involved
        || parallel_requested;
    let resume_candidate = request.resume_candidate;
    let new_baseline = request.new_baseline;
    let api_edit_files = if api_edits {
        Some(api_files_requested)
    } else {
        None
    };
    let record_id = plan_approval
        .as_ref()
        .map(|approval| approval.execution_id.clone())
        .unwrap_or_else(|| uuid::Uuid::new_v4().to_string());
    if !plan_store::safe_plan_id(&record_id) {
        return Err(ApiError::internal("Invalid execution session id"));
    }
    let mut record = SessionRecord {
        references: references.clone(),
        id: record_id,
        task: task.clone(),
        parent_id: plan_approval
            .as_ref()
            .map(|approval| approval.plan_session_id.clone())
            .or_else(|| {
                continuation
                    .as_ref()
                    .map(|cont| cont.original_session_id.clone())
            })
            .or(request.parent_id),
        live: String::new(),
        usage: None,
        // A planning parent only prepares a reviewable plan and must not carry a
        // delivery record: otherwise the completed planning session would be
        // labeled as verified before any worker executed. The plan is preserved
        // on the PlanRecord and on the actual execution child instead.
        delivery: if prep_plan { None } else { plan },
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
        purpose: None,
        candidate_id: String::new(),
        implementer_id,
        idempotency_key: None,
        steerable: codex_app_chat,
    };
    // Persist the initial planning record before the session is exposed so a
    // failed save forbids any planning or dispatch work.
    if prep_plan {
        let team = {
            let mut team = Vec::new();
            if let Some(assignment) = assignment.as_ref() {
                team.push(assignment.lead.clone());
            }
            team.extend(parallel_workers.iter().cloned());
            team
        };
        let delivery = plan.ok_or_else(|| ApiError::internal("Plan delivery missing"))?;
        let initial_budget = continuation.as_ref().map(|cont| cont.budget.clone());
        let initial = plan_review::initial_plan_record(
            &record.id,
            &record.workspace,
            &project_head,
            &task,
            delivery,
            references.clone(),
            team,
            registry_revision,
            validated_revisions.clone(),
            new_baseline,
            initial_budget,
            requested_verification_mode.clone(),
            full_suite_confirmed,
        );
        if let Err(error) = state.sessions.plans.store().insert(initial) {
            return Err(ApiError::internal(format!(
                "Cannot save reviewed plan: {error:#}"
            )));
        }
        if let Some(cont) = &continuation {
            if cont.original_session_id != record.id {
                let due = now_ms();
                let original_id = cont.original_session_id.clone();
                if let Err(error) = state.sessions.plans.store().update(&original_id, |old| {
                    if old.status == plan_store::PlanStatus::Planning {
                        old.status = plan_store::PlanStatus::Invalidated;
                        old.reason = Some("Planning resumed in a new session.".to_string());
                        old.updated_at_ms = due;
                    }
                    Ok(())
                }) {
                    eprintln!("navo: cannot mark previous plan superseded: {error:#}");
                }
            }
        }
    }
    // Bind an approved recovery continuation explicitly to its plan before the
    // session is exposed, so only this child id (not arbitrary ancestry) can
    // resolve or cancel the plan.
    let bound_plan_continuation = if continuation.is_some() {
        plan_binding
            .as_ref()
            .map(|binding| binding.plan_session_id.clone())
    } else {
        None
    };
    if let Some(plan_session_id) = bound_plan_continuation.as_deref() {
        if let Err(error) = state
            .sessions
            .plans
            .store()
            .bind_continuation(plan_session_id, &record.id)
        {
            return Err(ApiError::conflict(format!(
                "Approved plan is no longer executable: {error:#}"
            )));
        }
    }
    let (stop, mut stopped) = tokio::sync::oneshot::channel();
    let wait_for = match state.sessions.append(&mut record, stop) {
        Ok(wait_for) => wait_for,
        Err(error) => {
            if prep_plan {
                state.sessions.plans.store().remove(&record.id);
            }
            if let Some(plan_session_id) = bound_plan_continuation.as_deref() {
                state
                    .sessions
                    .plans
                    .store()
                    .unbind_continuation(plan_session_id, &record.id);
            }
            return Err(error);
        }
    };
    let parent_id = record.parent_id.clone();

    let session_id = record.id.clone();
    let mut hub = state.hub.clone();
    let prompt_workspace = record.workspace.clone();
    let project_path = project.clone();
    let data_dir = state.data_dir.clone();
    hub.workspace = project;
    hub.data_dir = data_dir.clone();
    hub.api_files.clear();
    hub.project_scope = project_scope;
    hub.connection_revisions = validated_revisions.clone();
    let parallel_lead = if parallel_requested {
        assignment.as_ref().map(|a| a.lead.clone())
    } else {
        None
    };
    if let Some(assignment) = assignment.as_ref() {
        if parallel_requested {
            // Do not call `assignment.configure` for parallel requests: it
            // appends the lead's CLI model to the shared hub arguments, which
            // would leak into same-engine workers. Parallel configuration
            // updates roles, API profiles and lead/reviewer flags only, leaving
            // the base CLI arguments intact for each profile's own model
            // selection.
            configure_parallel_participants(
                &mut hub,
                &assignment.lead,
                &parallel_workers,
                state.mock,
            );
        } else {
            assignment.configure(&mut hub, state.mock);
        }
    }
    let recovery_team = if project_scope && parallel_coding {
        let mut team = Vec::new();
        if let Some(assignment) = assignment.as_ref() {
            team.push(assignment.lead.clone());
        }
        team.extend(parallel_workers.iter().cloned());
        team
    } else {
        Vec::new()
    };
    let recovery_continuation = continuation.is_some() || plan_approval.is_some();
    let continuation_prior_budget = continuation
        .as_ref()
        .map(|cont| cont.budget.clone())
        .or_else(|| {
            plan_approval
                .as_ref()
                .map(|approval| approval.budget.clone())
        });
    let continuation_limits = continuation_prior_budget
        .as_ref()
        .map(|budget| budget.limits);
    let mut approval_permit = plan_approval
        .as_mut()
        .and_then(|approval| approval.permit.take());
    let approved_assignments = plan_binding.as_ref().map(|binding| {
        runtime_assignments_with_regression(&binding.assignments, binding.verification.as_ref())
    });
    // Approved plan verification policy is captured before spawning so the
    // execution is scoped to the exact approved targets. It is never widened
    // by repairs, retries or recovery.
    let execution_verification = plan_binding
        .as_ref()
        .and_then(|binding| binding.verification.clone());
    let prep_suite = plan.map(|delivery| delivery.suite);
    let prep_verification_mode = requested_verification_mode.clone();
    let execution_plan_session = if prep_plan {
        None
    } else {
        plan_binding
            .as_ref()
            .map(|binding| binding.plan_session_id.clone())
    };
    let prep_project_head = project_head.clone();
    if project_scope && parallel_coding {
        let snapshot = recovery::RecoverySnapshot {
            workspace: record.workspace.clone(),
            project_head: project_head.clone(),
            request: snapshot_request.clone(),
            team: recovery_team.clone(),
            registry_revision,
            connection_revisions: hub.connection_revisions.clone(),
            references: references.clone(),
        };
        let manager = state.sessions.recoveries.manager();
        let coordinator = if let Some(cont) = continuation.as_ref() {
            recovery::RecoveryCoordinator::continuation(
                manager,
                session_id.clone(),
                snapshot,
                cont.outputs.clone(),
                cont.budget.clone(),
                cont.override_role.clone(),
                cont.override_invocation,
                cont.override_executor.clone(),
            )
        } else {
            recovery::RecoveryCoordinator::new(manager, session_id.clone(), snapshot)
        };
        state
            .sessions
            .recoveries
            .install_coordinator(&session_id, coordinator);
    }
    let recovery_scope = if project_scope && parallel_coding {
        Some(RecoveryScope {
            broker: state.sessions.recoveries.clone(),
            session_id: session_id.clone(),
            team: recovery_team,
        })
    } else {
        None
    };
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
            // Recovery continuations replay the original task and references
            // without appending intervening conversation turns to the prompt.
            let prompt = if check_only || recovery_continuation {
                Ok(task.clone())
            } else {
                sessions.conversation_prompt(parent_id.as_deref(), &prompt_workspace, &task)
            };
            let prompt = match prompt {
                Ok(prompt) => recall::with_context(prompt, &references),
                Err(error) => {
                    sessions.mark_failed_if_running(&session_id, error.1);
                    return;
                }
            };
            let _permit = match approval_permit.take() {
                Some(permit) => permit,
                None => sessions.lane.clone().acquire_owned().await.unwrap(),
            };
            let (steer_handle, mut steer_rx) = if codex_app_chat {
                let (handle, receiver) = crate::codex::SteerHandle::channel();
                sessions
                    .steers
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .insert(session_id.clone(), handle.clone());
                (Some(handle), Some(receiver))
            } else {
                (None, None)
            };
            if let Some(r) = sessions.lock().get_mut(&session_id) {
                r.status = SessionStatus::Running;
            }
            if let Some(plan_session_id) = execution_plan_session.as_ref() {
                plan_review::mark_plan_running(&sessions, plan_session_id);
            }
            // Recovery continuations inherit the exact cumulative prior budget
            // validated with the journal snapshot. Other turns keep the existing
            // handoff-only inheritance rule.
            let prior = if recovery_continuation {
                continuation_prior_budget.clone()
            } else {
                handoff_prior_budget(resume_candidate, || {
                    parent_id.as_deref().and_then(|pid| {
                        let history = sessions.lock();
                        history.get(pid).and_then(|p| p.budget.clone())
                    })
                })
            };
            let limits = if recovery_continuation {
                continuation_limits.unwrap_or_default()
            } else if resume_candidate {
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
                    if let Some(plan_session_id) = execution_plan_session.as_ref() {
                        plan_review::cancel_active_plan(&sessions, plan_session_id);
                    }
                    sessions.mark_failed_if_running(&session_id, format!("{err:#}"));
                    return;
                }
            };
            budget.set_profiles(&budget_lead, budget_reviewer.as_deref());
            if report_budget {
                active_budget = Some(budget.clone());
                sessions
                    .budgets
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .insert(session_id.clone(), budget.clone());
            }
            let work = Box::pin(async {
                if prep_plan {
                    let lead = parallel_lead
                        .clone()
                        .ok_or_else(|| anyhow!("Parallel coding requires a lead profile"))?;
                    plan_review::run_preparation(plan_review::PreparationInput {
                        plans: sessions.plans.clone(),
                        data_dir: data_dir.clone(),
                        session_id: session_id.clone(),
                        project: project_path.clone(),
                        project_head: prep_project_head.clone(),
                        task: task.clone(),
                        lead,
                        workers: parallel_workers.clone(),
                        hub: hub.clone(),
                        sink: sink.clone(),
                        budget: (*budget).clone(),
                        verification_mode: prep_verification_mode.clone(),
                        full_suite_confirmed,
                        suite: prep_suite.ok_or_else(|| anyhow!("Plan delivery missing"))?,
                    })
                    .await?;
                    return Ok(());
                }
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
                    // Persist the candidate identity as soon as the worktree
                    // exists so later handoff previews can bind to it.
                    let updated = {
                        let mut map = sessions.lock();
                        if let Some(r) = map.get_mut(&session_id) {
                            if r.candidate_id != prepared.candidate_id {
                                r.candidate_id = prepared.candidate_id.clone();
                                r.updated_at_ms = now_ms();
                                Some(r.clone())
                            } else {
                                None
                            }
                        } else {
                            None
                        }
                    };
                    if let Some(r) = updated {
                        sessions.persist(&r);
                    }
                    let execution_root = prepared.execution;
                    execution_hub.workspace = execution_root.clone();
                    execution_hub.project_scope = project_scope;
                    // Selected files are re-approved from the prepared candidate
                    // worktree and must match the previewed digests. Parallel
                    // coding stages the same selection for CLI and API profiles.
                    if let Some(selected) = api_edit_files.as_ref() {
                        let paths: Vec<String> =
                            selected.iter().map(|file| file.path.clone()).collect();
                        let approved = crate::delivery::api_patch::approve(&execution_root, &paths)
                            .map_err(|err| anyhow!("Cannot approve selected files: {err:#}"))?;
                        for requested in selected {
                            let Some(file) =
                                approved.iter().find(|file| file.path == requested.path)
                            else {
                                return Err(anyhow!(
                                    "Selected file is unavailable: {}",
                                    requested.path
                                ));
                            };
                            if !file.sha256.eq_ignore_ascii_case(&requested.sha256) {
                                return Err(anyhow!(
                                    "Selected file changed since preview: {}",
                                    requested.path
                                ));
                            }
                        }
                        execution_hub.api_files = approved;
                    }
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
                    // The delivery run and candidate finish share one approved
                    // verification scope so targeted tests never widen and the
                    // saved report binds to this exact candidate fingerprint.
                    let deliver_and_finish = async {
                        let result = match (parallel_coding, parallel_lead.as_ref()) {
                            (true, Some(lead)) => {
                                // Parallel coding plans, isolates worker edits and
                                // merges them inside delivery so the candidate still
                                // passes the normal independent verification and the
                                // existing apply/undo workflow.
                                Box::pin(crate::delivery::deliver_parallel_coding(
                                    &execution_hub,
                                    &prompt,
                                    plan,
                                    sink,
                                    &sessions.baselines,
                                    expected.as_deref(),
                                    lead.clone(),
                                    parallel_workers.clone(),
                                    approved_assignments.clone(),
                                ))
                                .await
                            }
                            _ => {
                                Box::pin(crate::delivery::deliver_with_baseline(
                                    &execution_hub,
                                    &prompt,
                                    plan,
                                    sink,
                                    &sessions.baselines,
                                    expected.as_deref(),
                                ))
                                .await
                            }
                        };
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
                            finish_result.map_err(|err| {
                                anyhow!("Cannot record candidate changes: {err:#}")
                            })?;
                            if let Some(event) = deferred_finished
                                .lock()
                                .unwrap_or_else(|e| e.into_inner())
                                .take()
                            {
                                sessions.apply_event(&session_id, event);
                            }
                        }
                        result
                    };
                    match execution_verification.clone() {
                        Some(spec) => {
                            crate::delivery::verification::scope(spec, deliver_and_finish).await
                        }
                        None => deliver_and_finish.await,
                    }
                } else if let Some(lead) = parallel_lead.as_ref() {
                    // Parallel ordinary chat runs inside the same budget and
                    // cancellation scope as sequential chat. The parallel
                    // module drives planning, concurrent worker calls and the
                    // lead synthesis while emitting standard turn events.
                    Box::pin(crate::parallel::run(
                        &execution_hub,
                        &prompt,
                        lead,
                        &parallel_workers,
                        sink,
                    ))
                    .await
                } else if codex_app_chat {
                    let (program, app_args) = execution_hub.codex_app_server_command();
                    let config = crate::config::AgentCliConfig {
                        program,
                        args: execution_hub.codex.args.clone(),
                    };
                    let handle = steer_handle
                        .clone()
                        .ok_or_else(|| anyhow!("Codex steering handle missing"))?;
                    let receiver = steer_rx
                        .take()
                        .ok_or_else(|| anyhow!("Codex steering receiver missing"))?;
                    Box::pin(crate::codex::run_chat_turn(crate::codex::ChatTurnRequest {
                        config,
                        app_args,
                        workspace: execution_hub.workspace.clone(),
                        timeout: execution_hub.turn_timeout,
                        role: execution_hub.roles.get("codex").cloned(),
                        prompt: prompt.clone(),
                        observer: sink.clone(),
                        steer: handle,
                        steer_rx: receiver,
                    }))
                    .await
                } else {
                    Box::pin(run_task_observed(&execution_hub, &prompt, sink))
                        .await
                        .map(|_| ())
                }
            });
            // Budget scope starts after the semaphore, around actual execution.
            let future = Baselines::scope(
                stable_workspace_path(&project_path),
                budget.scope(with_recovery_scope(recovery_scope, work)),
            );
            let execution_result = crate::runtime::PROGRESS
                .scope(stream, crate::runtime::METER.scope(meter, future))
                .await;
            match &execution_result {
                Ok(()) => {
                    if prep_plan {
                        // Preparation finished with a durably saved awaiting
                        // plan; mark the planning session complete so it no
                        // longer looks active or blocks shutdown.
                        let updated = {
                            let mut map = sessions.lock();
                            if let Some(r) = map.get_mut(&session_id) {
                                if matches!(
                                    r.status,
                                    SessionStatus::Running | SessionStatus::Queued
                                ) {
                                    r.status = SessionStatus::Completed;
                                    r.live.clear();
                                    r.updated_at_ms = now_ms();
                                    Some(r.clone())
                                } else {
                                    None
                                }
                            } else {
                                None
                            }
                        };
                        if let Some(r) = updated {
                            sessions.persist(&r);
                        }
                    }
                }
                Err(err) => {
                    let message = format!("{err:#}");
                    if prep_plan {
                        plan_review::mark_planning_failed(&sessions, &session_id, &message);
                    }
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
        if let Some(handle) = sessions
            .steers
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(&session_id)
        {
            handle.close();
        }
        let report = if report_budget {
            active_budget.as_ref().map(|budget| budget.report())
        } else {
            None
        };
        if prep_plan {
            if cancelled {
                plan_review::cancel_active_plan(&sessions, &session_id);
            }
        } else if let Some(plan_session_id) = execution_plan_session.as_ref() {
            plan_review::finish_plan_execution(
                &sessions,
                plan_session_id,
                cancelled,
                report.clone(),
            );
        }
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
        sessions.recoveries.clear_session(&session_id);
    });

    Ok(record)
}

async fn get_session(
    State(state): State<DesktopState>,
    AxumPath(id): AxumPath<String>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let record = state
        .sessions
        .get(&id)
        .ok_or_else(|| ApiError::not_found("session not found"))?;
    let mut pending = state.sessions.recoveries.pending_for(&id);
    let restart_pending = if record.status == SessionStatus::Failed {
        state.sessions.recoveries.restart_pending_for(&id)
    } else {
        Vec::new()
    };
    let restart_recoverable = !restart_pending.is_empty();
    for item in restart_pending {
        if !pending.iter().any(|existing| existing.id == item.id) {
            pending.push(item);
        }
    }
    let mut value =
        serde_json::to_value(&record).map_err(|err| ApiError::internal(err.to_string()))?;
    if let Some(object) = value.as_object_mut() {
        object.insert(
            "pending_recoveries".into(),
            serde_json::to_value(pending).map_err(|err| ApiError::internal(err.to_string()))?,
        );
        object.insert("restart_recoverable".into(), json!(restart_recoverable));
        if let Some(hint) = plan_review::plan_hint_for_session(&state, &id) {
            let status = plan_review::hint_status(&hint, &record.status);
            object.insert("plan_status".into(), json!(status.as_str()));
            object.insert("plan_revision".into(), json!(hint.revision));
            if let Some(mode) = hint.verification_mode {
                object.insert("verification_mode".into(), json!(mode));
            }
        }
    }
    Ok(Json(value))
}

/// Start the desktop web UI (and optionally the A2A endpoint is served separately).
pub async fn serve_desktop(
    mut hub: HubConfig,
    data_dir: PathBuf,
    port: u16,
    mock: bool,
    open_browser: bool,
) -> Result<()> {
    hub.workspace = stable_workspace_path(&hub.workspace);
    hub.data_dir = data_dir.clone();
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
    #[cfg(windows)]
    let result = {
        use std::os::windows::process::CommandExt;
        // Hide only the cmd launcher console; the browser window stays visible.
        std::process::Command::new("cmd")
            .args(["/C", "start", "", url])
            .creation_flags(windows_sys::Win32::System::Threading::CREATE_NO_WINDOW)
            .spawn()
    };
    #[cfg(target_os = "macos")]
    let result = std::process::Command::new("open").arg(url).spawn();
    #[cfg(not(any(windows, target_os = "macos")))]
    let result = std::process::Command::new("xdg-open").arg(url).spawn();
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

    #[test]
    fn api_labels_and_selected_file_refs_are_validated_without_cli_assumptions() {
        assert_eq!(lead_agent_label("claude"), "Claude Code");
        assert_eq!(lead_agent_label("codex"), "Codex");
        assert_eq!(lead_agent_label("navo"), "Navo");
        assert_eq!(lead_agent_label("api"), "API");
        assert_eq!(lead_agent_label("custom_agent"), "custom_agent");

        assert!(validate_api_file_refs(&[]).is_ok());
        let selected = ApiFileRef {
            path: "shipping.js".into(),
            sha256: "abc".into(),
        };
        assert!(validate_api_file_refs(std::slice::from_ref(&selected)).is_ok());
        assert!(validate_api_file_refs(&[selected.clone(), selected]).is_err());
        assert!(validate_api_file_refs(&[ApiFileRef {
            path: " ".into(),
            sha256: "abc".into(),
        }])
        .is_err());
        assert!(validate_api_file_refs(&[ApiFileRef {
            path: "../outside.js".into(),
            sha256: "abc".into(),
        }])
        .is_err());
    }

    #[test]
    fn registry_connection_validation_checks_saved_connections() {
        let dir = tempfile::tempdir().unwrap();
        assert!(validate_registry_connections(dir.path(), &Registry::default()).is_ok());
        let mut profile = Registry::default().profiles[0].clone();
        profile.id = "api_agent".into();
        profile.name = "API Agent".into();
        profile.engine = "api".into();
        profile.model = "model-a".into();
        profile.connection_id = "missing".into();
        profile.allow_edits = true;
        let mut registry = Registry::default();
        registry.profiles.push(profile);
        assert!(validate_registry_connections(dir.path(), &registry).is_err());
    }

    fn parallel_profile(id: &str, engine: &str, enabled: bool) -> Profile {
        Profile {
            id: id.into(),
            name: format!("Name {id}"),
            engine: engine.into(),
            model: if engine == "api" {
                "model-a".into()
            } else {
                String::new()
            },
            instructions: format!("Instructions for {id}"),
            enabled,
            connection_id: if engine == "api" {
                "conn-1".into()
            } else {
                String::new()
            },
            allow_edits: false,
        }
    }

    fn parallel_request(profile_id: Option<&str>, workers: &[&str]) -> CreateSessionRequest {
        CreateSessionRequest {
            references: Vec::new(),
            task: "Analyze the question".into(),
            lead_agent: None,
            peer_review: Some(false),
            profile_id: profile_id.map(str::to_owned),
            reviewer_id: None,
            workflow_id: None,
            revision: None,
            project: None,
            delivery: None,
            parent_id: None,
            isolate: false,
            limits: None,
            resume_candidate: false,
            new_baseline: false,
            api_files: None,
            project_scope: false,
            connection_revisions: None,
            parallel_ids: Some(workers.iter().map(|id| (*id).to_owned()).collect()),
            review_plan: false,
            verification_mode: None,
            full_suite_confirmed: false,
        }
    }

    #[test]
    fn parallel_request_validation_checks_worker_counts_and_incompatible_options() {
        assert!(
            validate_parallel_options(&parallel_request(Some("lead"), &["a", "b"]), true).is_ok()
        );
        let eight = ["a", "b", "c", "d", "e", "f", "g", "h"];
        assert!(validate_parallel_options(&parallel_request(Some("lead"), &eight), true).is_ok());
        for bad in [
            &["a"][..],
            &["a", "b", "c", "d", "e", "f", "g", "h", "i"][..],
        ] {
            let error =
                validate_parallel_options(&parallel_request(Some("lead"), bad), true).unwrap_err();
            assert!(error.contains("2 to 8"), "{error}");
        }
        for bad in [&["a", "a"][..], &["a", " "][..], &["a", ""][..]] {
            assert!(validate_parallel_options(&parallel_request(Some("lead"), bad), true).is_err());
        }
        assert!(validate_parallel_options(&parallel_request(None, &["a", "b"]), true).is_err());
        assert!(validate_parallel_options(&parallel_request(Some(""), &["a", "b"]), true).is_err());

        let mut request = parallel_request(Some("lead"), &["a", "b"]);
        request.peer_review = Some(true);
        assert!(validate_parallel_options(&request, true)
            .unwrap_err()
            .contains("peer_review"));
        let mut request = parallel_request(Some("lead"), &["a", "b"]);
        request.peer_review = None;
        assert!(validate_parallel_options(&request, true)
            .unwrap_err()
            .contains("peer_review"));
        assert!(validate_parallel_options(&request, false).is_ok());

        let mut request = parallel_request(Some("lead"), &["a", "b"]);
        request.reviewer_id = Some("a".into());
        assert!(validate_parallel_options(&request, true).is_err());
        let mut request = parallel_request(Some("lead"), &["a", "b"]);
        request.workflow_id = Some("flow".into());
        assert!(validate_parallel_options(&request, true).is_err());
        let mut request = parallel_request(Some("lead"), &["a", "b"]);
        request.delivery = Some(crate::delivery::Plan {
            suite: crate::delivery::Suite::Node,
            repairs: 0,
            check_only: false,
        });
        assert!(validate_parallel_options(&request, true)
            .unwrap_err()
            .contains("isolated"));
        let mut request = parallel_request(Some("lead"), &["a", "b"]);
        request.lead_agent = Some("claude".into());
        assert!(validate_parallel_options(&request, true).is_err());
        let mut request = parallel_request(Some("lead"), &["a", "b"]);
        request.isolate = true;
        assert!(validate_parallel_options(&request, true).is_err());
        let mut request = parallel_request(Some("lead"), &["a", "b"]);
        request.resume_candidate = true;
        assert!(validate_parallel_options(&request, true).is_err());
        let mut request = parallel_request(Some("lead"), &["a", "b"]);
        request.new_baseline = true;
        assert!(validate_parallel_options(&request, true).is_err());
        let mut request = parallel_request(Some("lead"), &["a", "b"]);
        request.api_files = Some(vec![ApiFileRef {
            path: "shipping.js".into(),
            sha256: "abc".into(),
        }]);
        assert!(validate_parallel_options(&request, true).is_err());
    }

    fn parallel_coding_request() -> CreateSessionRequest {
        let mut request = parallel_request(Some("lead"), &["a", "b"]);
        request.delivery = Some(crate::delivery::Plan {
            suite: crate::delivery::Suite::Node,
            repairs: 0,
            check_only: false,
        });
        request.isolate = true;
        request.api_files = Some(vec![ApiFileRef {
            path: "shipping.js".into(),
            sha256: "abc".into(),
        }]);
        request
    }

    #[test]
    fn parallel_coding_validation_requires_isolated_delivery_files_and_no_reviewer() {
        assert!(validate_parallel_options(&parallel_coding_request(), true).is_ok());

        let mut request = parallel_coding_request();
        request.delivery = Some(crate::delivery::Plan {
            suite: crate::delivery::Suite::Node,
            repairs: 0,
            check_only: true,
        });
        assert!(validate_parallel_options(&request, true)
            .unwrap_err()
            .contains("local test"));

        let mut request = parallel_coding_request();
        request.delivery = Some(crate::delivery::Plan {
            suite: crate::delivery::Suite::Node,
            repairs: 1,
            check_only: false,
        });
        assert!(validate_parallel_options(&request, true)
            .unwrap_err()
            .contains("repairs"));

        let mut request = parallel_coding_request();
        request.isolate = false;
        assert!(validate_parallel_options(&request, true)
            .unwrap_err()
            .contains("isolated"));

        for files in [None::<Vec<ApiFileRef>>, Some(Vec::new())] {
            let mut request = parallel_coding_request();
            request.api_files = files;
            assert!(validate_parallel_options(&request, true)
                .unwrap_err()
                .contains("api_files"));
        }

        let mutators: [fn(&mut CreateSessionRequest); 6] = [
            |request: &mut CreateSessionRequest| request.reviewer_id = Some("a".into()),
            |request: &mut CreateSessionRequest| request.peer_review = Some(true),
            |request: &mut CreateSessionRequest| request.workflow_id = Some("flow".into()),
            |request: &mut CreateSessionRequest| request.parent_id = Some("parent".into()),
            |request: &mut CreateSessionRequest| request.resume_candidate = true,
            |request: &mut CreateSessionRequest| request.lead_agent = Some("claude".into()),
        ];
        for mutate in mutators {
            let mut request = parallel_coding_request();
            mutate(&mut request);
            assert!(validate_parallel_options(&request, false).is_err());
        }
    }

    #[test]
    fn parallel_coding_project_scope_replaces_api_files_only_for_isolated_coding() {
        let mut request = parallel_coding_request();
        request.api_files = None;
        request.project_scope = true;
        assert!(validate_parallel_options(&request, true).is_ok());

        // An explicitly empty api_files list is the same as no selection.
        let mut request = parallel_coding_request();
        request.api_files = Some(Vec::new());
        request.project_scope = true;
        assert!(validate_parallel_options(&request, true).is_ok());

        // project_scope and digest-pinned approvals are mutually exclusive.
        let mut request = parallel_coding_request();
        request.project_scope = true;
        assert!(validate_parallel_options(&request, true)
            .unwrap_err()
            .contains("api_files"));

        // Project scope never relaxes isolation, repair, reviewer or handoff rules.
        let mut request = parallel_coding_request();
        request.api_files = None;
        request.project_scope = true;
        request.isolate = false;
        assert!(validate_parallel_options(&request, true)
            .unwrap_err()
            .contains("isolated"));
        // Project scope allows automatic repair attempts within the existing cap.
        let mut request = parallel_coding_request();
        request.api_files = None;
        request.project_scope = true;
        request.delivery = Some(crate::delivery::Plan {
            suite: crate::delivery::Suite::Node,
            repairs: 1,
            check_only: false,
        });
        assert!(validate_parallel_options(&request, true).is_ok());
        let mut request = parallel_coding_request();
        request.api_files = None;
        request.project_scope = true;
        request.delivery = Some(crate::delivery::Plan {
            suite: crate::delivery::Suite::Node,
            repairs: 4,
            check_only: false,
        });
        assert!(validate_parallel_options(&request, true)
            .unwrap_err()
            .contains("3 repair"));
        let mut request = parallel_coding_request();
        request.api_files = None;
        request.project_scope = true;
        request.reviewer_id = Some("a".into());
        assert!(validate_parallel_options(&request, true).is_err());
        let mut request = parallel_coding_request();
        request.api_files = None;
        request.project_scope = true;
        request.parent_id = Some("parent".into());
        assert!(validate_parallel_options(&request, true).is_err());

        // Project scope is only available to isolated parallel coding.
        let mut request = parallel_coding_request();
        request.api_files = None;
        request.project_scope = true;
        request.delivery = Some(crate::delivery::Plan {
            suite: crate::delivery::Suite::Node,
            repairs: 0,
            check_only: true,
        });
        assert!(validate_parallel_options(&request, true)
            .unwrap_err()
            .contains("project_scope"));
        let mut request = parallel_request(Some("lead"), &["a", "b"]);
        request.project_scope = true;
        assert!(validate_parallel_options(&request, true)
            .unwrap_err()
            .contains("project_scope"));
    }

    #[test]
    fn project_scope_defaults_to_false_for_requests_and_hub_configuration() {
        let request: CreateSessionRequest = serde_json::from_value(serde_json::json!({
            "task": "Implement the change"
        }))
        .unwrap();
        assert!(!request.project_scope);
        assert!(!request.review_plan);
        assert!(!request.full_suite_confirmed);
        assert!(request.verification_mode.is_none());
        assert!(!HubConfig::new(".").project_scope);
    }

    #[test]
    fn verification_mode_requires_reviewed_automatic_coding_and_supported_suites() {
        let mut request = parallel_coding_request();
        request.api_files = None;
        request.project_scope = true;
        request.review_plan = true;
        request.verification_mode = Some("targeted".into());
        assert!(validate_parallel_options(&request, true).is_ok());

        request.verification_mode = Some("regression".into());
        assert!(validate_parallel_options(&request, true).is_ok());

        request.verification_mode = Some("unknown".into());
        assert!(validate_parallel_options(&request, true).is_err());

        // Targeted verification is Node/Cargo only.
        request.verification_mode = Some("targeted".into());
        request.delivery = Some(crate::delivery::Plan {
            suite: crate::delivery::Suite::Python,
            repairs: 0,
            check_only: false,
        });
        assert!(validate_parallel_options(&request, true).is_err());

        // Regression verification is Node only.
        request.verification_mode = Some("regression".into());
        request.delivery = Some(crate::delivery::Plan {
            suite: crate::delivery::Suite::Cargo,
            repairs: 0,
            check_only: false,
        });
        assert!(validate_parallel_options(&request, true).is_err());

        // Verification mode cannot be requested without reviewed coding.
        let mut request = parallel_coding_request();
        request.api_files = None;
        request.project_scope = true;
        request.verification_mode = Some("targeted".into());
        assert!(validate_parallel_options(&request, true).is_err());
    }

    #[test]
    fn review_plan_requires_automatic_isolated_project_scope_coding() {
        let mut request = parallel_coding_request();
        request.api_files = None;
        request.project_scope = true;
        request.review_plan = true;
        assert!(validate_parallel_options(&request, true).is_ok());

        let mut legacy = parallel_coding_request();
        legacy.review_plan = true;
        assert!(validate_parallel_options(&legacy, true)
            .unwrap_err()
            .contains("review_plan"));

        let mut chat = parallel_request(Some("lead"), &["a", "b"]);
        chat.review_plan = true;
        assert!(validate_parallel_options(&chat, true)
            .unwrap_err()
            .contains("review_plan"));
    }

    #[test]
    fn parallel_coding_participants_reject_only_read_only_api_profiles() {
        let mut lead = parallel_profile("lead", "claude", true);
        let mut cli_worker = parallel_profile("worker_a", "codex", true);
        let mut api_worker = parallel_profile("worker_b", "api", true);
        lead.allow_edits = true;
        cli_worker.allow_edits = true;
        api_worker.allow_edits = true;
        assert!(crate::parallel::coding::validate_edit_permissions(
            &lead,
            &[cli_worker.clone(), api_worker.clone()]
        )
        .is_ok());

        // CLI profiles do not use allow_edits, so a false value must be allowed.
        cli_worker.allow_edits = false;
        assert!(crate::parallel::coding::validate_edit_permissions(
            &lead,
            &[cli_worker.clone(), api_worker.clone()]
        )
        .is_ok());

        let mut read_only_cli_lead = lead.clone();
        read_only_cli_lead.allow_edits = false;
        assert!(crate::parallel::coding::validate_edit_permissions(
            &read_only_cli_lead,
            &[cli_worker.clone(), api_worker.clone()]
        )
        .is_ok());

        api_worker.allow_edits = false;
        let error = crate::parallel::coding::validate_edit_permissions(
            &lead,
            &[cli_worker.clone(), api_worker.clone()],
        )
        .unwrap_err();
        assert!(error.contains("edits"), "{error}");

        let error = crate::parallel::coding::validate_edit_permissions(
            &read_only_cli_lead,
            &[cli_worker, api_worker],
        )
        .unwrap_err();
        assert!(error.contains("edits"), "{error}");

        let mut read_only_api_lead = parallel_profile("lead_api", "api", true);
        read_only_api_lead.allow_edits = false;
        let error = crate::parallel::coding::validate_edit_permissions(
            &read_only_api_lead,
            &[parallel_profile("worker_c", "claude", true)],
        )
        .unwrap_err();
        assert!(error.contains("edits"), "{error}");
    }

    #[test]
    fn parallel_workers_must_exist_be_enabled_distinct_and_differ_from_lead() {
        let mut registry = Registry::default();
        registry
            .profiles
            .push(parallel_profile("lead", "api", true));
        registry
            .profiles
            .push(parallel_profile("worker_a", "api", true));
        registry
            .profiles
            .push(parallel_profile("worker_b", "codex", true));
        registry
            .profiles
            .push(parallel_profile("sleeping", "api", false));
        let lead = registry.profiles[2].clone();
        assert_eq!(lead.id, "lead");

        let workers =
            resolve_parallel_workers(&registry, &lead, &["worker_a".into(), "worker_b".into()])
                .unwrap();
        assert_eq!(
            workers.iter().map(|p| p.id.as_str()).collect::<Vec<_>>(),
            ["worker_a", "worker_b"]
        );

        assert!(
            resolve_parallel_workers(&registry, &lead, &["worker_a".into()])
                .unwrap_err()
                .contains("2 to 8")
        );
        assert!(
            resolve_parallel_workers(&registry, &lead, &["lead".into(), "worker_a".into()])
                .unwrap_err()
                .contains("different from the lead")
        );
        assert!(resolve_parallel_workers(
            &registry,
            &lead,
            &["worker_a".into(), "worker_a".into()]
        )
        .unwrap_err()
        .contains("distinct"));
        assert!(
            resolve_parallel_workers(&registry, &lead, &["ghost".into(), "worker_a".into()])
                .unwrap_err()
                .contains("Unknown worker")
        );
        assert!(resolve_parallel_workers(
            &registry,
            &lead,
            &["sleeping".into(), "worker_a".into()]
        )
        .unwrap_err()
        .contains("disabled"));
    }

    #[test]
    fn parallel_participants_populate_api_profiles_and_roles() {
        let lead = parallel_profile("lead", "api", true);
        let api_worker = parallel_profile("worker_a", "api", true);
        let cli_worker = parallel_profile("helper", "codex", true);
        let mut hub = HubConfig::new(".");
        configure_parallel_participants(&mut hub, &lead, &[api_worker, cli_worker], false);
        assert!(hub.api_profiles.contains_key("lead"));
        assert!(hub.api_profiles.contains_key("worker_a"));
        assert!(!hub.api_profiles.contains_key("helper"));
        assert!(hub.roles["lead"].contains("Instructions for lead"));
        assert!(hub.roles["worker_a"].contains("Instructions for worker_a"));
        // CLI events use the stable profile id while dispatch uses the engine.
        assert!(hub.roles["helper"].contains("Instructions for helper"));
        assert!(hub.roles["codex"].contains("Instructions for helper"));
    }

    #[test]
    fn parallel_configuration_isolates_same_engine_cli_worker_models() {
        let mut lead = parallel_profile("lead_claude", "claude", true);
        lead.model = "model-lead".into();
        let mut worker_a = parallel_profile("worker_claude_a", "claude", true);
        worker_a.model = "model-worker-a".into();
        let mut worker_b = parallel_profile("worker_claude_b", "claude", true);
        worker_b.model = "model-worker-b".into();
        let fallback_worker = parallel_profile("worker_codex", "codex", true);
        let workers = vec![worker_a, worker_b, fallback_worker];

        let mut hub = HubConfig::new(".");
        // Simulate a genuine base CLI configuration with its own fallback model.
        hub.claude
            .args
            .extend(["--model".into(), "base-claude".into()]);
        hub.codex.args.push("--base-flag".into());
        let base_claude_args = hub.claude.args.clone();
        let base_codex_args = hub.codex.args.clone();

        configure_parallel_participants(&mut hub, &lead, &workers, false);

        // No participant appends model flags to the shared CLI arguments, so
        // same-engine workers cannot receive the lead's or another worker's model.
        assert_eq!(hub.claude.args, base_claude_args);
        assert_eq!(hub.codex.args, base_codex_args);
        assert!(!hub
            .claude
            .args
            .windows(2)
            .any(|pair| pair[0] == "--model" && pair[1] == "model-lead"));
        // Parallel chat is a single-lead run without a reviewer.
        assert_eq!(hub.lead_agent, "claude");
        assert_eq!(hub.reviewer_agent, None);
        assert!(!hub.peer_review);
        // Each profile retains its own model and empty-model fallback signal.
        assert_eq!(lead.model, "model-lead");
        assert_eq!(workers[0].model, "model-worker-a");
        assert_eq!(workers[1].model, "model-worker-b");
        assert!(workers[2].model.is_empty());
        // Stable profile roles stay distinct even for the same CLI engine.
        assert!(hub.roles["lead_claude"].contains("Instructions for lead_claude"));
        assert!(hub.roles["worker_claude_a"].contains("Instructions for worker_claude_a"));
        assert!(hub.roles["worker_claude_b"].contains("Instructions for worker_claude_b"));
        assert!(hub.roles["worker_codex"].contains("Instructions for worker_codex"));
    }

    #[test]
    fn parallel_connection_pins_cover_every_api_worker() {
        let folder = tempfile::tempdir().unwrap();
        let data_dir = folder.path().to_path_buf();
        let hub = HubConfig::new(&data_dir);
        let state = DesktopState {
            hub,
            data_dir: data_dir.clone(),
            mock: false,
            sessions: SessionStore::load(data_dir.clone()),
        };
        let connection = crate::connections::save(
            &data_dir,
            crate::connections::SaveConnection {
                id: None,
                revision: None,
                name: "Local gateway".into(),
                base_url: "http://127.0.0.1:11434".into(),
                protocol: "openai_chat".into(),
                auth_mode: "none".into(),
                api_key: None,
                enabled: true,
                stream: false,
            },
        )
        .unwrap();
        let mut worker = parallel_profile("worker_a", "api", true);
        worker.connection_id = connection.id.clone();
        let workers = vec![worker];

        let missing =
            validate_api_connections(&state, None, &workers, &HashMap::new()).unwrap_err();
        assert_eq!(missing.0, StatusCode::BAD_REQUEST);
        assert!(missing.1.contains("Connection revision is required"));

        let stale = validate_api_connections(
            &state,
            None,
            &workers,
            &HashMap::from([(connection.id.clone(), connection.revision + 1)]),
        )
        .unwrap_err();
        assert_eq!(stale.0, StatusCode::CONFLICT);

        let pinned = validate_api_connections(
            &state,
            None,
            &workers,
            &HashMap::from([(connection.id.clone(), connection.revision)]),
        )
        .unwrap();
        assert_eq!(pinned.get(&connection.id), Some(&connection.revision));
    }

    #[test]
    fn restored_history_uses_stable_workspace_identity_and_keeps_missing_projects() {
        let data = tempfile::tempdir().unwrap();
        let root = tempfile::tempdir().unwrap();
        let root_path = stable_workspace_path(root.path());
        let project = root_path.join("Project One");
        std::fs::create_dir_all(&project).unwrap();
        let expected = stable_workspace_path(&project).display().to_string();
        let sessions = data.path().join("sessions");
        std::fs::create_dir_all(&sessions).unwrap();
        #[cfg(windows)]
        let legacy = project.display().to_string().replace('\\', "/");
        #[cfg(not(windows))]
        let legacy = project.display().to_string();
        let missing = root_path.join("Removed Project").display().to_string();
        for (id, workspace) in [
            ("legacy-alias", legacy.as_str()),
            ("missing-project", missing.as_str()),
            ("empty-workspace", ""),
        ] {
            let row = serde_json::json!({
                "id": id,
                "task": id,
                "workspace": workspace,
                "status": "completed",
                "created_at_ms": 1,
                "updated_at_ms": 1,
                "events": []
            });
            std::fs::write(sessions.join(format!("{id}.json")), row.to_string()).unwrap();
        }
        let store = SessionStore::load(data.path().to_path_buf());
        assert_eq!(store.get("legacy-alias").unwrap().workspace, expected);
        assert_eq!(store.get("missing-project").unwrap().workspace, missing);
        assert_eq!(store.get("empty-workspace").unwrap().workspace, "");
        // Loading history must not remove or rewrite recorded session files.
        for id in ["legacy-alias", "missing-project", "empty-workspace"] {
            assert!(sessions.join(format!("{id}.json")).is_file());
        }
    }

    #[test]
    fn legacy_full_suite_consent_is_required_for_fresh_approval_and_recovery() {
        // Legacy fresh requests, approved legacy plans and legacy recovery
        // snapshots all lack a scoped mode/spec and need recorded consent.
        assert!(requires_full_suite_consent(true, None, None, false));
        assert!(!requires_full_suite_consent(true, None, None, true));
        assert!(requires_full_suite_consent(
            true,
            None,
            Some("suite"),
            false
        ));
        // Targeted/regression modes and targeted specs are already scoped.
        assert!(!requires_full_suite_consent(
            true,
            Some("targeted"),
            None,
            false
        ));
        assert!(!requires_full_suite_consent(
            true,
            Some("regression"),
            Some("targeted"),
            false
        ));
        assert!(!requires_full_suite_consent(
            true,
            None,
            Some("targeted"),
            false
        ));
        assert!(!requires_full_suite_consent(false, None, None, false));
    }

    #[test]
    fn runtime_regression_assignment_follows_edited_spec_without_touching_saved_plan() {
        let saved = vec![
            crate::parallel::Assignment {
                agent_id: "w1".into(),
                task: "Fix the shipping fee".into(),
                acceptance: None,
            },
            crate::parallel::Assignment {
                agent_id: "w2".into(),
                task: "Add the regression test".into(),
                acceptance: Some("Keep existing tests passing".into()),
            },
        ];
        let spec = crate::delivery::targets::VerificationSpec {
            scope: "targeted".into(),
            targets: vec!["shipping.regression.test.js".into()],
            regression: Some(crate::delivery::targets::RegressionSpec {
                case_id: "shipping-100".into(),
                worker_id: "w2".into(),
                expected: "fee(100) returns 0".into(),
                path: "shipping.regression.test.js".into(),
                name: "free shipping at 100".into(),
                new_file: true,
            }),
            reason: "reproduce the missing boundary".into(),
            ..Default::default()
        };
        let runtime = runtime_assignments_with_regression(&saved, Some(&spec));
        assert_eq!(saved[0].task, "Fix the shipping fee");
        assert_eq!(saved[1].task, "Add the regression test");
        assert_eq!(runtime[0].task, saved[0].task);
        assert!(runtime[1].task.contains("shipping.regression.test.js"));
        assert!(runtime[1].task.contains("free shipping at 100"));
        assert!(runtime[1].task.contains("fee(100) returns 0"));
        assert_eq!(runtime[1].acceptance, saved[1].acceptance);

        // A later PATCH-edited regression specification reaches the worker's
        // runtime copy even though the saved plan keeps its original text.
        let mut edited = spec;
        if let Some(regression) = edited.regression.as_mut() {
            regression.path = "shipping.boundary.test.js".into();
            regression.name = "boundary at 100".into();
            regression.expected = "fee(100) is free".into();
        }
        let runtime = runtime_assignments_with_regression(&saved, Some(&edited));
        assert!(runtime[1].task.contains("shipping.boundary.test.js"));
        assert!(runtime[1].task.contains("boundary at 100"));
        assert!(runtime[1].task.contains("fee(100) is free"));
        assert!(!runtime[1].task.contains("free shipping at 100"));
        assert_eq!(saved[1].task, "Add the regression test");
    }

    #[test]
    fn regression_demo_route_requires_same_origin_json_post() {
        let mut headers = HeaderMap::new();
        headers.insert("host", "127.0.0.1:8080".parse().unwrap());
        headers.insert("origin", "http://127.0.0.1:8080".parse().unwrap());
        headers.insert("content-type", "application/json".parse().unwrap());
        assert!(check_demo_request(&Method::POST, &headers).is_ok());

        let mut cross = headers.clone();
        cross.insert("origin", "http://evil.example:8080".parse().unwrap());
        assert_eq!(
            check_demo_request(&Method::POST, &cross).unwrap_err().0,
            StatusCode::FORBIDDEN
        );

        let mut missing = HeaderMap::new();
        missing.insert("host", "127.0.0.1:8080".parse().unwrap());
        missing.insert("content-type", "application/json".parse().unwrap());
        assert_eq!(
            check_demo_request(&Method::POST, &missing).unwrap_err().0,
            StatusCode::FORBIDDEN
        );

        let mut wrong_type = headers;
        wrong_type.insert("content-type", "text/plain".parse().unwrap());
        assert_eq!(
            check_demo_request(&Method::POST, &wrong_type)
                .unwrap_err()
                .0,
            StatusCode::UNSUPPORTED_MEDIA_TYPE
        );
    }
}
