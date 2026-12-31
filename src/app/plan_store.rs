//! Durable plan-review storage for Navo 0.5.0 (P0-01, P0-02).
//!
//! Each reviewed plan is persisted as one versioned JSON file under
//! `<data_dir>/plans/`. Records hold only validated planning data: project
//! identity, pinned commit, team profiles and connection revisions, task,
//! delivery plan, reviewed assignments, references, budget snapshot, deadline
//! and lifecycle state. Raw client requests, credentials and arbitrary shell
//! commands are never stored. Writes are atomic and memory only advances after
//! the file has been replaced.

use std::collections::{HashMap, HashSet};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, MutexGuard};

use anyhow::{bail, Context, Result};
use serde::{Deserialize, Serialize};

use super::{Excerpt, SessionStatus};
use crate::delivery::targets::VerificationSpec;
use crate::delivery::Plan;
use crate::parallel::Assignment;
use crate::registry::Profile;
use crate::runtime::budget::BudgetReport;

/// Current persisted plan record schema version.
pub(crate) const PLAN_RECORD_VERSION: u32 = 1;
/// Directory under the application data directory holding plan records.
const PLAN_DIR: &str = "plans";
/// Maximum explicit recovery continuation ids bound to one approved plan.
const MAX_PLAN_CONTINUATIONS: usize = 64;
/// Reason recorded when a persisted starting dispatch is found after restart.
pub(crate) const DISPATCH_UNKNOWN_REASON: &str =
    "Execution dispatch state is unknown after restart. Verify the linked session before retrying.";
/// Reason recorded when a planning session was interrupted by a restart.
pub(crate) const PLANNING_INTERRUPTED_REASON: &str =
    "Planning was interrupted by a service restart. Start a new request.";
/// Reason recorded when a running execution cannot be recovered after restart.
pub(crate) const EXECUTION_INTERRUPTED_REASON: &str =
    "Execution was interrupted by a service restart and cannot be recovered. Start a new request.";

/// Lifecycle status of one reviewed plan.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub(crate) enum PlanStatus {
    Planning,
    AwaitingReview,
    Starting,
    Running,
    Approved,
    Expired,
    Invalidated,
    Cancelled,
}

impl PlanStatus {
    /// Stable wire name returned by the HTTP API.
    pub(crate) fn as_str(self) -> &'static str {
        match self {
            PlanStatus::Planning => "planning",
            PlanStatus::AwaitingReview => "awaiting_review",
            PlanStatus::Starting => "starting",
            PlanStatus::Running => "running",
            PlanStatus::Approved => "approved",
            PlanStatus::Expired => "expired",
            PlanStatus::Invalidated => "invalidated",
            PlanStatus::Cancelled => "cancelled",
        }
    }
}

/// One persisted reviewed plan bound to its planning session.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub(crate) struct PlanRecord {
    pub version: u32,
    pub session_id: String,
    pub status: PlanStatus,
    pub revision: u32,
    pub assignments: Vec<Assignment>,
    pub workspace: String,
    pub project_head: String,
    pub task: String,
    pub delivery: Plan,
    #[serde(default)]
    pub references: Vec<Excerpt>,
    pub team: Vec<Profile>,
    pub registry_revision: u64,
    #[serde(default)]
    pub connection_revisions: HashMap<String, u64>,
    #[serde(default)]
    pub budget: Option<BudgetReport>,
    /// Absolute wall-clock deadline in Unix milliseconds derived from the
    /// original planning budget, if a wall-clock limit was configured.
    #[serde(default)]
    pub deadline_ms: Option<u64>,
    #[serde(default)]
    pub new_baseline: bool,
    /// Optional verification target policy suggested by the lead planner and
    /// approved with the plan. None keeps legacy full-suite behavior.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub verification: Option<VerificationSpec>,
    /// Requested verification mode (`targeted` or `regression`), if any.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub verification_mode: Option<String>,
    /// Whether the user explicitly confirmed full-suite scope for this plan.
    /// Required before a verification spec may widen to scope `suite`.
    #[serde(default)]
    pub full_suite_confirmed: bool,
    /// Session id of the unique execution dispatched for this plan.
    #[serde(default)]
    pub execution_id: Option<String>,
    /// Explicit linked recovery continuation sessions for the approved
    /// execution. Arbitrary child sessions are never resolved through this list.
    #[serde(default)]
    pub continuation_ids: Vec<String>,
    /// Client idempotency key recorded atomically with the approval claim.
    #[serde(default)]
    pub idempotency_key: Option<String>,
    /// Plan revision the user approved.
    #[serde(default)]
    pub approved_revision: Option<u32>,
    #[serde(default)]
    pub reason: Option<String>,
    /// True when a persisted starting dispatch may or may not have been sent
    /// before the service restarted, so approval must not resend blindly.
    #[serde(default)]
    pub dispatch_unknown: bool,
    pub created_at_ms: u64,
    pub updated_at_ms: u64,
}

/// Lightweight plan status snapshot for frequent session list and detail polls.
///
/// This carries only the small fields needed to annotate session summaries and
/// details without cloning the full plan record or touching disk.
#[derive(Debug, Clone)]
pub(crate) struct PlanStatusHint {
    pub status: PlanStatus,
    pub deadline_ms: Option<u64>,
    /// Requested verification mode (`targeted` or `regression`), if any.
    pub verification_mode: Option<String>,
    /// Current plan revision for the recheck UI.
    pub revision: u32,
}

/// Validate a safe identifier used as a plan filename or execution id.
pub(crate) fn safe_plan_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 80
        && id
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'_' || byte == b'-')
}

/// Validate the minimal persisted record invariants before writing or loading.
pub(crate) fn validate_record(record: &PlanRecord) -> Result<()> {
    if record.version != PLAN_RECORD_VERSION {
        bail!("Unsupported plan record version");
    }
    if !safe_plan_id(&record.session_id) {
        bail!("Invalid plan session id");
    }
    if let Some(execution_id) = &record.execution_id {
        if !safe_plan_id(execution_id) || execution_id == &record.session_id {
            bail!("Invalid plan execution id");
        }
    }
    if record.continuation_ids.len() > MAX_PLAN_CONTINUATIONS {
        bail!("Too many plan continuation ids");
    }
    let mut continuations = HashSet::new();
    for continuation_id in &record.continuation_ids {
        if !safe_plan_id(continuation_id)
            || continuation_id == &record.session_id
            || record.execution_id.as_deref() == Some(continuation_id.as_str())
            || !continuations.insert(continuation_id.as_str())
        {
            bail!("Invalid plan continuation id");
        }
    }
    if let Some(key) = &record.idempotency_key {
        if key.is_empty() || key.len() > 200 {
            bail!("Invalid plan idempotency key");
        }
    }
    if record.team.is_empty() {
        bail!("Plan record requires a saved team");
    }
    Ok(())
}

/// Write bytes to a new file with restricted local permissions where possible.
fn write_private(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        let mut file = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(path)?;
        file.write_all(bytes)?;
        file.sync_all()?;
        Ok(())
    }
    #[cfg(not(unix))]
    {
        let mut file = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(path)?;
        file.write_all(bytes)?;
        file.sync_all()?;
        Ok(())
    }
}

/// In-memory plan records plus indexes for linked execution and continuation ids.
#[derive(Default)]
struct PlanIndex {
    records: HashMap<String, PlanRecord>,
    links: HashMap<String, String>,
}

impl PlanIndex {
    fn owner_for<'a>(&'a self, id: &'a str) -> Option<&'a str> {
        if self.records.contains_key(id) {
            Some(id)
        } else {
            self.links.get(id).map(String::as_str)
        }
    }

    fn links_of(record: &PlanRecord) -> impl Iterator<Item = &str> + '_ {
        record
            .execution_id
            .iter()
            .map(String::as_str)
            .chain(record.continuation_ids.iter().map(String::as_str))
    }

    fn check_links_free(&self, owner: &str, record: &PlanRecord) -> Result<()> {
        for link in Self::links_of(record) {
            if self.records.contains_key(link) && link != owner {
                bail!("Plan link collides with another plan session");
            }
            if let Some(existing) = self.links.get(link) {
                if existing != owner {
                    bail!("Plan link already belongs to another plan");
                }
            }
        }
        Ok(())
    }

    fn unlink(&mut self, owner: &str) {
        self.links.retain(|_, linked| linked != owner);
    }

    fn add_links(&mut self, record: &PlanRecord) {
        for link in Self::links_of(record) {
            self.links
                .insert(link.to_string(), record.session_id.clone());
        }
    }
}

/// Process-local plan store backed by one JSON file per plan.
pub(crate) struct PlanStore {
    data_dir: Option<PathBuf>,
    records: Mutex<PlanIndex>,
}

impl PlanStore {
    /// Load persisted plan records from `<data_dir>/plans/`.
    pub(crate) fn load(data_dir: &Path) -> Self {
        let dir = data_dir.join(PLAN_DIR);
        let mut state = PlanIndex::default();
        if let Ok(entries) = std::fs::read_dir(&dir) {
            for entry in entries.flatten() {
                let path = entry.path();
                if path.extension().and_then(|ext| ext.to_str()) != Some("json") {
                    continue;
                }
                let Ok(meta) = std::fs::symlink_metadata(&path) else {
                    continue;
                };
                if crate::workspace::is_link_metadata(&meta) || !meta.is_file() {
                    continue;
                }
                let Some(stem) = path.file_stem().and_then(|stem| stem.to_str()) else {
                    continue;
                };
                if !safe_plan_id(stem) {
                    continue;
                }
                let Ok(bytes) = std::fs::read(&path) else {
                    continue;
                };
                let Ok(record) = serde_json::from_slice::<PlanRecord>(&bytes) else {
                    continue;
                };
                if record.session_id != stem || validate_record(&record).is_err() {
                    continue;
                }
                // Reject ambiguous links instead of letting one record shadow
                // another plan's session or linked execution identity.
                if state.records.contains_key(&record.session_id)
                    || state.check_links_free(&record.session_id, &record).is_err()
                {
                    continue;
                }
                state.add_links(&record);
                state.records.insert(record.session_id.clone(), record);
            }
        }
        Self {
            data_dir: Some(data_dir.to_path_buf()),
            records: Mutex::new(state),
        }
    }

    fn lock(&self) -> MutexGuard<'_, PlanIndex> {
        self.records
            .lock()
            .unwrap_or_else(|error| error.into_inner())
    }

    /// Persist one record atomically before inserting it into memory.
    fn persist(&self, record: &PlanRecord) -> Result<()> {
        validate_record(record)?;
        let Some(data_dir) = &self.data_dir else {
            return Ok(());
        };
        let dir = data_dir.join(PLAN_DIR);
        std::fs::create_dir_all(&dir)?;
        let target = dir.join(format!("{}.json", record.session_id));
        if let Ok(meta) = std::fs::symlink_metadata(&target) {
            if crate::workspace::is_link_metadata(&meta) {
                bail!("Refusing to replace a symlinked plan record");
            }
        }
        let temp = dir.join(format!(
            ".{}.{}.tmp",
            record.session_id,
            uuid::Uuid::new_v4()
        ));
        let bytes = serde_json::to_vec_pretty(record)?;
        if let Err(error) = write_private(&temp, &bytes) {
            let _ = std::fs::remove_file(&temp);
            return Err(error).context("Cannot write plan record");
        }
        if let Err(error) = std::fs::rename(&temp, &target) {
            let _ = std::fs::remove_file(&temp);
            return Err(error).context("Cannot replace plan record");
        }
        Ok(())
    }

    /// Insert a new plan record, rejecting duplicate session ids or links.
    pub(crate) fn insert(&self, record: PlanRecord) -> Result<()> {
        let mut guard = self.lock();
        if guard.records.contains_key(&record.session_id) {
            bail!("Plan record already exists");
        }
        guard.check_links_free(&record.session_id, &record)?;
        self.persist(&record)?;
        guard.add_links(&record);
        guard.records.insert(record.session_id.clone(), record);
        Ok(())
    }

    /// Replace an existing plan record atomically.
    pub(crate) fn save(&self, record: PlanRecord) -> Result<()> {
        let mut guard = self.lock();
        if !guard.records.contains_key(&record.session_id) {
            bail!("Plan record is missing");
        }
        guard.check_links_free(&record.session_id, &record)?;
        self.persist(&record)?;
        guard.unlink(&record.session_id);
        guard.add_links(&record);
        guard.records.insert(record.session_id.clone(), record);
        Ok(())
    }

    /// Apply `change` to one record and persist before publishing it in memory.
    pub(crate) fn update<F>(&self, session_id: &str, change: F) -> Result<PlanRecord>
    where
        F: FnOnce(&mut PlanRecord) -> Result<()>,
    {
        let mut guard = self.lock();
        let Some(current) = guard.records.get(session_id).cloned() else {
            bail!("Plan record is missing");
        };
        let mut next = current;
        change(&mut next)?;
        if next.session_id != session_id {
            bail!("Plan session id cannot change");
        }
        guard.check_links_free(session_id, &next)?;
        self.persist(&next)?;
        guard.unlink(session_id);
        guard.add_links(&next);
        guard.records.insert(session_id.to_string(), next.clone());
        Ok(next)
    }

    /// Bind one approved recovery continuation session to its plan.
    pub(crate) fn bind_continuation(&self, session_id: &str, continuation_id: &str) -> Result<()> {
        if !safe_plan_id(continuation_id) {
            bail!("Invalid plan continuation id");
        }
        self.update(session_id, |record| {
            if record
                .continuation_ids
                .iter()
                .any(|id| id == continuation_id)
            {
                return Ok(());
            }
            if !matches!(record.status, PlanStatus::Starting | PlanStatus::Running) {
                bail!("Plan is no longer executing");
            }
            if record.continuation_ids.len() >= MAX_PLAN_CONTINUATIONS {
                bail!("Too many plan continuation ids");
            }
            record.continuation_ids.push(continuation_id.to_string());
            record.updated_at_ms = super::now_ms();
            Ok(())
        })?;
        Ok(())
    }

    /// Remove a continuation binding after a failed session initialization.
    pub(crate) fn unbind_continuation(&self, session_id: &str, continuation_id: &str) {
        let _ = self.update(session_id, |record| {
            record
                .continuation_ids
                .retain(|bound| bound != continuation_id);
            record.updated_at_ms = super::now_ms();
            Ok(())
        });
    }

    /// Remove one record from memory and disk (used only to roll back failed
    /// session initialization before a record is exposed).
    pub(crate) fn remove(&self, session_id: &str) {
        if !safe_plan_id(session_id) {
            return;
        }
        let mut guard = self.lock();
        guard.unlink(session_id);
        guard.records.remove(session_id);
        if let Some(data_dir) = &self.data_dir {
            let path = data_dir.join(PLAN_DIR).join(format!("{session_id}.json"));
            match std::fs::remove_file(&path) {
                Ok(()) => {}
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
                Err(error) => eprintln!("navo: cannot remove plan record: {error}"),
            }
        }
    }

    /// Look up one record by its canonical planning session id.
    pub(crate) fn get(&self, session_id: &str) -> Option<PlanRecord> {
        self.lock().records.get(session_id).cloned()
    }

    /// Whether one session id is the canonical owner of a plan record.
    pub(crate) fn is_owner(&self, session_id: &str) -> bool {
        self.lock().records.contains_key(session_id)
    }

    /// Look up by planning session id, linked execution id or explicit
    /// approved recovery continuation id.
    pub(crate) fn find_direct(&self, id: &str) -> Option<PlanRecord> {
        let guard = self.lock();
        let owner = guard.owner_for(id)?;
        guard.records.get(owner).cloned()
    }

    /// Lightweight status snapshot for one session id without cloning records.
    pub(crate) fn status_hint(&self, id: &str) -> Option<PlanStatusHint> {
        let guard = self.lock();
        let owner = guard.owner_for(id)?;
        let record = guard.records.get(owner)?;
        Some(PlanStatusHint {
            status: record.status,
            deadline_ms: record.deadline_ms,
            verification_mode: record.verification_mode.clone(),
            revision: record.revision,
        })
    }

    /// Batched lightweight status hints keyed by owner, execution and explicit
    /// continuation session ids.
    pub(crate) fn status_hints(&self) -> HashMap<String, PlanStatusHint> {
        let guard = self.lock();
        let mut hints = HashMap::new();
        for record in guard.records.values() {
            let hint = PlanStatusHint {
                status: record.status,
                deadline_ms: record.deadline_ms,
                verification_mode: record.verification_mode.clone(),
                revision: record.revision,
            };
            hints.insert(record.session_id.clone(), hint.clone());
            for linked in PlanIndex::links_of(record) {
                hints.insert(linked.to_string(), hint.clone());
            }
        }
        hints
    }

    /// Mark in-memory planning and execution records interrupted by a restart
    /// without writing during startup. A running plan stays recoverable only
    /// when one of its bound sessions has a valid recovery journal; otherwise
    /// it fails closed. Planning records stay in planning so an explicit
    /// recovery can continue them through a new validated session.
    pub(crate) fn reconcile_startup(
        &self,
        session_status: impl Fn(&str) -> Option<SessionStatus>,
        has_recovery: impl Fn(&str) -> bool,
    ) {
        let due = super::now_ms();
        let mut guard = self.lock();
        for record in guard.records.values_mut() {
            match record.status {
                PlanStatus::Starting => {
                    record.dispatch_unknown = true;
                    record.reason = Some(DISPATCH_UNKNOWN_REASON.to_string());
                    record.updated_at_ms = due;
                }
                PlanStatus::Running => {
                    let recoverable = record
                        .execution_id
                        .iter()
                        .chain(record.continuation_ids.iter())
                        .any(|id| {
                            session_status(id) == Some(SessionStatus::Failed) && has_recovery(id)
                        });
                    if !recoverable {
                        record.status = PlanStatus::Invalidated;
                        record.reason = Some(EXECUTION_INTERRUPTED_REASON.to_string());
                        record.dispatch_unknown = false;
                        record.updated_at_ms = due;
                    }
                }
                _ => {}
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::delivery::Suite;

    fn record(session_id: &str, status: PlanStatus) -> PlanRecord {
        PlanRecord {
            version: PLAN_RECORD_VERSION,
            session_id: session_id.into(),
            status,
            revision: 1,
            assignments: Vec::new(),
            workspace: "C:/repo".into(),
            project_head: "abc".into(),
            task: "Task".into(),
            delivery: Plan {
                suite: Suite::Node,
                repairs: 0,
                check_only: false,
            },
            references: Vec::new(),
            team: vec![crate::registry::Profile {
                id: "lead".into(),
                name: "Lead".into(),
                engine: "claude".into(),
                model: String::new(),
                instructions: String::new(),
                enabled: true,
                connection_id: String::new(),
                allow_edits: true,
            }],
            registry_revision: 1,
            connection_revisions: HashMap::new(),
            budget: None,
            deadline_ms: None,
            new_baseline: false,
            verification: None,
            verification_mode: None,
            full_suite_confirmed: false,
            execution_id: None,
            continuation_ids: Vec::new(),
            idempotency_key: None,
            approved_revision: None,
            reason: None,
            dispatch_unknown: false,
            created_at_ms: 1,
            updated_at_ms: 1,
        }
    }

    #[test]
    fn plan_records_round_trip_and_find_linked_execution_ids() {
        let dir = tempfile::tempdir().unwrap();
        let store = PlanStore::load(dir.path());
        let mut created = record("plan-1", PlanStatus::AwaitingReview);
        created.execution_id = Some("exec-1".into());
        store.insert(created.clone()).unwrap();
        assert_eq!(store.get("plan-1").unwrap().session_id, "plan-1");
        assert_eq!(store.find_direct("exec-1").unwrap().session_id, "plan-1");

        let reloaded = PlanStore::load(dir.path());
        assert_eq!(
            reloaded.get("plan-1").unwrap().status,
            PlanStatus::AwaitingReview
        );
    }

    #[test]
    fn failed_update_does_not_advance_memory_state() {
        let dir = tempfile::tempdir().unwrap();
        let store = PlanStore::load(dir.path());
        store
            .insert(record("plan-1", PlanStatus::AwaitingReview))
            .unwrap();
        let result = store.update("plan-1", |stored| {
            stored.revision = 9;
            anyhow::bail!("simulated save failure");
        });
        assert!(result.is_err());
        assert_eq!(store.get("plan-1").unwrap().revision, 1);
    }

    #[test]
    fn startup_reconcile_blocks_blind_retry_for_interrupted_starting_dispatch() {
        let dir = tempfile::tempdir().unwrap();
        let store = PlanStore::load(dir.path());
        let mut starting = record("plan-starting", PlanStatus::Starting);
        starting.execution_id = Some("exec-1".into());
        starting.idempotency_key = Some("key-1".into());
        store.insert(starting).unwrap();
        store
            .insert(record("plan-awaiting", PlanStatus::AwaitingReview))
            .unwrap();

        let reloaded = PlanStore::load(dir.path());
        reloaded.reconcile_startup(|_| None, |_| false);
        let starting = reloaded.get("plan-starting").unwrap();
        assert_eq!(starting.status, PlanStatus::Starting);
        assert!(starting.dispatch_unknown);
        assert_eq!(starting.reason.as_deref(), Some(DISPATCH_UNKNOWN_REASON));
        assert!(!reloaded.get("plan-awaiting").unwrap().dispatch_unknown);
    }
}
