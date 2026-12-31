//! Public workspace API used by the desktop HTTP handlers.
//!
//! [`WorkspaceManager`] exposes stateless entry points so callers can resolve a
//! session to its persisted candidate without passing the data directory on
//! every request. Session bindings created by `create`, `finish_run`,
//! `cancel_run` and `recover` are kept in memory; persisted journals remain the
//! source of truth and can be recovered explicitly with [`WorkspaceManager::recover`].

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};

use serde::{Deserialize, Serialize};
use uuid::Uuid;

use super::engine::{normalize_future_path, Engine, RecheckClaim};
use super::evidence::{apply_blocking_reasons, AcceptanceEvidence, AcceptanceInput};
use super::git;
use super::journal::{AppliedFile, JournalStore, WorkspaceJournal};
use super::lifecycle::{LifecycleState, RecoveryReport};
use super::patch::{self, ExcludedPath, FileStatus};
use super::{IsolationErrorKind, RunWorkspace, WorkspaceError};
use crate::delivery::regression::VerificationReport;
use crate::delivery::targets::VerificationSpec;
use crate::delivery::Suite;

/// Isolation preflight shown before a task starts.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct IsolationPreview {
    /// Whether an isolated worktree can be created for this project.
    pub available: bool,
    /// Current HEAD commit, or an empty string when unavailable.
    pub base_commit: String,
    /// Uncommitted paths that stay in the project and are not isolated.
    pub dirty_paths: Vec<String>,
    /// Human-readable explanation when isolation is unavailable.
    pub reason: Option<String>,
    /// Planned execution directory shown before starting.
    pub execution: String,
    /// Structured local change summary for richer UI rendering.
    #[serde(default)]
    pub local_changes: git::LocalChanges,
    /// Structured failure kind when unavailable.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error_kind: Option<IsolationErrorKind>,
}

/// Request to create a fresh isolated worktree or resume a parent candidate.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CreateRequest {
    pub session_id: String,
    pub project: PathBuf,
    pub suite: Suite,
    #[serde(default)]
    pub parent_session_id: Option<String>,
    #[serde(default)]
    pub resume_candidate: bool,
}

/// Result of preparing an isolated worktree.
#[derive(Debug, Clone)]
pub struct IsolatedWorkspace {
    pub workspace: RunWorkspace,
    pub session_id: String,
    pub state: LifecycleState,
    pub journal: WorkspaceJournal,
}

/// One changed path in the review payload.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WorkspaceFileChange {
    pub path: String,
    pub status: String,
    pub test: bool,
    #[serde(default)]
    pub diff: String,
    #[serde(default)]
    pub diff_truncated: bool,
    #[serde(default)]
    pub additions: u64,
    #[serde(default)]
    pub deletions: u64,
}

/// Review payload returned by `GET /api/sessions/{id}/changes`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WorkspaceChanges {
    pub status: String,
    pub base_commit: String,
    pub fingerprint: String,
    pub diff: String,
    pub files: Vec<WorkspaceFileChange>,
    pub blocked_reasons: Vec<String>,
    #[serde(with = "super::uuid_serde")]
    pub candidate_id: Uuid,
    pub project: PathBuf,
    pub execution: PathBuf,
    pub state: LifecycleState,
    #[serde(default)]
    pub excluded: Vec<ExcludedPath>,
    #[serde(default)]
    pub test_changes: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub evidence: Option<AcceptanceEvidence>,
    pub can_apply: bool,
    pub can_undo: bool,
    pub can_discard: bool,
    pub manual_inspection_required: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_error: Option<String>,
    pub patch_bytes: usize,
    pub diff_truncated: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub applied_at_ms: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reverted_at_ms: Option<u64>,
    /// Structured targeted/regression verification report for this candidate.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub verification: Option<VerificationReport>,
}

/// Candidate information needed to run an explicit verification recheck.
#[derive(Debug, Clone)]
pub struct RecheckTarget {
    pub candidate_id: Uuid,
    pub execution: PathBuf,
    pub base_commit: String,
    pub suite: Suite,
    pub spec: VerificationSpec,
    pub fingerprint: String,
}

/// Outcome of looking up an explicit recheck request.
#[derive(Debug, Clone)]
pub enum RecheckLookup {
    /// The same idempotency key already completed; return the stored view.
    Cached(WorkspaceChanges),
    /// The candidate is eligible for an explicit verification re-run.
    Ready(RecheckTarget),
}

/// Request body for applying a reviewed candidate patch.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ApplyRequest {
    pub session_id: String,
    #[serde(default, with = "super::option_uuid_serde")]
    pub candidate_id: Option<Uuid>,
    pub reviewed_fingerprint: String,
}

/// Result of applying a reviewed candidate patch.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ApplyOutcome {
    #[serde(with = "super::uuid_serde")]
    pub candidate_id: Uuid,
    pub state: LifecycleState,
    pub fingerprint: String,
    pub applied_at_ms: u64,
    pub files: Vec<AppliedFile>,
}

/// Request body for undoing an applied candidate patch.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct UndoRequest {
    pub session_id: String,
    #[serde(default, with = "super::option_uuid_serde")]
    pub candidate_id: Option<Uuid>,
    pub reviewed_fingerprint: String,
}

/// Result of undoing an applied candidate patch.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct UndoOutcome {
    #[serde(with = "super::uuid_serde")]
    pub candidate_id: Uuid,
    pub state: LifecycleState,
    pub reverted_at_ms: u64,
    pub files: Vec<AppliedFile>,
}

/// Result of discarding a candidate workspace.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DiscardOutcome {
    #[serde(with = "super::uuid_serde")]
    pub candidate_id: Uuid,
    pub state: LifecycleState,
    pub removed_worktree: bool,
    pub already_discarded: bool,
}

/// Build the review view for one journal.
pub(crate) fn changes_view(journal: &WorkspaceJournal) -> WorkspaceChanges {
    let patch = journal.patch.as_ref();
    let mut files: Vec<WorkspaceFileChange> = patch
        .map(|patch| {
            patch
                .files
                .iter()
                .map(|file| WorkspaceFileChange {
                    path: file.path.clone(),
                    status: file.status.as_str().to_owned(),
                    test: file.is_test,
                    diff: file.diff.clone(),
                    diff_truncated: file.diff_truncated,
                    additions: file.additions,
                    deletions: file.deletions,
                })
                .collect()
        })
        .unwrap_or_default();
    // Keep protected test files touched by earlier attempts visible in review
    // after a repair restores them to their base content.
    for path in &journal.touched_test_paths {
        if !files.iter().any(|file| &file.path == path) {
            files.push(WorkspaceFileChange {
                path: path.clone(),
                status: FileStatus::Modified.as_str().to_owned(),
                test: true,
                diff: String::new(),
                diff_truncated: false,
                additions: 0,
                deletions: 0,
            });
        }
    }
    let mut test_changes: Vec<String> = files
        .iter()
        .filter(|file| file.test)
        .map(|file| file.path.clone())
        .collect();
    test_changes.sort();
    test_changes.dedup();

    // Applied, reverted and discarded candidates are no longer awaiting an
    // apply, so the review_ready state requirement is not a real blocker for
    // them. Genuine blockers (interrupted operations, manual inspection or a
    // recorded error) are still appended below.
    let mut blocked_reasons = match journal.state {
        LifecycleState::Applied | LifecycleState::Reverted | LifecycleState::Discarded => {
            Vec::new()
        }
        _ => apply_blocking_reasons(journal.state, patch, journal.evidence.as_ref()),
    };
    if journal.pending.is_some() {
        blocked_reasons.push("An interrupted file operation awaits recovery".into());
    }
    if let Some(manual) = &journal.manual_inspection {
        blocked_reasons.push(format!("Manual inspection required: {}", manual.detail));
    }
    if !matches!(
        journal.state,
        LifecycleState::Applied | LifecycleState::Reverted | LifecycleState::Discarded
    ) {
        if let Some(reason) = verification_blocking_reason(journal, patch) {
            if !blocked_reasons.iter().any(|existing| existing == &reason) {
                blocked_reasons.push(reason);
            }
        }
    }
    // Blocked candidates (for example cancelled runs) have no patch or
    // evidence explaining the block. Surface the recorded error so callers see
    // the actual reason instead of only the lifecycle state.
    if journal.state == LifecycleState::Blocked {
        if let Some(error) = journal
            .last_error
            .as_deref()
            .map(str::trim)
            .filter(|error| !error.is_empty())
        {
            if !blocked_reasons.iter().any(|reason| reason == error) {
                blocked_reasons.push(error.to_owned());
            }
        }
    }
    let diff = files
        .iter()
        .filter(|file| !file.diff.is_empty())
        .map(|file| file.diff.as_str())
        .collect::<Vec<_>>()
        .join("\n");
    let diff_truncated = files.iter().any(|file| file.diff_truncated);
    let can_apply = journal.state == LifecycleState::ReviewReady && blocked_reasons.is_empty();
    let can_undo = journal.state == LifecycleState::Applied
        && journal.applied.is_some()
        && journal.pending.is_none()
        && journal.manual_inspection.is_none();
    let can_discard =
        journal.state.can_discard() && !journal.state.is_busy() && journal.pending.is_none();

    WorkspaceChanges {
        status: journal.state.as_str().to_owned(),
        base_commit: journal.base_commit.clone(),
        fingerprint: patch
            .map(|patch| patch.fingerprint.clone())
            .unwrap_or_default(),
        diff,
        files,
        blocked_reasons,
        candidate_id: journal.candidate_id,
        project: journal.project.clone(),
        execution: journal.execution.clone(),
        state: journal.state,
        excluded: patch
            .map(|patch| patch.excluded.clone())
            .unwrap_or_default(),
        test_changes,
        evidence: journal.evidence.clone(),
        can_apply,
        can_undo,
        can_discard,
        manual_inspection_required: journal.manual_inspection.is_some(),
        last_error: journal.last_error.clone(),
        patch_bytes: patch.map(|patch| patch.patch_bytes).unwrap_or(0),
        diff_truncated,
        applied_at_ms: journal
            .applied
            .as_ref()
            .map(|applied| applied.applied_at_ms),
        reverted_at_ms: journal
            .applied
            .as_ref()
            .and_then(|applied| applied.reverted_at_ms),
        verification: journal.verification.clone(),
    }
}

/// Blocking reason for missing, stale or unsatisfied verification proof.
fn verification_blocking_reason(
    journal: &WorkspaceJournal,
    patch: Option<&patch::PatchRecord>,
) -> Option<String> {
    let spec = journal.verification_spec.as_ref()?;
    let patch = patch?;
    if journal.verification_fingerprint.as_deref() != Some(patch.fingerprint.as_str())
        || journal.verification_base_commit.as_deref() != Some(patch.base_commit.as_str())
    {
        return Some("Verification evidence is stale for the current candidate".to_owned());
    }
    if let Some(gap) = crate::delivery::verification::proof_gap(spec, journal.verification.as_ref())
    {
        return Some(gap.message().to_owned());
    }
    super::evidence::patch_proof_gap(spec, patch).map(|gap| gap.message().to_owned())
}

/// Fill a truncated review preview from the verified forward patch artifact.
///
/// Older journals may store only a bounded preview. The forward patch is the
/// exact artifact that apply uses, so it is trusted only after its recorded
/// SHA-256 and candidate fingerprint both match and its size stays within the
/// patch limit. Excluded paths were never written to that artifact. If any
/// check fails the preview stays truncated and apply remains blocked.
pub(crate) fn hydrate_review_diff(journal: &WorkspaceJournal, view: &mut WorkspaceChanges) {
    if !view.diff_truncated {
        return;
    }
    let Some(record) = journal.patch.as_ref() else {
        return;
    };
    if record.base_commit != journal.base_commit
        || record.fingerprint != view.fingerprint
        || record.patch_bytes > patch::MAX_PATCH_BYTES
    {
        return;
    }
    let Ok(bytes) = patch::read_verified_patch(&record.patch_path, &record.patch_sha256) else {
        return;
    };
    if bytes.len() > patch::MAX_PATCH_BYTES
        || patch::fingerprint_candidate_patch(&journal.base_commit, &bytes) != record.fingerprint
    {
        return;
    }
    let Ok(text) = String::from_utf8(bytes) else {
        return;
    };
    let sections = split_patch_sections(&text);
    if sections.len() != record.files.len() || view.files.len() < record.files.len() {
        return;
    }
    if record
        .files
        .iter()
        .zip(&view.files)
        .any(|(record_file, file)| file.path != record_file.path)
    {
        return;
    }
    for (file, section) in view.files.iter_mut().zip(&sections) {
        file.diff = (*section).to_owned();
        file.diff_truncated = false;
    }
    view.diff = text;
    view.diff_truncated = false;
}

/// Split a combined forward patch into the per-file sections produced when it
/// was generated. Every section starts with a `diff --git ` header.
fn split_patch_sections(text: &str) -> Vec<&str> {
    let mut starts = Vec::new();
    let mut offset = 0;
    for line in text.split_inclusive('\n') {
        if line.starts_with("diff --git ") {
            starts.push(offset);
        }
        offset += line.len();
    }
    if starts.first() != Some(&0) {
        return Vec::new();
    }
    starts
        .iter()
        .enumerate()
        .map(|(index, start)| {
            let end = starts.get(index + 1).copied().unwrap_or(text.len());
            &text[*start..end]
        })
        .collect()
}

#[derive(Clone)]
struct SessionBinding {
    data_dir: PathBuf,
    candidate_id: Uuid,
}

#[derive(Default)]
struct Registry {
    sessions: HashMap<String, SessionBinding>,
    candidates: HashMap<Uuid, PathBuf>,
}

fn registry() -> &'static Mutex<Registry> {
    static REGISTRY: OnceLock<Mutex<Registry>> = OnceLock::new();
    REGISTRY.get_or_init(|| Mutex::new(Registry::default()))
}

fn default_data_dir() -> PathBuf {
    if let Some(profile) = std::env::var_os("USERPROFILE").or_else(|| std::env::var_os("HOME")) {
        return PathBuf::from(profile).join(".agent-hub-desktop");
    }
    std::env::current_dir()
        .unwrap_or_else(|_| PathBuf::from("."))
        .join(".agent-hub-desktop")
}

fn register_binding(data_dir: &Path, session_id: &str, candidate_id: Uuid) {
    let data_dir = normalize_future_path(data_dir);
    let mut reg = registry().lock().unwrap_or_else(|error| error.into_inner());
    reg.candidates.insert(candidate_id, data_dir.clone());
    reg.sessions.insert(
        session_id.to_owned(),
        SessionBinding {
            data_dir,
            candidate_id,
        },
    );
}

fn resolve_session(session_id: &str, candidate_id: Option<Uuid>) -> Option<(PathBuf, Uuid)> {
    let reg = registry().lock().unwrap_or_else(|error| error.into_inner());
    if let Some(candidate) = candidate_id {
        if let Some(data_dir) = reg.candidates.get(&candidate) {
            return Some((data_dir.clone(), candidate));
        }
        if let Some(binding) = reg.sessions.get(session_id) {
            if binding.candidate_id == candidate {
                return Some((binding.data_dir.clone(), candidate));
            }
        }
        return None;
    }
    if let Some(binding) = reg.sessions.get(session_id) {
        return Some((binding.data_dir.clone(), binding.candidate_id));
    }
    drop(reg);
    // Fall back to the default application data directory for sessions whose
    // in-memory binding was lost (for example after an in-place restart).
    let data_dir = default_data_dir();
    locate_in_store(&data_dir, session_id, None).map(|journal| (data_dir, journal.candidate_id))
}

fn locate_in_store(
    data_dir: &Path,
    session_id: &str,
    candidate_id: Option<Uuid>,
) -> Option<WorkspaceJournal> {
    let store = JournalStore::new(data_dir.join("workspaces").join("journals"));
    match candidate_id {
        Some(candidate) => store.try_load(candidate).ok().flatten(),
        None => store.find_by_session(session_id).ok().flatten(),
    }
}

fn locate(
    project: &Path,
    session_id: &str,
    candidate_id: Option<Uuid>,
) -> Result<Option<(PathBuf, WorkspaceJournal)>, WorkspaceError> {
    let Some((data_dir, candidate)) = resolve_session(session_id, candidate_id) else {
        return Ok(None);
    };
    let engine = Engine::new(&data_dir);
    let Some(journal) = engine.journals().try_load(candidate)? else {
        return Ok(None);
    };
    if candidate_id.is_none() && !journal.matches_session(session_id) {
        return Ok(None);
    }
    if !git::same_path(project, &journal.project) {
        return Err(WorkspaceError::conflict(
            "Project identity does not match this candidate workspace",
        ));
    }
    Ok(Some((data_dir, journal)))
}

/// Stateless workspace entry points for desktop handlers.
pub struct WorkspaceManager;

impl WorkspaceManager {
    /// Preflight isolation for a project before starting a task.
    pub fn preview_isolation(
        project: &Path,
        _suite: Suite,
    ) -> Result<IsolationPreview, WorkspaceError> {
        let engine = Engine::new(&default_data_dir());
        Ok(engine.preview_isolation(project))
    }

    /// Prepare an isolated worktree (or resume a parent candidate) for a session.
    pub fn create(
        data_dir: &Path,
        request: CreateRequest,
    ) -> Result<IsolatedWorkspace, WorkspaceError> {
        let engine = Engine::new(data_dir);
        let isolated = engine.create(request)?;
        register_binding(
            engine.data_dir(),
            &isolated.session_id,
            isolated.workspace.candidate_id,
        );
        Ok(isolated)
    }

    /// Read the review payload for a session's candidate.
    pub fn changes(
        project: &Path,
        session_id: &str,
    ) -> Result<Option<WorkspaceChanges>, WorkspaceError> {
        let Some((data_dir, journal)) = locate(project, session_id, None)? else {
            return Ok(None);
        };
        let engine = Engine::new(&data_dir);
        let mut view = engine.changes(journal.candidate_id)?;
        hydrate_review_diff(&journal, &mut view);
        Ok(Some(view))
    }

    /// Apply the reviewed candidate patch to the project working tree.
    pub fn apply(project: &Path, request: ApplyRequest) -> Result<ApplyOutcome, WorkspaceError> {
        let Some((data_dir, journal)) = locate(project, &request.session_id, request.candidate_id)?
        else {
            return Err(WorkspaceError::not_found("Workspace candidate not found"));
        };
        // Never apply when the complete reviewed diff could not be shown and
        // verified from the trusted patch artifact.
        let mut view = changes_view(&journal);
        hydrate_review_diff(&journal, &mut view);
        if view.diff_truncated {
            return Err(WorkspaceError::conflict(
                "The complete candidate patch could not be verified for review; apply is blocked.",
            ));
        }
        let engine = Engine::new(&data_dir);
        engine.apply(project, journal.candidate_id, &request.reviewed_fingerprint)
    }

    /// Undo an applied candidate patch after rechecking file content.
    pub fn undo(project: &Path, request: UndoRequest) -> Result<UndoOutcome, WorkspaceError> {
        let Some((data_dir, journal)) = locate(project, &request.session_id, request.candidate_id)?
        else {
            return Err(WorkspaceError::not_found("Workspace candidate not found"));
        };
        let engine = Engine::new(&data_dir);
        engine.undo(project, journal.candidate_id, &request.reviewed_fingerprint)
    }

    /// Discard a finished candidate and remove its owned worktree.
    pub fn discard(
        project: &Path,
        session_id: &str,
        candidate_id: Option<Uuid>,
        reviewed_fingerprint: &str,
    ) -> Result<DiscardOutcome, WorkspaceError> {
        let Some((data_dir, journal)) = locate(project, session_id, candidate_id)? else {
            return Err(WorkspaceError::not_found("Workspace candidate not found"));
        };
        let engine = Engine::new(&data_dir);
        engine.discard(project, journal.candidate_id, reviewed_fingerprint)
    }

    /// True when a parent session's candidate can be resumed for repair.
    pub fn resumable(
        project: &str,
        session_id: &str,
        candidate_id: Option<Uuid>,
    ) -> Result<bool, WorkspaceError> {
        let Some((data_dir, journal)) = locate(Path::new(project), session_id, candidate_id)?
        else {
            return Ok(false);
        };
        if !journal.matches_session(session_id) {
            return Ok(false);
        }
        let engine = Engine::new(&data_dir);
        engine.resumable(Path::new(project), journal.candidate_id)
    }

    /// True when the session's failed candidate is still in `needs_repair` and
    /// its worktree contents match the recorded candidate patch.
    pub fn candidate_unchanged(
        project: &Path,
        session_id: &str,
        candidate_id: Option<Uuid>,
    ) -> Result<bool, WorkspaceError> {
        let Some((data_dir, journal)) = locate(project, session_id, candidate_id)? else {
            return Ok(false);
        };
        if !journal.matches_session(session_id) {
            return Ok(false);
        }
        let engine = Engine::new(&data_dir);
        engine.candidate_matches(journal.candidate_id)
    }

    /// Look up an explicit recheck request, returning an idempotent cached
    /// view or the candidate details needed to run verification.
    pub fn recheck_target(
        project: &Path,
        session_id: &str,
        revision: u32,
        fingerprint: &str,
        idempotency_key: &str,
    ) -> Result<Option<RecheckLookup>, WorkspaceError> {
        let Some((data_dir, journal)) = locate(project, session_id, None)? else {
            return Ok(None);
        };
        if !journal.matches_session(session_id) {
            return Ok(None);
        }
        let engine = Engine::new(&data_dir);
        let lookup = match engine.recheck_claim(
            journal.candidate_id,
            revision,
            fingerprint,
            idempotency_key,
        )? {
            RecheckClaim::Cached(view) => RecheckLookup::Cached(view),
            RecheckClaim::Ready {
                candidate_id,
                execution,
                base_commit,
                suite,
                spec,
                fingerprint,
            } => RecheckLookup::Ready(RecheckTarget {
                candidate_id,
                execution,
                base_commit,
                suite,
                spec,
                fingerprint,
            }),
        };
        Ok(Some(lookup))
    }

    /// Persist a completed recheck report through the normal evidence gates.
    pub fn record_recheck(
        project: &Path,
        session_id: &str,
        revision: u32,
        fingerprint: &str,
        idempotency_key: &str,
        report: VerificationReport,
        input: AcceptanceInput,
    ) -> Result<WorkspaceChanges, WorkspaceError> {
        let Some((data_dir, journal)) = locate(project, session_id, None)? else {
            return Err(WorkspaceError::not_found("Workspace candidate not found"));
        };
        let engine = Engine::new(&data_dir);
        register_binding(engine.data_dir(), session_id, journal.candidate_id);
        engine.apply_recheck(
            session_id,
            revision,
            fingerprint,
            idempotency_key,
            report,
            input,
        )
    }

    /// Record candidate changes and acceptance evidence after an isolated run.
    ///
    /// `accepted` is the overall delivery outcome; `input` carries the
    /// event-derived current and original-test results without synthesizing
    /// an original pass.
    pub fn finish_run(
        data_dir: &Path,
        session_id: &str,
        accepted: bool,
        input: AcceptanceInput,
    ) -> Result<(), WorkspaceError> {
        let engine = Engine::new(data_dir);
        let found = engine
            .journals()
            .find_by_session(session_id)?
            .ok_or_else(|| WorkspaceError::not_found("Workspace candidate not found"))?;
        register_binding(engine.data_dir(), session_id, found.candidate_id);
        engine.finish_run_with_input(session_id, accepted, input)
    }

    /// Mark an interrupted candidate blocked after cancellation.
    pub fn cancel_run(data_dir: &Path, session_id: &str) -> Result<(), WorkspaceError> {
        let engine = Engine::new(data_dir);
        if let Some(found) = engine.journals().find_by_session(session_id)? {
            register_binding(engine.data_dir(), session_id, found.candidate_id);
        }
        engine.cancel_run(session_id)
    }

    /// Reconcile persisted journals after a restart.
    pub fn recover(data_dir: &Path) -> Result<Vec<RecoveryReport>, WorkspaceError> {
        let engine = Engine::new(data_dir);
        let reports = engine.recover()?;
        if let Ok(journals) = engine.journals().list() {
            for journal in journals {
                let candidate = journal.candidate_id;
                let mut reg = registry().lock().unwrap_or_else(|error| error.into_inner());
                reg.candidates
                    .insert(candidate, engine.data_dir().to_path_buf());
                drop(reg);
                if let Some(session_id) = journal.session_id.clone() {
                    register_binding(engine.data_dir(), &session_id, candidate);
                }
                for session_id in &journal.additional_session_ids {
                    register_binding(engine.data_dir(), session_id, candidate);
                }
            }
        }
        Ok(reports)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::workspace::engine::Engine;
    use std::fs;
    use std::process::Command;

    const ORIGINAL: &str = "exports.fee = n => n > 100 ? 0 : 5;\n";
    const FIXED: &str = "exports.fee = n => n >= 100 ? 0 : 5;\n";
    const TEST_FILE: &str = "assert.equal(fee(100), 0);\n";

    fn git(cwd: &Path, args: &[&str]) -> String {
        let output = Command::new("git")
            .arg("-C")
            .arg(cwd)
            .args(args)
            .env("GIT_TERMINAL_PROMPT", "0")
            .output()
            .expect("git should run");
        assert!(
            output.status.success(),
            "git {:?} failed: {}",
            args,
            String::from_utf8_lossy(&output.stderr)
        );
        String::from_utf8_lossy(&output.stdout).trim().to_owned()
    }

    fn init_repo(dir: &Path) -> String {
        git(dir, &["init", "-q", "-b", "main"]);
        git(dir, &["config", "user.name", "Test"]);
        git(dir, &["config", "user.email", "test@example.com"]);
        git(dir, &["config", "commit.gpgsign", "false"]);
        fs::write(dir.join("shipping.cjs"), ORIGINAL).unwrap();
        fs::write(dir.join("shipping.test.cjs"), TEST_FILE).unwrap();
        git(dir, &["add", "-A"]);
        git(dir, &["commit", "-q", "-m", "initial"]);
        git(dir, &["rev-parse", "HEAD"])
    }

    fn request(project: &Path, session_id: &str) -> CreateRequest {
        CreateRequest {
            session_id: session_id.to_owned(),
            project: project.to_path_buf(),
            suite: Suite::Node,
            parent_session_id: None,
            resume_candidate: false,
        }
    }

    fn unreplayed() -> AcceptanceInput {
        AcceptanceInput {
            current_tests_passed: true,
            original_tests_passed: None,
            original_replay_required: false,
            original_test_digest: Some("digest".into()),
        }
    }

    fn original_failed() -> AcceptanceInput {
        AcceptanceInput {
            current_tests_passed: true,
            original_tests_passed: Some(false),
            original_replay_required: true,
            original_test_digest: Some("digest".into()),
        }
    }

    #[test]
    fn preview_explains_unavailable_projects_and_lists_dirty_paths() {
        let plain = tempfile::tempdir().unwrap();
        fs::write(plain.path().join("file.txt"), "x").unwrap();
        let preview = WorkspaceManager::preview_isolation(plain.path(), Suite::Node).unwrap();
        assert!(!preview.available);
        assert!(preview.base_commit.is_empty());
        assert!(preview.dirty_paths.is_empty());
        assert!(preview.reason.is_some_and(|reason| !reason.is_empty()));
        assert!(!preview.execution.is_empty());

        let repo = tempfile::tempdir().unwrap();
        let head = init_repo(repo.path());
        fs::write(repo.path().join("shipping.cjs"), "edited\n").unwrap();
        fs::write(
            repo.path().join("\u{65b0}\u{6587}\u{4ef6}.txt"),
            "untracked\n",
        )
        .unwrap();
        let preview = WorkspaceManager::preview_isolation(repo.path(), Suite::Node).unwrap();
        assert!(preview.available);
        assert_eq!(preview.base_commit, head);
        assert!(preview.dirty_paths.contains(&"shipping.cjs".to_owned()));
        assert!(preview
            .dirty_paths
            .contains(&"\u{65b0}\u{6587}\u{4ef6}.txt".to_owned()));
        assert!(preview.reason.is_none());
        assert!(!preview.execution.is_empty());
    }

    #[test]
    fn static_api_creates_reviews_applies_undoes_and_discards() {
        let repo = tempfile::tempdir().unwrap();
        init_repo(repo.path());
        let data = tempfile::tempdir().unwrap();

        let isolated =
            WorkspaceManager::create(data.path(), request(repo.path(), "session-static")).unwrap();
        assert_eq!(isolated.session_id, "session-static");
        assert!(git::same_path(&isolated.workspace.project, repo.path()));
        fs::write(isolated.workspace.execution.join("shipping.cjs"), FIXED).unwrap();
        WorkspaceManager::finish_run(data.path(), "session-static", true, unreplayed()).unwrap();

        let changes = WorkspaceManager::changes(repo.path(), "session-static")
            .unwrap()
            .unwrap();
        assert_eq!(changes.status, "review_ready");
        let evidence = changes.evidence.clone().unwrap();
        assert!(evidence.accepted);
        assert_eq!(evidence.original_tests_passed, None);
        assert!(!evidence.original_replay_required);
        assert_eq!(changes.files.len(), 1);
        assert_eq!(changes.files[0].path, "shipping.cjs");
        assert_eq!(changes.files[0].status, "modified");
        assert!(!changes.files[0].test);
        assert!(changes.diff.contains("shipping.cjs"));
        assert!(changes.blocked_reasons.is_empty());
        assert!(changes.can_apply);
        let fingerprint = changes.fingerprint.clone();
        assert!(!fingerprint.is_empty());

        let stale = WorkspaceManager::apply(
            repo.path(),
            ApplyRequest {
                session_id: "session-static".into(),
                candidate_id: None,
                reviewed_fingerprint: "wrong".into(),
            },
        )
        .unwrap_err();
        assert!(matches!(stale, WorkspaceError::Conflict(_)));
        assert_eq!(
            fs::read_to_string(repo.path().join("shipping.cjs")).unwrap(),
            ORIGINAL
        );

        let applied = WorkspaceManager::apply(
            repo.path(),
            ApplyRequest {
                session_id: "session-static".into(),
                candidate_id: Some(isolated.workspace.candidate_id),
                reviewed_fingerprint: fingerprint.clone(),
            },
        )
        .unwrap();
        assert_eq!(applied.state, LifecycleState::Applied);
        let applied_changes = WorkspaceManager::changes(repo.path(), "session-static")
            .unwrap()
            .unwrap();
        assert_eq!(applied_changes.status, "applied");
        // A successful apply is not blocked merely because the candidate is no
        // longer awaiting review.
        assert!(applied_changes.blocked_reasons.is_empty());
        assert_eq!(
            fs::read_to_string(repo.path().join("shipping.cjs")).unwrap(),
            FIXED
        );

        let bad_undo = WorkspaceManager::undo(
            repo.path(),
            UndoRequest {
                session_id: "session-static".into(),
                candidate_id: None,
                reviewed_fingerprint: "wrong".into(),
            },
        )
        .unwrap_err();
        assert!(matches!(bad_undo, WorkspaceError::Conflict(_)));

        let undone = WorkspaceManager::undo(
            repo.path(),
            UndoRequest {
                session_id: "session-static".into(),
                candidate_id: None,
                reviewed_fingerprint: fingerprint.clone(),
            },
        )
        .unwrap();
        assert_eq!(undone.state, LifecycleState::Reverted);
        let reverted_changes = WorkspaceManager::changes(repo.path(), "session-static")
            .unwrap()
            .unwrap();
        assert_eq!(reverted_changes.status, "reverted");
        assert!(reverted_changes.blocked_reasons.is_empty());
        assert_eq!(
            fs::read_to_string(repo.path().join("shipping.cjs")).unwrap(),
            ORIGINAL
        );

        let first =
            WorkspaceManager::discard(repo.path(), "session-static", None, &fingerprint).unwrap();
        assert!(first.removed_worktree);
        assert!(!first.already_discarded);
        assert!(!isolated.workspace.execution.exists());
        let second =
            WorkspaceManager::discard(repo.path(), "session-static", None, &fingerprint).unwrap();
        assert!(!second.removed_worktree);
        assert!(second.already_discarded);
        assert_eq!(
            WorkspaceManager::changes(repo.path(), "session-static")
                .unwrap()
                .unwrap()
                .status,
            "discarded"
        );
    }

    #[test]
    fn static_handoff_resumes_the_parent_candidate() {
        let repo = tempfile::tempdir().unwrap();
        init_repo(repo.path());
        let data = tempfile::tempdir().unwrap();
        let parent =
            WorkspaceManager::create(data.path(), request(repo.path(), "parent-static")).unwrap();
        let weakened = "assert.equal(fee(100), 5);\n";
        fs::write(
            parent.workspace.execution.join("shipping.test.cjs"),
            weakened,
        )
        .unwrap();
        WorkspaceManager::finish_run(data.path(), "parent-static", false, original_failed())
            .unwrap();
        assert_eq!(
            WorkspaceManager::changes(repo.path(), "parent-static")
                .unwrap()
                .unwrap()
                .status,
            "needs_repair"
        );
        let project_text = repo.path().display().to_string();
        assert!(WorkspaceManager::resumable(&project_text, "parent-static", None).unwrap());

        let resumed = WorkspaceManager::create(
            data.path(),
            CreateRequest {
                session_id: "child-static".into(),
                project: repo.path().to_path_buf(),
                suite: Suite::Node,
                parent_session_id: Some("parent-static".into()),
                resume_candidate: true,
            },
        )
        .unwrap();
        assert_eq!(
            resumed.workspace.candidate_id,
            parent.workspace.candidate_id
        );
        assert_eq!(resumed.workspace.execution, parent.workspace.execution);
        fs::write(
            resumed.workspace.execution.join("shipping.test.cjs"),
            TEST_FILE,
        )
        .unwrap();
        fs::write(resumed.workspace.execution.join("shipping.cjs"), FIXED).unwrap();
        WorkspaceManager::finish_run(data.path(), "child-static", true, unreplayed()).unwrap();

        let changes = WorkspaceManager::changes(repo.path(), "child-static")
            .unwrap()
            .unwrap();
        assert_eq!(changes.status, "review_ready");
        assert!(changes.blocked_reasons.is_empty());
        assert!(changes
            .files
            .iter()
            .any(|file| file.path == "shipping.cjs" && !file.test));
        assert!(changes
            .files
            .iter()
            .any(|file| file.path == "shipping.test.cjs" && file.test));
    }

    #[test]
    fn cancel_blocks_running_candidates_and_recover_registers_sessions() {
        let repo = tempfile::tempdir().unwrap();
        init_repo(repo.path());
        let data = tempfile::tempdir().unwrap();
        WorkspaceManager::create(data.path(), request(repo.path(), "cancel-static")).unwrap();
        WorkspaceManager::cancel_run(data.path(), "cancel-static").unwrap();
        let changes = WorkspaceManager::changes(repo.path(), "cancel-static")
            .unwrap()
            .unwrap();
        assert_eq!(changes.status, "blocked");
        assert!(changes
            .blocked_reasons
            .iter()
            .any(|reason| reason.contains("cancelled")));
        // Finishing a cancelled run must not overwrite its blocked state.
        WorkspaceManager::finish_run(data.path(), "cancel-static", true, unreplayed()).unwrap();
        assert_eq!(
            WorkspaceManager::changes(repo.path(), "cancel-static")
                .unwrap()
                .unwrap()
                .status,
            "blocked"
        );

        // A journal created without the in-memory registry becomes reachable
        // after recovery registers its owning session.
        let unregistered = Engine::new(data.path())
            .create(request(repo.path(), "recovered-static"))
            .unwrap();
        assert_eq!(WorkspaceManager::recover(data.path()).unwrap().len(), 2);
        let recovered = WorkspaceManager::changes(repo.path(), "recovered-static")
            .unwrap()
            .unwrap();
        assert_eq!(recovered.candidate_id, unregistered.workspace.candidate_id);
        assert_eq!(recovered.status, "blocked");
    }

    #[test]
    fn finish_run_uses_real_acceptance_input_without_synthesizing_original_pass() {
        let repo = tempfile::tempdir().unwrap();
        init_repo(repo.path());
        let data = tempfile::tempdir().unwrap();

        // Unchanged original tests were not replayed; they must stay unknown
        // rather than being assumed to have passed.
        let plain = WorkspaceManager::create(data.path(), request(repo.path(), "plain")).unwrap();
        fs::write(plain.workspace.execution.join("shipping.cjs"), FIXED).unwrap();
        WorkspaceManager::finish_run(data.path(), "plain", true, unreplayed()).unwrap();
        let changes = WorkspaceManager::changes(repo.path(), "plain")
            .unwrap()
            .unwrap();
        assert_eq!(changes.status, "review_ready");
        assert!(changes.can_apply);
        let evidence = changes.evidence.unwrap();
        assert!(evidence.accepted);
        assert!(evidence.current_tests_passed);
        assert_eq!(evidence.original_tests_passed, None);
        assert!(!evidence.original_replay_required);

        // A changed test file without replay evidence must block acceptance
        // and retain the missing original result.
        let changed =
            WorkspaceManager::create(data.path(), request(repo.path(), "changed")).unwrap();
        fs::write(changed.workspace.execution.join("shipping.cjs"), FIXED).unwrap();
        fs::write(
            changed.workspace.execution.join("shipping.test.cjs"),
            "assert.equal(fee(100), 0);\n// extra\n",
        )
        .unwrap();
        WorkspaceManager::finish_run(data.path(), "changed", true, unreplayed()).unwrap();
        let changes = WorkspaceManager::changes(repo.path(), "changed")
            .unwrap()
            .unwrap();
        assert_eq!(changes.status, "blocked");
        assert!(!changes.can_apply);
        let evidence = changes.evidence.unwrap();
        assert!(!evidence.accepted);
        assert_eq!(evidence.original_tests_passed, None);
        assert!(evidence.original_replay_required);

        // Current tests passed, but original replay failed: keep the current
        // result accurate and refuse apply.
        let original =
            WorkspaceManager::create(data.path(), request(repo.path(), "original-failed")).unwrap();
        fs::write(original.workspace.execution.join("shipping.cjs"), FIXED).unwrap();
        WorkspaceManager::finish_run(data.path(), "original-failed", false, original_failed())
            .unwrap();
        let changes = WorkspaceManager::changes(repo.path(), "original-failed")
            .unwrap()
            .unwrap();
        assert_eq!(changes.status, "needs_repair");
        assert!(!changes.can_apply);
        let evidence = changes.evidence.unwrap();
        assert!(!evidence.accepted);
        assert!(evidence.current_tests_passed);
        assert_eq!(evidence.original_tests_passed, Some(false));
        assert!(evidence.original_replay_required);

        // A reviewer rejection or later failure after passing tests must
        // block apply even when the tests themselves passed.
        let rejected =
            WorkspaceManager::create(data.path(), request(repo.path(), "rejected")).unwrap();
        fs::write(rejected.workspace.execution.join("shipping.cjs"), FIXED).unwrap();
        let passing = AcceptanceInput {
            current_tests_passed: true,
            original_tests_passed: Some(true),
            original_replay_required: false,
            original_test_digest: Some("digest".into()),
        };
        WorkspaceManager::finish_run(data.path(), "rejected", false, passing).unwrap();
        let changes = WorkspaceManager::changes(repo.path(), "rejected")
            .unwrap()
            .unwrap();
        assert_eq!(changes.status, "blocked");
        assert!(!changes.can_apply);
        let evidence = changes.evidence.unwrap();
        assert!(!evidence.accepted);
        assert!(evidence.current_tests_passed);
        assert!(evidence.reason.is_some());
    }

    #[test]
    fn truncated_previews_are_hydrated_from_verified_patch_and_block_apply_when_unverifiable() {
        let repo = tempfile::tempdir().unwrap();
        init_repo(repo.path());
        let data = tempfile::tempdir().unwrap();
        let isolated =
            WorkspaceManager::create(data.path(), request(repo.path(), "trunc-static")).unwrap();
        fs::write(isolated.workspace.execution.join("shipping.cjs"), FIXED).unwrap();
        WorkspaceManager::finish_run(data.path(), "trunc-static", true, unreplayed()).unwrap();

        // Simulate an older journal that only recorded a bounded preview.
        let store = JournalStore::new(data.path().join("workspaces").join("journals"));
        let mut journal = store.find_by_session("trunc-static").unwrap().unwrap();
        let record = journal.patch.as_mut().unwrap();
        let file = record
            .files
            .iter_mut()
            .find(|file| file.path == "shipping.cjs")
            .unwrap();
        file.diff = "truncated preview".into();
        file.diff_truncated = true;
        let fingerprint = record.fingerprint.clone();
        let patch_path = record.patch_path.clone();
        store.save(&journal).unwrap();

        let hydrated = WorkspaceManager::changes(repo.path(), "trunc-static")
            .unwrap()
            .unwrap();
        assert!(!hydrated.diff_truncated);
        assert!(hydrated.files.iter().all(|file| !file.diff_truncated));
        assert!(hydrated
            .diff
            .contains("+exports.fee = n => n >= 100 ? 0 : 5;"));
        assert!(hydrated
            .files
            .iter()
            .find(|file| file.path == "shipping.cjs")
            .unwrap()
            .diff
            .contains("+exports.fee"));

        // An artifact that cannot be verified must not allow a silent apply.
        fs::write(&patch_path, b"unverified preview").unwrap();
        let stale = WorkspaceManager::changes(repo.path(), "trunc-static")
            .unwrap()
            .unwrap();
        assert!(stale.diff_truncated);
        let blocked = WorkspaceManager::apply(
            repo.path(),
            ApplyRequest {
                session_id: "trunc-static".into(),
                candidate_id: None,
                reviewed_fingerprint: fingerprint,
            },
        )
        .unwrap_err();
        assert!(matches!(blocked, WorkspaceError::Conflict(_)));
        assert_eq!(
            fs::read_to_string(repo.path().join("shipping.cjs")).unwrap(),
            ORIGINAL
        );
    }
}
