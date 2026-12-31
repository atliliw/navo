//! Durable pending recovery journals for project-scope parallel coding (P1-03).
//!
//! A journal is written only while a project-scope API call is paused for an
//! explicit recovery choice. It stores the validated original request snapshot,
//! team profiles, pinned revisions, project HEAD, cumulative budget report,
//! bounded successful API outputs keyed by role and ordered invocation, and the
//! pending recovery descriptor. Journals never contain prompts or credentials
//! and are never returned directly by an HTTP handler.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use anyhow::{bail, Result};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::registry::{Assignment, Profile};
use crate::runtime::budget::BudgetReport;

use super::{
    ApiError, CreateSessionRequest, DesktopState, PendingRecovery, RecoveryOption, SessionRecord,
    SessionStatus,
};

/// Current durable recovery journal schema version.
pub(crate) const JOURNAL_VERSION: u32 = 1;
/// Directory under the application data directory holding recovery journals.
const RECOVERY_DIR: &str = "recoveries";
/// Maximum bytes cached for one successful API output.
const MAX_CACHED_OUTPUT_BYTES: usize = 512 * 1024;
/// Maximum combined cached output bytes for one session.
const MAX_CACHED_TOTAL_BYTES: usize = 8 * 1024 * 1024;
/// Maximum number of cached successful API calls for one session.
const MAX_CACHED_ENTRIES: usize = 1024;

/// One successful API call output cached for deterministic replay.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub(crate) struct CachedOutput {
    pub role: String,
    pub invocation: u64,
    pub output: String,
    #[serde(default)]
    pub duration_ms: u64,
}

/// One persisted pending recovery request.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub(crate) struct StoredPendingRecovery {
    pub id: String,
    pub agent_id: String,
    pub invocation: u64,
    pub options: Vec<RecoveryOption>,
}

/// Durable snapshot for one project-scope session awaiting an explicit choice.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub(crate) struct RecoveryJournal {
    pub version: u32,
    pub session_id: String,
    pub workspace: String,
    pub project_head: String,
    pub request: Value,
    pub team: Vec<Profile>,
    pub registry_revision: u64,
    pub connection_revisions: HashMap<String, u64>,
    #[serde(default)]
    pub budget: Option<BudgetReport>,
    #[serde(default)]
    pub outputs: Vec<CachedOutput>,
    #[serde(default)]
    pub pending: Vec<StoredPendingRecovery>,
    /// Resolved reference excerpts captured when the original run started.
    #[serde(default)]
    pub resolved_references: Vec<super::Excerpt>,
    pub updated_at_ms: u64,
}

/// Validated snapshot inherited by a linked continuation session.
#[derive(Debug, Clone)]
pub(crate) struct RecoveryContinuation {
    pub original_session_id: String,
    pub workspace: String,
    pub project_head: String,
    pub registry_revision: u64,
    pub connection_revisions: HashMap<String, u64>,
    pub team: Vec<Profile>,
    pub budget: BudgetReport,
    pub outputs: Vec<CachedOutput>,
    pub references: Vec<super::Excerpt>,
    pub override_role: String,
    pub override_invocation: u64,
    pub override_executor: String,
}

/// Snapshot fields captured when a project-scope session starts.
#[derive(Debug, Clone)]
pub(crate) struct RecoverySnapshot {
    pub workspace: String,
    pub project_head: String,
    pub request: Value,
    pub team: Vec<Profile>,
    pub registry_revision: u64,
    pub connection_revisions: HashMap<String, u64>,
    pub references: Vec<super::Excerpt>,
}

/// In-memory state for one live project-scope session.
struct CoordinatorState {
    counters: HashMap<String, u64>,
    outputs: Vec<CachedOutput>,
    pending: Vec<StoredPendingRecovery>,
    budget: Option<BudgetReport>,
    /// Restart-only role executor selection: (role, failed invocation, executor, sticky).
    /// Sticky selections apply to every invocation of that same role in this run.
    override_executor: Option<(String, u64, String, bool)>,
    cancelled: bool,
}

/// Shared replay/cache state installed for one live session.
pub(crate) struct RecoveryCoordinator {
    manager: Arc<RecoveryManager>,
    session_id: String,
    snapshot: RecoverySnapshot,
    state: Mutex<CoordinatorState>,
}

impl RecoveryCoordinator {
    /// Create coordinator state for a fresh project-scope session.
    pub(crate) fn new(
        manager: Arc<RecoveryManager>,
        session_id: String,
        snapshot: RecoverySnapshot,
    ) -> Arc<Self> {
        Arc::new(Self {
            manager,
            session_id,
            snapshot,
            state: Mutex::new(CoordinatorState {
                counters: HashMap::new(),
                outputs: Vec::new(),
                pending: Vec::new(),
                budget: None,
                override_executor: None,
                cancelled: false,
            }),
        })
    }

    /// Create coordinator state for a linked continuation with inherited cache.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn continuation(
        manager: Arc<RecoveryManager>,
        session_id: String,
        snapshot: RecoverySnapshot,
        outputs: Vec<CachedOutput>,
        budget: BudgetReport,
        override_role: String,
        override_invocation: u64,
        override_executor: String,
    ) -> Arc<Self> {
        Arc::new(Self {
            manager,
            session_id,
            snapshot,
            state: Mutex::new(CoordinatorState {
                counters: HashMap::new(),
                outputs,
                pending: Vec::new(),
                budget: Some(budget),
                // Restart continuations keep the selected executor for the
                // failed role across all later invocations in this run.
                override_executor: Some((
                    override_role,
                    override_invocation,
                    override_executor,
                    true,
                )),
                cancelled: false,
            }),
        })
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, CoordinatorState> {
        self.state.lock().unwrap_or_else(|error| error.into_inner())
    }

    /// Allocate the next ordered invocation number for one original role.
    pub(crate) fn next_invocation(&self, role: &str) -> u64 {
        let mut state = self.lock();
        let next = state.counters.entry(role.to_owned()).or_insert(0);
        *next = next.saturating_add(1);
        *next
    }

    /// Return a cached successful output for an exact role and invocation.
    pub(crate) fn cached_output(&self, role: &str, invocation: u64) -> Option<CachedOutput> {
        self.lock()
            .outputs
            .iter()
            .find(|entry| entry.role == role && entry.invocation == invocation)
            .cloned()
    }

    /// Resolve the executor override for one role invocation.
    ///
    /// Live recoveries select a one-shot executor for exactly the failed
    /// invocation. Restart continuations keep the selected executor for the
    /// failed invocation and every subsequent invocation of that same role.
    pub(crate) fn take_executor_override(&self, role: &str, invocation: u64) -> Option<String> {
        let mut state = self.lock();
        let (matches, sticky) = match state.override_executor.as_ref() {
            Some((override_role, override_invocation, _, sticky)) => {
                // Sticky overrides cover all invocations of the selected role,
                // including the original failed invocation.
                let matches =
                    override_role == role && (*sticky || *override_invocation == invocation);
                (matches, *sticky)
            }
            None => (false, false),
        };
        if !matches {
            return None;
        }
        if sticky {
            state
                .override_executor
                .as_ref()
                .map(|(_, _, executor, _)| executor.clone())
        } else {
            state
                .override_executor
                .take()
                .map(|(_, _, executor, _)| executor)
        }
    }

    /// Persist a new pending recovery snapshot at pause time.
    pub(crate) fn pause(
        &self,
        pending: PendingRecovery,
        role: &str,
        invocation: u64,
        budget: Option<BudgetReport>,
    ) -> Result<()> {
        let mut state = self.lock();
        if state.cancelled {
            bail!("Recovery was cancelled");
        }
        let mut next_pending = state.pending.clone();
        next_pending.retain(|entry| entry.id != pending.id);
        next_pending.push(StoredPendingRecovery {
            id: pending.id,
            agent_id: role.to_owned(),
            invocation,
            options: pending.options,
        });
        let next_budget = budget.clone().or_else(|| state.budget.clone());
        let journal = self.journal(&next_pending, next_budget.clone(), &state.outputs);
        self.manager.write(&journal)?;
        state.pending = next_pending;
        state.budget = next_budget;
        Ok(())
    }

    /// Record one successful API output, updating an active pending journal.
    pub(crate) fn record_success(
        &self,
        role: &str,
        invocation: u64,
        output: &str,
        duration_ms: u64,
        budget: Option<BudgetReport>,
    ) -> Result<()> {
        let mut state = self.lock();
        if state.cancelled {
            return Ok(());
        }
        let mut changed = false;
        if let Some(budget) = budget {
            state.budget = Some(budget);
            changed = true;
        }
        if output.len() <= MAX_CACHED_OUTPUT_BYTES {
            let existing = state
                .outputs
                .iter()
                .position(|entry| entry.role == role && entry.invocation == invocation);
            let previous = existing
                .map(|index| state.outputs[index].output.len())
                .unwrap_or(0);
            let total: usize = state
                .outputs
                .iter()
                .map(|entry| entry.output.len())
                .sum::<usize>()
                .saturating_sub(previous)
                .saturating_add(output.len());
            let count_ok = existing.is_some() || state.outputs.len() < MAX_CACHED_ENTRIES;
            if count_ok && total <= MAX_CACHED_TOTAL_BYTES {
                let entry = CachedOutput {
                    role: role.to_owned(),
                    invocation,
                    output: output.to_owned(),
                    duration_ms,
                };
                if let Some(index) = existing {
                    state.outputs[index] = entry;
                } else {
                    state.outputs.push(entry);
                }
                changed = true;
            }
        }
        if changed && !state.pending.is_empty() {
            let journal = self.journal(&state.pending, state.budget.clone(), &state.outputs);
            self.manager.write(&journal)?;
        }
        Ok(())
    }

    /// Remove one pending recovery after a live choice or wait termination.
    pub(crate) fn remove_pending(&self, recovery_id: &str) -> Result<()> {
        let mut state = self.lock();
        if state.cancelled {
            return Ok(());
        }
        let before = state.pending.len();
        state.pending.retain(|entry| entry.id != recovery_id);
        if state.pending.len() == before {
            return Ok(());
        }
        if state.pending.is_empty() {
            self.manager.remove(&self.session_id);
        } else {
            let journal = self.journal(&state.pending, state.budget.clone(), &state.outputs);
            self.manager.write(&journal)?;
        }
        Ok(())
    }

    /// Stop all future journal writes for a cancelled or finished session.
    pub(crate) fn cancel(&self) {
        let mut state = self.lock();
        state.cancelled = true;
        state.pending.clear();
        state.override_executor = None;
    }

    fn journal(
        &self,
        pending: &[StoredPendingRecovery],
        budget: Option<BudgetReport>,
        outputs: &[CachedOutput],
    ) -> RecoveryJournal {
        RecoveryJournal {
            version: JOURNAL_VERSION,
            session_id: self.session_id.clone(),
            workspace: self.snapshot.workspace.clone(),
            project_head: self.snapshot.project_head.clone(),
            request: self.snapshot.request.clone(),
            team: self.snapshot.team.clone(),
            registry_revision: self.snapshot.registry_revision,
            connection_revisions: self.snapshot.connection_revisions.clone(),
            budget,
            outputs: outputs.to_vec(),
            pending: pending.to_vec(),
            resolved_references: self.snapshot.references.clone(),
            updated_at_ms: super::now_ms(),
        }
    }
}

/// Process-local durable recovery store and live coordinator registry.
pub(crate) struct RecoveryManager {
    data_dir: Option<PathBuf>,
    journals: Mutex<HashMap<String, RecoveryJournal>>,
    coordinators: Mutex<HashMap<String, Arc<RecoveryCoordinator>>>,
}

impl Default for RecoveryManager {
    fn default() -> Self {
        Self {
            data_dir: None,
            journals: Mutex::new(HashMap::new()),
            coordinators: Mutex::new(HashMap::new()),
        }
    }
}

/// Durable claim failure for one restart recovery request.
pub(crate) enum ClaimError {
    Stale,
    NotAllowed,
    Store(String),
}

/// Validate a safe session id used as a recovery journal filename.
fn safe_session_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 80
        && id
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'_' || byte == b'-')
}

fn is_link(meta: &std::fs::Metadata) -> bool {
    crate::workspace::is_link_metadata(meta)
}

/// Structural journal validation used at load time so malformed durable
/// recovery entries fail closed instead of being advertised as recoverable.
fn valid_loaded_journal(journal: &RecoveryJournal) -> bool {
    if journal.version != JOURNAL_VERSION
        || !safe_session_id(&journal.session_id)
        || journal.workspace.trim().is_empty()
        || journal.project_head.trim().is_empty()
        || journal.team.is_empty()
        || !journal.request.is_object()
        || validate_snapshot_request(journal).is_err()
    {
        return false;
    }
    let Some(budget) = &journal.budget else {
        return false;
    };
    if validate_prior_budget(budget).is_err() {
        return false;
    }
    if journal.pending.is_empty() {
        return false;
    }
    let mut pending_ids = HashSet::new();
    for pending in &journal.pending {
        if pending.id.is_empty()
            || pending.id.len() > 200
            || !safe_session_id(&pending.agent_id)
            || pending.options.is_empty()
            || !pending_ids.insert(pending.id.as_str())
        {
            return false;
        }
        let mut option_ids = HashSet::new();
        for option in &pending.options {
            if !safe_session_id(&option.id) || !option_ids.insert(option.id.as_str()) {
                return false;
            }
        }
    }
    true
}

impl RecoveryManager {
    /// Load persisted journals from `<data_dir>/recoveries/`.
    pub(crate) fn load(data_dir: &Path) -> Self {
        let dir = data_dir.join(RECOVERY_DIR);
        let mut journals = HashMap::new();
        if let Ok(entries) = std::fs::read_dir(&dir) {
            for entry in entries.flatten() {
                let path = entry.path();
                if path.extension().and_then(|ext| ext.to_str()) != Some("json") {
                    continue;
                }
                let Ok(meta) = std::fs::symlink_metadata(&path) else {
                    continue;
                };
                if is_link(&meta) || !meta.is_file() {
                    continue;
                }
                let Some(stem) = path.file_stem().and_then(|stem| stem.to_str()) else {
                    continue;
                };
                if !safe_session_id(stem) {
                    continue;
                }
                let Ok(bytes) = std::fs::read(&path) else {
                    continue;
                };
                let Ok(journal) = serde_json::from_slice::<RecoveryJournal>(&bytes) else {
                    continue;
                };
                if journal.session_id != stem || !valid_loaded_journal(&journal) {
                    continue;
                }
                journals.insert(journal.session_id.clone(), journal);
            }
        }
        Self {
            data_dir: Some(data_dir.to_path_buf()),
            journals: Mutex::new(journals),
            coordinators: Mutex::new(HashMap::new()),
        }
    }

    fn journals_lock(&self) -> std::sync::MutexGuard<'_, HashMap<String, RecoveryJournal>> {
        self.journals
            .lock()
            .unwrap_or_else(|error| error.into_inner())
    }

    fn coordinators_lock(
        &self,
    ) -> std::sync::MutexGuard<'_, HashMap<String, Arc<RecoveryCoordinator>>> {
        self.coordinators
            .lock()
            .unwrap_or_else(|error| error.into_inner())
    }

    /// Register the live coordinator for a project-scope session.
    pub(crate) fn install_coordinator(
        &self,
        session_id: &str,
        coordinator: Arc<RecoveryCoordinator>,
    ) {
        self.coordinators_lock()
            .insert(session_id.to_owned(), coordinator);
    }

    /// Current live coordinator for a session, if any.
    pub(crate) fn coordinator(&self, session_id: &str) -> Option<Arc<RecoveryCoordinator>> {
        self.coordinators_lock().get(session_id).cloned()
    }

    /// Persist one journal atomically and refresh the in-memory snapshot.
    pub(crate) fn write(&self, journal: &RecoveryJournal) -> Result<()> {
        if !safe_session_id(&journal.session_id) {
            bail!("Invalid recovery journal session id");
        }
        let mut map = self.journals_lock();
        if let Some(data_dir) = &self.data_dir {
            let dir = data_dir.join(RECOVERY_DIR);
            std::fs::create_dir_all(&dir)?;
            let target = dir.join(format!("{}.json", journal.session_id));
            let temp = dir.join(format!(
                ".{}.{}.tmp",
                journal.session_id,
                uuid::Uuid::new_v4()
            ));
            let bytes = serde_json::to_vec_pretty(journal)?;
            std::fs::write(&temp, bytes)?;
            std::fs::rename(&temp, &target)?;
        }
        map.insert(journal.session_id.clone(), journal.clone());
        Ok(())
    }

    /// Remove one session's journal from memory and disk.
    pub(crate) fn remove(&self, session_id: &str) {
        if !safe_session_id(session_id) {
            return;
        }
        let mut map = self.journals_lock();
        map.remove(session_id);
        if let Some(data_dir) = &self.data_dir {
            let path = data_dir
                .join(RECOVERY_DIR)
                .join(format!("{session_id}.json"));
            match std::fs::remove_file(&path) {
                Ok(()) => {}
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
                Err(error) => {
                    eprintln!("navo: cannot remove recovery journal: {error}");
                }
            }
        }
    }

    /// Cancel a session's live coordinator and clear its journal.
    pub(crate) fn cancel_session(&self, session_id: &str) {
        let coordinator = self.coordinators_lock().remove(session_id);
        if let Some(coordinator) = coordinator {
            coordinator.cancel();
        }
        self.remove(session_id);
    }

    /// Stored journal snapshot for one session.
    pub(crate) fn journal_for(&self, session_id: &str) -> Option<RecoveryJournal> {
        self.journals_lock().get(session_id).cloned()
    }

    /// Public pending descriptors for a restarted failed session.
    pub(crate) fn restart_pending_for(&self, session_id: &str) -> Vec<PendingRecovery> {
        self.journals_lock()
            .get(session_id)
            .map(|journal| {
                journal
                    .pending
                    .iter()
                    .map(|pending| PendingRecovery {
                        id: pending.id.clone(),
                        agent_id: pending.agent_id.clone(),
                        options: pending.options.clone(),
                    })
                    .collect()
            })
            .unwrap_or_default()
    }

    /// Whether a session has any durable pending recovery.
    pub(crate) fn has_journal(&self, session_id: &str) -> bool {
        self.journals_lock()
            .get(session_id)
            .is_some_and(|journal| !journal.pending.is_empty())
    }

    /// Drop journals whose session is no longer a failed restart candidate.
    pub(crate) fn prune(&self, keep: impl Fn(&str) -> bool) {
        let stale: Vec<String> = self
            .journals_lock()
            .keys()
            .filter(|id| !keep(id))
            .cloned()
            .collect();
        for id in stale {
            self.remove(&id);
        }
    }

    /// Atomically consume one restart pending entry before launching a continuation.
    pub(crate) fn claim(
        &self,
        session_id: &str,
        recovery_id: &str,
        profile_id: &str,
    ) -> std::result::Result<RecoveryJournal, ClaimError> {
        let mut map = self.journals_lock();
        let Some(journal) = map.get(session_id) else {
            return Err(ClaimError::Stale);
        };
        let Some(pending) = journal
            .pending
            .iter()
            .find(|pending| pending.id == recovery_id)
        else {
            return Err(ClaimError::Stale);
        };
        if !pending.options.iter().any(|option| option.id == profile_id) {
            return Err(ClaimError::NotAllowed);
        }
        let claimed = journal.clone();
        // Remove from memory and delete durably before returning so concurrent
        // or repeated requests cannot launch the same recovery twice.
        map.remove(session_id);
        if let Some(data_dir) = &self.data_dir {
            if safe_session_id(session_id) {
                let path = data_dir
                    .join(RECOVERY_DIR)
                    .join(format!("{session_id}.json"));
                match std::fs::remove_file(&path) {
                    Ok(()) => {}
                    Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
                    Err(error) => return Err(ClaimError::Store(error.to_string())),
                }
            }
        }
        Ok(claimed)
    }
}

impl RecoveryJournal {
    /// Build the validated continuation input for one pending recovery.
    pub(crate) fn continuation(
        &self,
        pending: &StoredPendingRecovery,
        executor_id: String,
    ) -> std::result::Result<RecoveryContinuation, String> {
        let Some(budget) = self.budget.clone() else {
            return Err("No budget snapshot is available for this recovery".into());
        };
        Ok(RecoveryContinuation {
            original_session_id: self.session_id.clone(),
            workspace: self.workspace.clone(),
            project_head: self.project_head.clone(),
            registry_revision: self.registry_revision,
            connection_revisions: self.connection_revisions.clone(),
            team: self.team.clone(),
            budget,
            outputs: self.outputs.clone(),
            references: self.resolved_references.clone(),
            override_role: pending.agent_id.clone(),
            override_invocation: pending.invocation,
            override_executor: executor_id,
        })
    }
}

/// Keep only known request fields from the submitted JSON body.
pub(crate) fn sanitize_request_json(raw: &Value) -> Result<Value, ApiError> {
    let Some(object) = raw.as_object() else {
        return Err(ApiError::bad_request("Invalid request body"));
    };
    const FIELDS: [&str; 21] = [
        "references",
        "task",
        "lead_agent",
        "peer_review",
        "profile_id",
        "reviewer_id",
        "workflow_id",
        "revision",
        "project",
        "delivery",
        "parent_id",
        "isolate",
        "limits",
        "resume_candidate",
        "new_baseline",
        "api_files",
        "project_scope",
        "connection_revisions",
        "review_plan",
        "verification_mode",
        "full_suite_confirmed",
    ];
    let mut clean = serde_json::Map::new();
    for field in FIELDS {
        if let Some(value) = object.get(field) {
            clean.insert(field.to_owned(), value.clone());
        }
    }
    if let Some(value) = object.get("parallel_ids") {
        clean.insert("parallel_ids".to_owned(), value.clone());
    }
    Ok(Value::Object(clean))
}

pub(crate) fn same_profile(left: &Profile, right: &Profile) -> bool {
    left.id == right.id
        && left.name == right.name
        && left.engine == right.engine
        && left.model == right.model
        && left.instructions == right.instructions
        && left.enabled == right.enabled
        && left.connection_id == right.connection_id
        && left.allow_edits == right.allow_edits
}

/// Verify the current assigned team still matches the fixed journal snapshot.
pub(crate) fn verify_team(
    team: &[Profile],
    assignment: Option<&Assignment>,
    workers: &[Profile],
) -> std::result::Result<(), String> {
    let Some(assignment) = assignment else {
        return Err("Recovery team is unavailable".into());
    };
    if assignment.reviewer.is_some() {
        return Err("Recovery team changed".into());
    }
    if team.len() != workers.len() + 1 {
        return Err("Recovery team changed".into());
    }
    if !same_profile(&team[0], &assignment.lead) {
        return Err("Recovery team profiles changed".into());
    }
    for (stored, current) in team[1..].iter().zip(workers.iter()) {
        if !same_profile(stored, current) {
            return Err("Recovery team profiles changed".into());
        }
    }
    Ok(())
}

/// Validate the inherited cumulative budget still permits one paid call.
pub(crate) fn validate_prior_budget(report: &BudgetReport) -> std::result::Result<(), String> {
    report.limits.validate().map_err(|err| format!("{err:#}"))?;
    if let Some(reason) = &report.stop_reason {
        return Err(format!("The previous run budget is stopped: {reason}"));
    }
    if let Some(max) = report.limits.max_seconds {
        if report.elapsed_ms >= max.saturating_mul(1000) {
            return Err("No wall-clock budget remains for recovery".into());
        }
    }
    if let Some(max) = report.limits.max_agent_calls {
        if report.calls >= max {
            return Err("No agent-call budget remains for recovery".into());
        }
    }
    if let Some(max) = report.limits.max_reported_tokens {
        if report.reported_tokens >= max {
            return Err("No reported-token budget remains for recovery".into());
        }
        // Mirror the budget gate: only explicit transient transport retries
        // inside project scope may continue under a token limit.
        let retryable = report
            .ledger
            .iter()
            .filter(|call| {
                call.missing_usage
                    && call.transient_retry
                    && call.usage_reason.as_deref()
                        == Some(crate::runtime::budget::USAGE_REASON_TRANSPORT_ERROR)
            })
            .count()
            .min(u32::MAX as usize) as u32;
        let unverified = report.missing_usage.saturating_sub(retryable);
        if unverified > 0 {
            return Err(
                "Cannot verify the remaining token budget because prior usage was not reported"
                    .into(),
            );
        }
    }
    Ok(())
}

fn validate_snapshot_request(journal: &RecoveryJournal) -> std::result::Result<(), String> {
    let request: CreateSessionRequest = serde_json::from_value(journal.request.clone())
        .map_err(|_| "Recovery request snapshot is invalid".to_string())?;
    let has_workers = request
        .parallel_ids
        .as_ref()
        .is_some_and(|workers| !workers.is_empty());
    let verified_coding = request.delivery.is_some_and(|plan| !plan.check_only);
    if !request.project_scope || !request.isolate || !has_workers || !verified_coding {
        return Err(
            "Recovery request snapshot is no longer a project-scope parallel coding request".into(),
        );
    }
    Ok(())
}

/// Fail closed when a restarted recovery snapshot no longer matches local state.
pub(crate) fn validate_restart_continuation(
    state: &DesktopState,
    record: &SessionRecord,
    journal: &RecoveryJournal,
) -> std::result::Result<(), ApiError> {
    if record.status != SessionStatus::Failed {
        return Err(ApiError::conflict(
            "Session is not waiting for a restart recovery",
        ));
    }
    if journal.session_id != record.id || journal.workspace != record.workspace {
        return Err(ApiError::conflict(
            "Recovery snapshot does not match this session",
        ));
    }
    if journal.project_head.trim().is_empty() {
        return Err(ApiError::conflict(
            "Recovery snapshot has no validated workspace HEAD",
        ));
    }
    let current_head = crate::workspace::discover_repository(Path::new(&journal.workspace))
        .map(|repo| repo.head)
        .map_err(|_| ApiError::conflict("Workspace is unavailable for recovery"))?;
    if current_head != journal.project_head {
        return Err(ApiError::conflict(
            "Workspace HEAD changed since the recovery snapshot",
        ));
    }
    {
        let guard = state
            .sessions
            .registry
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        let registry = guard
            .as_ref()
            .map_err(|_| ApiError::internal("Agent configuration is unavailable"))?;
        if registry.revision != journal.registry_revision {
            return Err(ApiError::conflict(
                "Agent configuration changed since the recovery snapshot",
            ));
        }
        for stored in &journal.team {
            let Some(current) = registry
                .profiles
                .iter()
                .find(|profile| profile.id == stored.id)
            else {
                return Err(ApiError::conflict(
                    "Recovery team profiles changed since the snapshot",
                ));
            };
            if !same_profile(stored, current) {
                return Err(ApiError::conflict(
                    "Recovery team profiles changed since the snapshot",
                ));
            }
        }
    }
    for (id, revision) in &journal.connection_revisions {
        let connection = crate::connections::get(&state.data_dir, id)
            .map_err(|_| ApiError::conflict("Connection changed since the recovery snapshot"))?;
        if connection.revision != *revision {
            return Err(ApiError::conflict(
                "Connection changed since the recovery snapshot",
            ));
        }
    }
    for profile in &journal.team {
        if profile.engine != "api" {
            continue;
        }
        let connection_id = profile.connection_id.trim();
        if connection_id.is_empty() || !journal.connection_revisions.contains_key(connection_id) {
            return Err(ApiError::conflict(
                "Recovery team connection is no longer pinned",
            ));
        }
    }
    let Some(budget) = &journal.budget else {
        return Err(ApiError::conflict(
            "No budget snapshot is available for this recovery",
        ));
    };
    validate_prior_budget(budget).map_err(ApiError::conflict)?;
    validate_snapshot_request(journal).map_err(ApiError::conflict)?;
    Ok(())
}

/// Ensure a journal was loaded with a usable pending list.
#[allow(dead_code)]
fn _assert_journal_shape(journal: &RecoveryJournal) -> bool {
    journal.version == JOURNAL_VERSION && !journal.pending.is_empty()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn profile(id: &str) -> Profile {
        Profile {
            id: id.into(),
            name: id.into(),
            engine: "api".into(),
            model: "model-a".into(),
            instructions: String::new(),
            enabled: true,
            connection_id: "conn-1".into(),
            allow_edits: true,
        }
    }

    fn snapshot() -> RecoverySnapshot {
        RecoverySnapshot {
            workspace: ".".into(),
            project_head: "head".into(),
            request: Value::Null,
            team: vec![profile("lead"), profile("w1")],
            registry_revision: 1,
            connection_revisions: HashMap::new(),
            references: Vec::new(),
        }
    }

    #[test]
    fn restart_continuation_keeps_selected_executor_for_failed_role_only() {
        let manager = Arc::new(RecoveryManager::default());
        let coordinator = RecoveryCoordinator::continuation(
            manager,
            "session".into(),
            snapshot(),
            Vec::new(),
            BudgetReport::default(),
            "w1".into(),
            1,
            "substitute".into(),
        );
        // The originally failed invocation keeps the selected executor.
        assert_eq!(
            coordinator.take_executor_override("w1", 1),
            Some("substitute".into())
        );
        // Later invocations of the same failed role keep the selection.
        assert_eq!(
            coordinator.take_executor_override("w1", 2),
            Some("substitute".into())
        );
        assert_eq!(
            coordinator.take_executor_override("w1", 7),
            Some("substitute".into())
        );
        // Other roles are never redirected.
        assert_eq!(coordinator.take_executor_override("lead", 1), None);
        assert_eq!(coordinator.take_executor_override("lead", 2), None);
    }

    #[test]
    fn live_coordinator_has_no_restart_executor_override() {
        let manager = Arc::new(RecoveryManager::default());
        let coordinator = RecoveryCoordinator::new(manager, "session".into(), snapshot());
        assert_eq!(coordinator.take_executor_override("w1", 1), None);
    }
}
