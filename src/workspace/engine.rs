//! Core workspace engine: isolation lifecycle, candidate review, apply, undo,
//! discard and crash recovery. The public static API in [`super::service`]
//! resolves session bindings and delegates here.

use std::collections::{BTreeSet, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use uuid::Uuid;

use crate::delivery::Suite;

use super::evidence::{evaluate_acceptance_with_verification, AcceptanceInput, AcceptanceVerdict};
use super::git;
use super::journal::{
    AppliedFile, AppliedRecord, JournalStore, ManualInspection, PendingOperation, RecheckRecord,
    WorkspaceJournal, JOURNAL_VERSION,
};
use super::lifecycle::{LifecycleState, RecoveryOutcome, RecoveryReport};
use super::patch::{self, FileStatus, PatchOptions, PatchRecord};
use super::service::{
    changes_view, ApplyOutcome, CreateRequest, DiscardOutcome, IsolatedWorkspace, IsolationPreview,
    UndoOutcome, WorkspaceChanges,
};
use super::{
    is_link_metadata, now_ms, sha256_hex, validate_relative_path, write_atomic, FileFingerprint,
    IsolationErrorKind, RunWorkspace, WorkspaceError,
};
use crate::delivery::regression::VerificationReport;
use crate::delivery::targets::VerificationSpec;

/// Directory inside one candidate's artifacts holding byte-exact pre-apply
/// copies used to restore originals during undo.
const ORIGINALS_DIR: &str = "originals";

/// Internal engine bound to one application data directory.
pub(crate) struct Engine {
    data_dir: PathBuf,
    root: PathBuf,
    journals: JournalStore,
    artifacts: PathBuf,
    worktrees: PathBuf,
    tmp: PathBuf,
    options: PatchOptions,
    locks: ProjectLocks,
}

impl Engine {
    pub(crate) fn new(data_dir: &Path) -> Self {
        Self::with_options(data_dir, PatchOptions::default())
    }

    pub(crate) fn with_options(data_dir: &Path, options: PatchOptions) -> Self {
        let data_dir = normalize_future_path(data_dir);
        let root = data_dir.join("workspaces");
        let journals = JournalStore::new(root.join("journals"));
        Self {
            data_dir,
            artifacts: root.join("artifacts"),
            worktrees: root.join("worktrees"),
            tmp: root.join("tmp"),
            journals,
            root,
            options,
            locks: ProjectLocks::default(),
        }
    }

    pub(crate) fn data_dir(&self) -> &Path {
        &self.data_dir
    }

    pub(crate) fn journals(&self) -> &JournalStore {
        &self.journals
    }

    fn execution_dir_for(&self, candidate_id: Uuid) -> PathBuf {
        self.worktrees.join(candidate_id.to_string())
    }

    fn artifact_dir_for(&self, candidate_id: Uuid) -> PathBuf {
        self.artifacts.join(candidate_id.to_string())
    }

    /// Deterministic artifact path for the exact bytes of one original file.
    fn original_artifact_path(&self, candidate_id: Uuid, relative: &str) -> PathBuf {
        self.artifact_dir_for(candidate_id)
            .join(ORIGINALS_DIR)
            .join(format!("{}.orig", sha256_hex(relative.as_bytes())))
    }

    /// Build an isolation preview without mutating anything.
    pub(crate) fn preview_isolation(&self, project: &Path) -> IsolationPreview {
        let mut preview = IsolationPreview {
            available: false,
            base_commit: String::new(),
            dirty_paths: Vec::new(),
            reason: None,
            execution: self.worktrees.display().to_string(),
            local_changes: git::LocalChanges::default(),
            error_kind: None,
        };
        match git::discover_repository(project) {
            Ok(info) => {
                preview.base_commit = info.head.clone();
                match git::local_changes(&info.root) {
                    Ok(changes) => {
                        let mut dirty = BTreeSet::new();
                        for path in changes
                            .staged
                            .iter()
                            .chain(changes.unstaged.iter())
                            .chain(changes.untracked.iter())
                        {
                            dirty.insert(path.clone());
                        }
                        preview.dirty_paths = dirty.into_iter().collect();
                        preview.local_changes = changes;
                        preview.available = true;
                        preview.reason = None;
                        preview.error_kind = None;
                    }
                    Err(error) => {
                        preview.error_kind = Some(isolation_kind(&error));
                        preview.reason = Some(error.to_string());
                    }
                }
            }
            Err(WorkspaceError::Isolation(error)) => {
                preview.error_kind = Some(error.kind);
                preview.reason = Some(error.reason);
            }
            Err(error) => {
                preview.error_kind = Some(IsolationErrorKind::Other);
                preview.reason = Some(error.to_string());
            }
        }
        preview
    }

    fn ensure_managed_outside_project(&self, project: &Path) -> Result<(), WorkspaceError> {
        let project = normalize_future_path(project);
        let root = normalize_future_path(&self.root);
        if path_within(&root, &project) {
            return Err(WorkspaceError::isolation(
                IsolationErrorKind::ManagedRootInsideProject,
                "The Navo workspace directory is inside the project. Choose a data directory outside the project so isolated worktrees stay outside the working tree.",
            ));
        }
        Ok(())
    }

    /// Create a fresh isolated worktree or resume a parent candidate for repair.
    pub(crate) fn create(
        &self,
        request: CreateRequest,
    ) -> Result<IsolatedWorkspace, WorkspaceError> {
        if request.session_id.trim().is_empty() {
            return Err(WorkspaceError::invalid_state("Missing session identifier"));
        }
        let info = git::discover_repository(&request.project)?;
        self.ensure_managed_outside_project(&info.root)?;
        let _guard = self.locks.try_acquire(&info.root)?;

        if request.resume_candidate {
            return self.resume_candidate(request, &info);
        }

        let candidate_id = Uuid::new_v4();
        let execution = self.execution_dir_for(candidate_id);
        if path_within(&execution, &info.root) {
            return Err(WorkspaceError::isolation(
                IsolationErrorKind::ManagedRootInsideProject,
                "The isolated workspace would be inside the project. Choose a data directory outside the project.",
            ));
        }
        if self.journals.exists(candidate_id) {
            return Err(WorkspaceError::conflict(
                "A workspace candidate with this identifier already exists.",
            ));
        }
        if fs::symlink_metadata(&execution).is_ok() {
            return Err(WorkspaceError::isolation(
                IsolationErrorKind::PathOccupied,
                "The isolated workspace directory is already in use.",
            ));
        }
        if git::worktree_registered(&info.root, &execution)? {
            return Err(WorkspaceError::isolation(
                IsolationErrorKind::PathOccupied,
                "The isolated workspace path is already registered as a Git worktree.",
            ));
        }

        let now = now_ms();
        let mut journal = WorkspaceJournal {
            version: JOURNAL_VERSION,
            candidate_id,
            session_id: Some(request.session_id.clone()),
            additional_session_ids: Vec::new(),
            suite: Some(request.suite),
            project: info.root.clone(),
            execution: execution.clone(),
            base_commit: info.head.clone(),
            state: LifecycleState::Preparing,
            created_at_ms: now,
            updated_at_ms: now,
            touched_test_paths: Vec::new(),
            patch: None,
            evidence: None,
            pending: None,
            applied: None,
            manual_inspection: None,
            last_error: None,
            verification_spec: None,
            verification: None,
            verification_fingerprint: None,
            verification_base_commit: None,
            recheck: None,
        };
        // Persist ownership and the preparing state before touching Git so an
        // interrupted creation can always be verified and cleaned up.
        self.journals.save(&journal)?;

        if let Err(error) = git::add_detached_worktree(&info.root, &info.head, &execution) {
            let mut manual = None;
            if git::worktree_registered(&info.root, &execution).unwrap_or(false) {
                if let Err(cleanup) = git::remove_worktree(&info.root, &execution) {
                    manual = Some(ManualInspection {
                        operation: "create".into(),
                        detected_at_ms: now_ms(),
                        detail: format!(
                            "Interrupted workspace creation could not be cleaned up: {cleanup}"
                        ),
                        files: Vec::new(),
                    });
                }
            }
            journal.state = LifecycleState::Blocked;
            journal.last_error = Some(error.to_string());
            journal.manual_inspection = manual;
            journal.touch();
            let _ = self.journals.save(&journal);
            return Err(error);
        }

        let canonical_execution = normalize_future_path(&execution);
        if path_within(&canonical_execution, &info.root) {
            let _ = git::remove_worktree(&info.root, &execution);
            journal.state = LifecycleState::Blocked;
            journal.last_error =
                Some("The isolated workspace resolved inside the project and was removed.".into());
            journal.touch();
            let _ = self.journals.save(&journal);
            return Err(WorkspaceError::isolation(
                IsolationErrorKind::ManagedRootInsideProject,
                "The isolated workspace resolved inside the project.",
            ));
        }
        journal.state = journal.state.transition_to(LifecycleState::Running)?;
        journal.touch();
        if let Err(error) = self.journals.save(&journal) {
            let _ = git::remove_worktree(&info.root, &execution);
            return Err(error);
        }
        Ok(IsolatedWorkspace {
            workspace: journal.run_workspace(),
            session_id: request.session_id,
            state: journal.state,
            journal,
        })
    }

    fn resume_candidate(
        &self,
        request: CreateRequest,
        info: &git::RepositoryInfo,
    ) -> Result<IsolatedWorkspace, WorkspaceError> {
        let parent_id = request.parent_session_id.as_deref().ok_or_else(|| {
            WorkspaceError::invalid_state("resume_candidate requires parent_session_id")
        })?;
        let parent = self.journals.find_by_session(parent_id)?.ok_or_else(|| {
            WorkspaceError::conflict("Previous candidate cannot be resumed for repair")
        })?;
        let mut journal = self.journals.load(parent.candidate_id)?;
        if !git::same_path(&journal.project, &info.root) {
            return Err(WorkspaceError::conflict(
                "Previous candidate belongs to a different project",
            ));
        }
        if journal.state != LifecycleState::NeedsRepair
            || journal.pending.is_some()
            || journal.manual_inspection.is_some()
        {
            return Err(WorkspaceError::conflict(
                "Previous candidate cannot be resumed for repair",
            ));
        }
        if let Some(existing) = journal.suite {
            if existing != request.suite {
                return Err(WorkspaceError::conflict(
                    "Previous candidate uses a different test runner",
                ));
            }
        }
        if !journal.execution.is_dir()
            || !git::worktree_registered(&journal.project, &journal.execution)?
        {
            return Err(WorkspaceError::conflict(
                "Previous candidate worktree is no longer available",
            ));
        }
        // Refuse to resume a candidate whose worktree was modified, replaced
        // or otherwise drifted from its recorded failed patch.
        if let Err(error) = self.candidate_unchanged(&journal) {
            return Err(WorkspaceError::Conflict(format!(
                "Previous candidate content changed and cannot be resumed: {error}"
            )));
        }
        journal.associate_session(&request.session_id);
        journal.suite = Some(request.suite);
        journal.state = journal.state.transition_to(LifecycleState::Running)?;
        journal.last_error = None;
        journal.touch();
        self.journals.save(&journal)?;
        Ok(IsolatedWorkspace {
            workspace: journal.run_workspace(),
            session_id: request.session_id,
            state: journal.state,
            journal,
        })
    }

    /// Build and persist a candidate patch for a running journal.
    fn build_and_store_candidate(
        &self,
        journal: &mut WorkspaceJournal,
    ) -> Result<PatchRecord, WorkspaceError> {
        let suite = journal.suite.unwrap_or(Suite::Node);
        let build = patch::build_candidate_patch(
            &journal.execution,
            &journal.base_commit,
            &self.tmp,
            suite,
            &self.options,
        )?;
        let record = patch::store_patch(
            &build,
            &self.artifact_dir_for(journal.candidate_id),
            &journal.base_commit,
            now_ms(),
        )?;
        let changed = journal.patch.as_ref().is_none_or(|old| {
            old.fingerprint != record.fingerprint
                || old.base_commit != record.base_commit
                || old.excluded != record.excluded
        });
        if changed {
            journal.evidence = None;
            // A new candidate fingerprint invalidates any previous proof; the
            // required policy stays attached so the missing evidence blocks.
            journal.verification = None;
            journal.verification_fingerprint = None;
            journal.verification_base_commit = None;
        }
        journal.record_touched_tests(
            record
                .files
                .iter()
                .filter(|file| file.is_test)
                .map(|file| file.path.clone()),
        );
        journal.patch = Some(record.clone());
        Ok(record)
    }

    /// Legacy entry point for callers without delivery events.
    ///
    /// It never asserts that original tests passed; callers with delivery
    /// evidence must use [`Self::finish_run_with_input`].
    #[allow(dead_code)]
    pub(crate) fn finish_run(
        &self,
        session_id: &str,
        accepted: bool,
    ) -> Result<(), WorkspaceError> {
        let input = AcceptanceInput {
            current_tests_passed: accepted,
            original_tests_passed: None,
            original_replay_required: false,
            original_test_digest: None,
        };
        self.finish_run_with_input(session_id, accepted, input)
    }

    /// Record final delivery evidence for a completed or failed isolated run.
    ///
    /// `accepted` reports whether the overall delivery succeeded. A reviewer
    /// rejection or a later failure keeps it false even when tests passed.
    /// `input` must be derived from the actual delivery events; this method
    /// never invents an original-test pass.
    pub(crate) fn finish_run_with_input(
        &self,
        session_id: &str,
        accepted: bool,
        input: AcceptanceInput,
    ) -> Result<(), WorkspaceError> {
        let found = self
            .journals
            .find_by_session(session_id)?
            .ok_or_else(|| WorkspaceError::not_found("Workspace candidate not found"))?;
        let _guard = self.locks.try_acquire(&found.project)?;
        let mut journal = self.journals.load(found.candidate_id)?;
        if !journal.matches_session(session_id) {
            journal.associate_session(session_id);
        }
        if matches!(
            journal.state,
            LifecycleState::Blocked
                | LifecycleState::Discarded
                | LifecycleState::Applied
                | LifecycleState::Reverted
        ) {
            return Ok(());
        }
        if journal.pending.is_some() || journal.manual_inspection.is_some() {
            return Ok(());
        }
        if journal.state == LifecycleState::NeedsRepair {
            journal.state = journal.state.transition_to(LifecycleState::Running)?;
        }
        if !matches!(
            journal.state,
            LifecycleState::Running | LifecycleState::ReviewReady
        ) {
            return Ok(());
        }

        let scope_spec = crate::delivery::verification::current_spec();
        let scope_report = crate::delivery::verification::current_report();
        match self.build_and_store_candidate(&mut journal) {
            Ok(_) => {}
            Err(error) => {
                journal.state = journal
                    .state
                    .transition_to(LifecycleState::Blocked)
                    .unwrap_or(LifecycleState::Blocked);
                journal.evidence = None;
                journal.last_error = Some(error.to_string());
                journal.touch();
                self.journals.save(&journal)?;
                // Preserve the original delivery error in the session, which
                // remains the primary failure for the user.
                return Ok(());
            }
        }
        if let Some(spec) = &scope_spec {
            journal.verification_spec = Some(spec.clone());
        }
        if let Some(report) = &scope_report {
            journal.verification = Some(report.clone());
            if journal.verification_spec.is_none() {
                journal.verification_spec = Some(report.spec.clone());
            }
        }
        journal.state = journal.state.transition_to(LifecycleState::ReviewReady)?;
        let patch = journal
            .patch
            .clone()
            .ok_or_else(|| WorkspaceError::invalid_state("Candidate patch unavailable"))?;
        // Bind fresh proof to the exact candidate fingerprint and base commit.
        // When no fresh report was produced, an older proof is reusable only
        // if it was already bound to this identical candidate.
        if journal.verification_spec.is_some() {
            match journal.verification.as_ref() {
                Some(_)
                    if scope_report.is_none()
                        && journal.verification_fingerprint.as_deref()
                            == Some(patch.fingerprint.as_str())
                        && journal.verification_base_commit.as_deref()
                            == Some(patch.base_commit.as_str()) => {}
                Some(_) => {
                    journal.verification_fingerprint = Some(patch.fingerprint.clone());
                    journal.verification_base_commit = Some(patch.base_commit.clone());
                }
                None => {
                    journal.verification_fingerprint = None;
                    journal.verification_base_commit = None;
                }
            }
        }
        let (mut evidence, mut verdict) = evaluate_acceptance_with_verification(
            &patch,
            &input,
            now_ms(),
            journal.verification_spec.as_ref(),
            journal.verification.as_ref(),
        );
        if verdict == AcceptanceVerdict::Accepted && !accepted {
            // Passing tests are not enough when the overall run failed later,
            // for example because the reviewer rejected the candidate.
            verdict = AcceptanceVerdict::Blocked;
            evidence.accepted = false;
            evidence.reason =
                Some("The run did not pass final verification after testing".to_owned());
        }
        journal.evidence = Some(evidence.clone());
        match verdict {
            AcceptanceVerdict::Accepted => {
                journal.last_error = None;
            }
            AcceptanceVerdict::NeedsRepair => {
                journal.state = journal.state.transition_to(LifecycleState::NeedsRepair)?;
                journal.last_error = evidence.reason;
            }
            AcceptanceVerdict::Blocked => {
                journal.state = journal.state.transition_to(LifecycleState::Blocked)?;
                journal.last_error = evidence.reason;
            }
        }
        journal.touch();
        self.journals.save(&journal)?;
        Ok(())
    }

    /// Mark an isolated candidate blocked after cancellation.
    pub(crate) fn cancel_run(&self, session_id: &str) -> Result<(), WorkspaceError> {
        let found = match self.journals.find_by_session(session_id)? {
            Some(journal) => journal,
            None => return Ok(()),
        };
        let _guard = self.locks.try_acquire(&found.project)?;
        let mut journal = self.journals.load(found.candidate_id)?;
        if matches!(
            journal.state,
            LifecycleState::Preparing
                | LifecycleState::Running
                | LifecycleState::ReviewReady
                | LifecycleState::NeedsRepair
        ) {
            journal.state = journal
                .state
                .transition_to(LifecycleState::Blocked)
                .unwrap_or(LifecycleState::Blocked);
            journal.evidence = None;
            journal.last_error = Some("The run was cancelled before completion.".into());
            journal.touch();
            self.journals.save(&journal)?;
        }
        Ok(())
    }

    /// Generate a candidate patch for a running candidate (test/integration API).
    #[allow(dead_code)]
    pub(crate) fn generate_candidate(
        &self,
        candidate_id: Uuid,
        _suite: Suite,
    ) -> Result<WorkspaceChanges, WorkspaceError> {
        let initial = self.journals.load(candidate_id)?;
        let _guard = self.locks.try_acquire(&initial.project)?;
        let mut journal = self.journals.load(candidate_id)?;
        if journal.state == LifecycleState::NeedsRepair {
            journal.state = journal.state.transition_to(LifecycleState::Running)?;
        }
        if journal.state != LifecycleState::Running {
            return Err(WorkspaceError::invalid_state(format!(
                "Candidate is {}; running is required to generate changes",
                journal.state.as_str()
            )));
        }
        if let Err(error) = self.build_and_store_candidate(&mut journal) {
            journal.state = journal
                .state
                .transition_to(LifecycleState::Blocked)
                .unwrap_or(LifecycleState::Blocked);
            journal.evidence = None;
            journal.last_error = Some(error.to_string());
            journal.touch();
            let _ = self.journals.save(&journal);
            return Err(error);
        }
        journal.state = journal.state.transition_to(LifecycleState::ReviewReady)?;
        journal.last_error = None;
        journal.touch();
        self.journals.save(&journal)?;
        Ok(changes_view(&journal))
    }

    /// Record test evidence for the current reviewed candidate.
    #[allow(dead_code)]
    pub(crate) fn record_acceptance(
        &self,
        candidate_id: Uuid,
        input: AcceptanceInput,
    ) -> Result<WorkspaceChanges, WorkspaceError> {
        let initial = self.journals.load(candidate_id)?;
        let _guard = self.locks.try_acquire(&initial.project)?;
        let mut journal = self.journals.load(candidate_id)?;
        if journal.state != LifecycleState::ReviewReady {
            return Err(WorkspaceError::invalid_state(format!(
                "Candidate is {}; review_ready is required to record acceptance",
                journal.state.as_str()
            )));
        }
        let patch = journal.patch.clone().ok_or_else(|| {
            WorkspaceError::invalid_state("No candidate patch has been generated")
        })?;
        if let Err(error) = self.candidate_unchanged(&journal) {
            return Err(self.invalidate_candidate(&mut journal, error));
        }
        let (evidence, verdict) = evaluate_acceptance_with_verification(
            &patch,
            &input,
            now_ms(),
            journal.verification_spec.as_ref(),
            journal.verification.as_ref(),
        );
        journal.evidence = Some(evidence.clone());
        match verdict {
            AcceptanceVerdict::Accepted => {
                journal.last_error = None;
            }
            AcceptanceVerdict::NeedsRepair => {
                journal.state = journal.state.transition_to(LifecycleState::NeedsRepair)?;
                journal.last_error = evidence.reason;
            }
            AcceptanceVerdict::Blocked => {
                journal.state = journal.state.transition_to(LifecycleState::Blocked)?;
                journal.last_error = evidence.reason;
            }
        }
        journal.touch();
        self.journals.save(&journal)?;
        Ok(changes_view(&journal))
    }

    /// Validate an explicit recheck request and return either an idempotent
    /// cached view or the candidate root needed to run verification.
    pub(crate) fn recheck_claim(
        &self,
        candidate_id: Uuid,
        revision: u32,
        fingerprint: &str,
        idempotency_key: &str,
    ) -> Result<RecheckClaim, WorkspaceError> {
        let initial = self.journals.load(candidate_id)?;
        let _guard = self.locks.try_acquire(&initial.project)?;
        let mut journal = self.journals.load(candidate_id)?;
        if journal.pending.is_some() || journal.manual_inspection.is_some() {
            return Err(WorkspaceError::conflict(
                "Recover or inspect the interrupted workspace operation before rechecking.",
            ));
        }
        if !matches!(
            journal.state,
            LifecycleState::ReviewReady | LifecycleState::NeedsRepair | LifecycleState::Blocked
        ) {
            return Err(WorkspaceError::conflict(format!(
                "Workspace state is {}; a recheck requires review_ready, needs_repair or blocked",
                journal.state.as_str()
            )));
        }
        let patch = journal
            .patch
            .clone()
            .ok_or_else(|| WorkspaceError::conflict("No candidate patch has been generated"))?;
        if patch.fingerprint != fingerprint {
            return Err(WorkspaceError::conflict(
                "The recheck fingerprint does not match the current candidate",
            ));
        }
        // A changed worktree invalidates both old proof and any cached
        // idempotent recheck result.
        if let Err(error) = self.candidate_unchanged(&journal) {
            return Err(self.invalidate_candidate(&mut journal, error));
        }
        if let Some(record) = &journal.recheck {
            if record.idempotency_key == idempotency_key {
                if record.fingerprint == fingerprint && record.revision == revision {
                    return Ok(RecheckClaim::Cached(changes_view(&journal)));
                }
                return Err(WorkspaceError::conflict(
                    "This idempotency key was already used for a different recheck",
                ));
            }
        }
        let spec = journal
            .verification_spec
            .clone()
            .or_else(|| {
                journal
                    .verification
                    .as_ref()
                    .map(|report| report.spec.clone())
            })
            .ok_or_else(|| {
                WorkspaceError::unsupported("This candidate has no verification plan to recheck")
            })?;
        Ok(RecheckClaim::Ready {
            candidate_id: journal.candidate_id,
            execution: journal.execution.clone(),
            base_commit: journal.base_commit.clone(),
            suite: journal.suite.unwrap_or(Suite::Node),
            spec,
            fingerprint: patch.fingerprint,
        })
    }

    /// Persist a completed recheck result and transition through the normal
    /// evidence gates. Repeating the same idempotency key returns the stored
    /// view without running again.
    pub(crate) fn apply_recheck(
        &self,
        session_id: &str,
        revision: u32,
        fingerprint: &str,
        idempotency_key: &str,
        report: VerificationReport,
        input: AcceptanceInput,
    ) -> Result<WorkspaceChanges, WorkspaceError> {
        let found = self
            .journals
            .find_by_session(session_id)?
            .ok_or_else(|| WorkspaceError::not_found("Workspace candidate not found"))?;
        let _guard = self.locks.try_acquire(&found.project)?;
        let mut journal = self.journals.load(found.candidate_id)?;
        if !journal.matches_session(session_id) {
            journal.associate_session(session_id);
        }
        if journal.pending.is_some() || journal.manual_inspection.is_some() {
            return Err(WorkspaceError::conflict(
                "Recover or inspect the interrupted workspace operation before rechecking.",
            ));
        }
        if !matches!(
            journal.state,
            LifecycleState::ReviewReady | LifecycleState::NeedsRepair | LifecycleState::Blocked
        ) {
            return Err(WorkspaceError::conflict(format!(
                "Workspace state is {}; a recheck requires review_ready, needs_repair or blocked",
                journal.state.as_str()
            )));
        }
        let patch = journal
            .patch
            .clone()
            .ok_or_else(|| WorkspaceError::conflict("No candidate patch has been generated"))?;
        if patch.fingerprint != fingerprint {
            return Err(WorkspaceError::conflict(
                "The recheck fingerprint does not match the current candidate",
            ));
        }
        if let Err(error) = self.candidate_unchanged(&journal) {
            return Err(self.invalidate_candidate(&mut journal, error));
        }
        if let Some(record) = &journal.recheck {
            if record.idempotency_key == idempotency_key {
                if record.fingerprint == fingerprint && record.revision == revision {
                    return Ok(changes_view(&journal));
                }
                return Err(WorkspaceError::conflict(
                    "This idempotency key was already used for a different recheck",
                ));
            }
        }
        journal.verification_spec = Some(report.spec.clone());
        journal.verification = Some(report.clone());
        journal.verification_fingerprint = Some(patch.fingerprint.clone());
        journal.verification_base_commit = Some(patch.base_commit.clone());
        journal.recheck = Some(RecheckRecord {
            revision,
            fingerprint: fingerprint.to_owned(),
            idempotency_key: idempotency_key.to_owned(),
            completed_at_ms: now_ms(),
        });
        let (evidence, verdict) = evaluate_acceptance_with_verification(
            &patch,
            &input,
            now_ms(),
            journal.verification_spec.as_ref(),
            journal.verification.as_ref(),
        );
        journal.evidence = Some(evidence.clone());
        journal.state = journal.state.transition_to(match verdict {
            AcceptanceVerdict::Accepted => LifecycleState::ReviewReady,
            AcceptanceVerdict::NeedsRepair => LifecycleState::NeedsRepair,
            AcceptanceVerdict::Blocked => LifecycleState::Blocked,
        })?;
        journal.last_error = match verdict {
            AcceptanceVerdict::Accepted => None,
            _ => evidence.reason.clone(),
        };
        journal.touch();
        self.journals.save(&journal)?;
        Ok(changes_view(&journal))
    }

    fn candidate_unchanged(&self, journal: &WorkspaceJournal) -> Result<(), WorkspaceError> {
        let Some(patch) = journal.patch.as_ref() else {
            return Err(WorkspaceError::invalid_state(
                "No candidate patch has been generated",
            ));
        };
        let suite = journal.suite.unwrap_or(Suite::Node);
        let build = match patch::build_candidate_patch(
            &journal.execution,
            &journal.base_commit,
            &self.tmp,
            suite,
            &self.options,
        ) {
            Ok(build) => build,
            Err(WorkspaceError::Unsupported(reason)) => {
                return Err(WorkspaceError::Conflict(format!(
                    "Candidate content changed after review: {reason}"
                )));
            }
            Err(WorkspaceError::Isolation(error)) => {
                return Err(WorkspaceError::Conflict(format!(
                    "Candidate content changed after review: {}",
                    error.reason
                )));
            }
            Err(error) => return Err(error),
        };
        // `PatchBuild` derives from `journal.base_commit`; compare the recorded
        // patch base against the journal to detect a stale candidate.
        if build.fingerprint != patch.fingerprint
            || patch.base_commit != journal.base_commit
            || build.excluded != patch.excluded
        {
            return Err(WorkspaceError::Conflict(
                "Candidate content changed after review. Review the latest changes and confirm again."
                    .into(),
            ));
        }
        Ok(())
    }

    /// Clear approval after the candidate worktree changed underneath us.
    fn invalidate_candidate(
        &self,
        journal: &mut WorkspaceJournal,
        error: WorkspaceError,
    ) -> WorkspaceError {
        let message = error.to_string();
        journal.evidence = None;
        // The old verification proof belongs to the previous candidate bytes
        // and must not remain visible or reusable after a candidate change.
        journal.verification = None;
        journal.verification_fingerprint = None;
        journal.verification_base_commit = None;
        journal.recheck = None;
        if journal.state == LifecycleState::ReviewReady {
            journal.state = LifecycleState::NeedsRepair;
        }
        journal.last_error = Some(message.clone());
        journal.touch();
        if let Err(save_error) = self.journals.save(journal) {
            return save_error;
        }
        WorkspaceError::Conflict(message)
    }

    /// Read a candidate review view.
    pub(crate) fn changes(&self, candidate_id: Uuid) -> Result<WorkspaceChanges, WorkspaceError> {
        let journal = self.journals.load(candidate_id)?;
        Ok(changes_view(&journal))
    }

    /// Apply the reviewed candidate patch to the user's working tree only.
    pub(crate) fn apply(
        &self,
        project: &Path,
        candidate_id: Uuid,
        reviewed_fingerprint: &str,
    ) -> Result<ApplyOutcome, WorkspaceError> {
        let initial = self.journals.load(candidate_id)?;
        let _guard = self.locks.try_acquire(&initial.project)?;
        let mut journal = self.journals.load(candidate_id)?;
        if journal.pending.is_some() || journal.manual_inspection.is_some() {
            return Err(WorkspaceError::conflict(
                "Recover or inspect the interrupted workspace operation before applying.",
            ));
        }
        let project_canon = fs::canonicalize(project)
            .map(git::strip_verbatim_prefix)
            .map_err(|error| {
                WorkspaceError::not_found(format!(
                    "Project directory is not accessible ({}): {error}",
                    project.display()
                ))
            })?;
        let info = git::discover_repository(&project_canon)?;
        if !git::same_path(&journal.project, &info.root) {
            return Err(WorkspaceError::conflict(
                "Project identity does not match this candidate workspace",
            ));
        }
        if info.head != journal.base_commit {
            return Err(WorkspaceError::conflict(
                "Project HEAD moved since the isolated run started; apply refused.",
            ));
        }
        let patch = journal
            .patch
            .clone()
            .ok_or_else(|| WorkspaceError::conflict("No candidate patch has been generated"))?;
        let evidence = journal.evidence.clone();
        super::evidence::evidence_allows_apply(
            journal.state,
            &patch,
            evidence.as_ref(),
            reviewed_fingerprint,
        )?;
        // Re-enforce proof binding at apply time so a stale or missing report
        // cannot be bypassed through a direct apply call or after restart.
        if let Some(spec) = &journal.verification_spec {
            if journal.verification_fingerprint.as_deref() != Some(patch.fingerprint.as_str())
                || journal.verification_base_commit.as_deref() != Some(patch.base_commit.as_str())
            {
                return Err(WorkspaceError::conflict(
                    "Verification evidence is stale for the current candidate",
                ));
            }
            if let Some(gap) =
                crate::delivery::verification::proof_gap(spec, journal.verification.as_ref())
            {
                return Err(WorkspaceError::conflict(gap.message()));
            }
        }
        if patch.base_commit != journal.base_commit {
            return Err(WorkspaceError::conflict(
                "Candidate patch does not match the recorded base commit",
            ));
        }
        if let Err(error) = self.candidate_unchanged(&journal) {
            return Err(self.invalidate_candidate(&mut journal, error));
        }
        let patch_bytes = patch::read_verified_patch(&patch.patch_path, &patch.patch_sha256)?;
        patch::read_verified_patch(&patch.reverse_patch_path, &patch.reverse_patch_sha256)?;
        if patch::fingerprint_candidate_patch(&journal.base_commit, &patch_bytes)
            != patch.fingerprint
        {
            return Err(WorkspaceError::conflict(
                "Candidate patch data does not match its recorded fingerprint",
            ));
        }

        // Verify every affected path is clean in both the user's index and
        // working tree; never overwrite staged, unstaged or untracked files.
        for file in &patch.files {
            super::validate_relative_path(&file.path)?;
            if git::path_has_staged_changes(&project_canon, &file.path)? {
                return Err(WorkspaceError::conflict(format!(
                    "Staged changes conflict with the candidate patch: {}",
                    file.path
                )));
            }
            if git::path_has_local_changes(&project_canon, &file.path)? {
                return Err(WorkspaceError::conflict(format!(
                    "Local changes conflict with the candidate patch: {}",
                    file.path
                )));
            }
            if file.status == FileStatus::Added
                && fs::symlink_metadata(project_canon.join(&file.path)).is_ok()
            {
                return Err(WorkspaceError::conflict(format!(
                    "An untracked or ignored file already exists at {}",
                    file.path
                )));
            }
        }

        let mut planned_writes = Vec::with_capacity(patch.files.len());
        for file in &patch.files {
            let before_bytes = read_conflict_file_bytes(&project_canon, &file.path)?;
            let before = match &before_bytes {
                Some(bytes) => FileFingerprint::from_bytes(bytes),
                None => FileFingerprint::absent(),
            };
            match file.status {
                FileStatus::Added if before.exists => {
                    return Err(WorkspaceError::conflict(format!(
                        "An untracked or ignored file already exists at {}",
                        file.path
                    )));
                }
                FileStatus::Modified | FileStatus::Deleted if !before.exists => {
                    return Err(WorkspaceError::conflict(format!(
                        "Affected file is missing from the project: {}",
                        file.path
                    )));
                }
                _ => {}
            }
            // Keep the exact reviewed bytes so apply and undo are byte-faithful
            // even when Git line-ending filters (core.autocrlf) are enabled.
            let postimage = match file.status {
                FileStatus::Deleted => {
                    if file.content_fingerprint.exists
                        || !matches!(
                            read_candidate_file_bytes(&journal.execution, &file.path),
                            Ok(None)
                        )
                    {
                        return Err(WorkspaceError::conflict(format!(
                            "Candidate file content changed after review: {}",
                            file.path
                        )));
                    }
                    None
                }
                FileStatus::Added | FileStatus::Modified => {
                    let bytes = match read_candidate_file_bytes(&journal.execution, &file.path) {
                        Ok(Some(bytes)) => bytes,
                        _ => {
                            return Err(WorkspaceError::conflict(format!(
                                "Candidate file content changed after review: {}",
                                file.path
                            )));
                        }
                    };
                    if FileFingerprint::from_bytes(&bytes) != file.content_fingerprint {
                        return Err(WorkspaceError::conflict(format!(
                            "Candidate file content changed after review: {}",
                            file.path
                        )));
                    }
                    Some(bytes)
                }
            };
            if let Some(bytes) = &before_bytes {
                let artifact = self.original_artifact_path(candidate_id, &file.path);
                write_atomic(&artifact, bytes)?;
            }
            planned_writes.push(PlannedWrite {
                applied: AppliedFile {
                    path: file.path.clone(),
                    status: file.status,
                    before,
                    after: file.content_fingerprint.clone(),
                },
                postimage,
            });
        }
        let applied_files: Vec<AppliedFile> = planned_writes
            .iter()
            .map(|planned| planned.applied.clone())
            .collect();

        if let Err(detail) = git::check_patch(&project_canon, &patch.patch_path) {
            return Err(WorkspaceError::conflict(format!(
                "Candidate patch does not apply cleanly: {}",
                bounded_detail(&detail)
            )));
        }
        // Recheck exact bytes after the preflight so concurrent edits never get
        // overwritten by the postimage writes below.
        for planned in &planned_writes {
            let current = read_conflict_fingerprint(&project_canon, &planned.applied.path)?;
            if current != planned.applied.before {
                return Err(WorkspaceError::conflict(format!(
                    "Local changes conflict with the candidate patch: {}",
                    planned.applied.path
                )));
            }
        }

        let started_at_ms = now_ms();
        journal.pending = Some(PendingOperation::Apply {
            started_at_ms,
            candidate_fingerprint: patch.fingerprint.clone(),
            files: applied_files.clone(),
            patch_path: patch.patch_path.clone(),
            patch_sha256: patch.patch_sha256.clone(),
        });
        journal.touch();
        self.journals.save(&journal)?;

        // `git apply --check` above verified the patch matches the working
        // tree; write the exact candidate postimages so Git filters cannot
        // rewrite line endings between review, apply, recovery and undo.
        let result = write_postimages(&project_canon, &planned_writes);
        let snapshot = snapshot_files(&project_canon, &applied_files);
        let file_state = snapshot
            .as_ref()
            .map(|current| classify_snapshot(&applied_files, current))
            .unwrap_or(FileState::Mixed);
        match (result, file_state) {
            (_, FileState::AllAfter) => {
                let final_files = match snapshot {
                    Ok(current) => current,
                    Err(_) => applied_files,
                };
                finalize_applied(
                    &self.journals,
                    &mut journal,
                    &patch,
                    &info.head,
                    final_files,
                    now_ms(),
                )
            }
            (Ok(()), FileState::AllBefore) => {
                journal.pending = None;
                journal.last_error = Some(
                    "Patch application reported success but the affected files did not change."
                        .into(),
                );
                journal.touch();
                self.journals.save(&journal)?;
                Err(WorkspaceError::conflict(
                    "Patch application did not change the affected files",
                ))
            }
            (Err(detail), FileState::AllBefore) => {
                journal.pending = None;
                journal.last_error = Some(format!(
                    "Cannot apply candidate patch: {}",
                    bounded_detail(&detail)
                ));
                journal.touch();
                self.journals.save(&journal)?;
                Err(WorkspaceError::conflict(format!(
                    "Cannot apply candidate patch: {}",
                    bounded_detail(&detail)
                )))
            }
            (result, FileState::Mixed) => {
                let detail = match result {
                    Ok(()) => "Applied files do not match the reviewed candidate.".to_owned(),
                    Err(error) => format!(
                        "Patch application was interrupted or partially written: {}",
                        bounded_detail(&error)
                    ),
                };
                Err(mark_manual_inspection(
                    &self.journals,
                    &mut journal,
                    "apply",
                    detail,
                    applied_files,
                ))
            }
        }
    }

    /// Undo the applied candidate patch after verifying current file content.
    pub(crate) fn undo(
        &self,
        project: &Path,
        candidate_id: Uuid,
        reviewed_fingerprint: &str,
    ) -> Result<UndoOutcome, WorkspaceError> {
        let initial = self.journals.load(candidate_id)?;
        let _guard = self.locks.try_acquire(&initial.project)?;
        let mut journal = self.journals.load(candidate_id)?;
        if journal.pending.is_some() || journal.manual_inspection.is_some() {
            return Err(WorkspaceError::conflict(
                "Recover or inspect the interrupted workspace operation before undoing.",
            ));
        }
        if journal.state == LifecycleState::Reverted {
            return Err(WorkspaceError::conflict(
                "Candidate patch has already been reverted",
            ));
        }
        if journal.state != LifecycleState::Applied {
            return Err(WorkspaceError::conflict(format!(
                "Workspace state is {}; applied is required to undo",
                journal.state.as_str()
            )));
        }
        let applied = journal
            .applied
            .clone()
            .ok_or_else(|| WorkspaceError::conflict("No applied patch record is available"))?;
        if reviewed_fingerprint != applied.candidate_fingerprint {
            return Err(WorkspaceError::conflict(
                "The reviewed fingerprint does not match the applied candidate",
            ));
        }
        let project_canon = fs::canonicalize(project)
            .map(git::strip_verbatim_prefix)
            .map_err(|error| {
                WorkspaceError::not_found(format!(
                    "Project directory is not accessible ({}): {error}",
                    project.display()
                ))
            })?;
        let info = git::discover_repository(&project_canon)?;
        if !git::same_path(&journal.project, &info.root) {
            return Err(WorkspaceError::conflict(
                "Project identity does not match this candidate workspace",
            ));
        }
        if info.head != applied.base_commit {
            return Err(WorkspaceError::conflict(
                "Project HEAD changed after apply; undo refused.",
            ));
        }
        patch::read_verified_patch(&applied.reverse_patch_path, &applied.reverse_patch_sha256)?;

        let mut originals: Vec<Option<Vec<u8>>> = Vec::with_capacity(applied.files.len());
        let mut use_reverse_fallback = false;
        for file in &applied.files {
            super::validate_relative_path(&file.path)?;
            if git::path_has_staged_changes(&project_canon, &file.path)? {
                return Err(WorkspaceError::conflict(format!(
                    "Staged changes conflict with undo: {}",
                    file.path
                )));
            }
            let current = read_conflict_fingerprint(&project_canon, &file.path)?;
            if current != file.after {
                return Err(WorkspaceError::conflict(format!(
                    "File was modified after the patch was applied; undo refused: {}",
                    file.path
                )));
            }
            if file.before.exists {
                let artifact = self.original_artifact_path(candidate_id, &file.path);
                match fs::read(&artifact) {
                    Ok(bytes) => {
                        if FileFingerprint::from_bytes(&bytes) != file.before {
                            return Err(WorkspaceError::conflict(format!(
                                "Undo data does not match the original file: {}",
                                file.path
                            )));
                        }
                        originals.push(Some(bytes));
                    }
                    Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                        // Older journals may not have persisted exact originals;
                        // fall back to the verified reverse patch.
                        use_reverse_fallback = true;
                        originals.push(None);
                    }
                    Err(error) => {
                        return Err(WorkspaceError::conflict(format!(
                            "Undo data is unavailable for {}: {error}",
                            file.path
                        )));
                    }
                }
            } else {
                originals.push(None);
            }
        }
        if let Err(detail) = git::check_patch(&project_canon, &applied.reverse_patch_path) {
            return Err(WorkspaceError::conflict(format!(
                "Undo patch does not apply cleanly: {}",
                bounded_detail(&detail)
            )));
        }

        let started_at_ms = now_ms();
        journal.pending = Some(PendingOperation::Undo {
            started_at_ms,
            candidate_fingerprint: applied.candidate_fingerprint.clone(),
            files: applied.files.clone(),
            patch_path: applied.reverse_patch_path.clone(),
            patch_sha256: applied.reverse_patch_sha256.clone(),
        });
        journal.touch();
        self.journals.save(&journal)?;

        let result = if use_reverse_fallback {
            git::apply_patch(&project_canon, &applied.reverse_patch_path)
        } else {
            restore_originals(&project_canon, &applied.files, &originals)
        };
        let file_state = classify_files(&project_canon, &applied.files);
        match file_state {
            FileState::AllBefore => {
                finalize_reverted(&self.journals, &mut journal, &applied, now_ms())
            }
            FileState::AllAfter => {
                let detail = match result {
                    Ok(()) => {
                        "Undo reported success but the affected files did not change.".to_owned()
                    }
                    Err(error) => {
                        format!("Cannot undo candidate patch: {}", bounded_detail(&error))
                    }
                };
                journal.pending = None;
                journal.last_error = Some(detail.clone());
                journal.touch();
                self.journals.save(&journal)?;
                Err(WorkspaceError::conflict(detail))
            }
            FileState::Mixed => {
                let detail = match result {
                    Ok(()) => "Reversed files do not match the pre-apply state.".to_owned(),
                    Err(error) => format!(
                        "Undo was interrupted or partially written: {}",
                        bounded_detail(&error)
                    ),
                };
                Err(mark_manual_inspection(
                    &self.journals,
                    &mut journal,
                    "undo",
                    detail,
                    applied.files.clone(),
                ))
            }
        }
    }

    /// Discard a finished candidate and remove only its owned worktree.
    pub(crate) fn discard(
        &self,
        project: &Path,
        candidate_id: Uuid,
        _reviewed_fingerprint: &str,
    ) -> Result<DiscardOutcome, WorkspaceError> {
        let initial = self.journals.load(candidate_id)?;
        let _guard = self.locks.try_acquire(&initial.project)?;
        let mut journal = self.journals.load(candidate_id)?;
        if journal.state == LifecycleState::Discarded {
            return Ok(DiscardOutcome {
                candidate_id,
                state: LifecycleState::Discarded,
                removed_worktree: false,
                already_discarded: true,
            });
        }
        if journal.pending.is_some() {
            return Err(WorkspaceError::conflict(
                "Recover the interrupted workspace operation before discarding.",
            ));
        }
        if journal.state.is_busy() {
            return Err(WorkspaceError::conflict(
                "Cannot discard a workspace while a task is running.",
            ));
        }
        if journal.state == LifecycleState::Applied {
            return Err(WorkspaceError::conflict(
                "Undo the applied patch before discarding the candidate.",
            ));
        }
        if !journal.state.can_discard() {
            return Err(WorkspaceError::conflict(format!(
                "Workspace state is {}; discard is not available",
                journal.state.as_str()
            )));
        }
        let project_canon = fs::canonicalize(project)
            .map(git::strip_verbatim_prefix)
            .map_err(|error| {
                WorkspaceError::not_found(format!(
                    "Project directory is not accessible ({}): {error}",
                    project.display()
                ))
            })?;
        let info = git::discover_repository(&project_canon)?;
        if !git::same_path(&journal.project, &info.root) {
            return Err(WorkspaceError::conflict(
                "Project identity does not match this candidate workspace",
            ));
        }

        let expected = self.execution_dir_for(candidate_id);
        if !git::same_path(&journal.execution, &expected)
            || !path_within(&journal.execution, &self.worktrees)
        {
            return Err(WorkspaceError::unsupported(
                "Workspace directory is not owned by this candidate; refusing to remove it.",
            ));
        }
        let registered = git::worktree_registered(&info.root, &journal.execution)?;
        let exists = fs::symlink_metadata(&journal.execution).is_ok();
        let removed_worktree = if registered {
            git::remove_worktree(&info.root, &journal.execution)?;
            if fs::symlink_metadata(&journal.execution).is_ok() {
                return Err(WorkspaceError::conflict(
                    "The isolated workspace directory could not be removed completely.",
                ));
            }
            true
        } else if exists {
            return Err(WorkspaceError::conflict(
                "Isolated workspace directory is not registered to this repository; refusing to remove it.",
            ));
        } else {
            false
        };

        journal.state = journal.state.transition_to(LifecycleState::Discarded)?;
        journal.last_error = None;
        journal.touch();
        self.journals.save(&journal)?;
        // Recovery data is only needed while undo is available. Discard cannot
        // run in the applied state, so artifacts can be cleaned up unless a
        // manual inspection record must be kept for audit.
        if journal.manual_inspection.is_none() && journal.applied.is_none() {
            let artifact_dir = self.artifact_dir_for(candidate_id);
            if path_within(&artifact_dir, &self.artifacts) {
                let _ = fs::remove_dir_all(artifact_dir);
            }
        }
        Ok(DiscardOutcome {
            candidate_id,
            state: LifecycleState::Discarded,
            removed_worktree,
            already_discarded: false,
        })
    }

    /// Whether a parent candidate can be resumed for a repair handoff.
    pub(crate) fn resumable(
        &self,
        project: &Path,
        candidate_id: Uuid,
    ) -> Result<bool, WorkspaceError> {
        let journal = match self.journals.try_load(candidate_id)? {
            Some(journal) => journal,
            None => return Ok(false),
        };
        if !git::same_path(&normalize_future_path(project), &journal.project) {
            return Ok(false);
        }
        Ok(journal.state == LifecycleState::NeedsRepair
            && journal.pending.is_none()
            && journal.manual_inspection.is_none()
            && journal.execution.is_dir()
            && git::worktree_registered(&journal.project, &journal.execution).unwrap_or(false)
            && self.candidate_unchanged(&journal).is_ok())
    }

    /// Whether a failed candidate in `needs_repair` still matches its recorded
    /// patch content and worktree registration.
    pub(crate) fn candidate_matches(&self, candidate_id: Uuid) -> Result<bool, WorkspaceError> {
        let journal = match self.journals.try_load(candidate_id)? {
            Some(journal) => journal,
            None => return Ok(false),
        };
        if journal.state != LifecycleState::NeedsRepair
            || journal.pending.is_some()
            || journal.manual_inspection.is_some()
            || !journal.execution.is_dir()
            || !git::worktree_registered(&journal.project, &journal.execution).unwrap_or(false)
        {
            return Ok(false);
        }
        Ok(self.candidate_unchanged(&journal).is_ok())
    }

    /// Reconcile journals after a crash or restart.
    pub(crate) fn recover(&self) -> Result<Vec<RecoveryReport>, WorkspaceError> {
        let journals = self.journals.list()?;
        let mut reports = Vec::new();
        for journal in journals {
            let candidate_id = journal.candidate_id;
            let project = journal.project.clone();
            let guard = match self.locks.try_acquire(&project) {
                Ok(guard) => guard,
                Err(_) => {
                    reports.push(RecoveryReport {
                        candidate_id,
                        project,
                        state: journal.state,
                        outcome: RecoveryOutcome::NoAction,
                        message: "Project is busy; recovery deferred.".into(),
                        manual_inspection_required: journal.manual_inspection.is_some(),
                    });
                    continue;
                }
            };
            let mut journal = self.journals.load(candidate_id)?;
            let report = self.recover_one(&mut journal)?;
            drop(guard);
            reports.push(report);
        }
        Ok(reports)
    }

    fn recover_one(
        &self,
        journal: &mut WorkspaceJournal,
    ) -> Result<RecoveryReport, WorkspaceError> {
        if journal.state == LifecycleState::Discarded {
            return Ok(report_for(
                journal,
                RecoveryOutcome::NoAction,
                "Candidate was already discarded.",
            ));
        }
        if let Some(pending) = journal.pending.clone() {
            let project = journal.project.clone();
            let files = pending.files().to_vec();
            let state = classify_files(&project, &files);
            let now = now_ms();
            match pending {
                PendingOperation::Apply {
                    candidate_fingerprint,
                    files,
                    patch_path,
                    patch_sha256,
                    ..
                } => match state {
                    FileState::AllAfter => {
                        let Some(patch) = journal.patch.clone() else {
                            return Ok(mark_recovery_manual(
                                self,
                                journal,
                                "apply",
                                "Recovery data for the completed apply is missing.",
                                files,
                            ));
                        };
                        if patch::read_verified_patch(
                            &patch.reverse_patch_path,
                            &patch.reverse_patch_sha256,
                        )
                        .is_err()
                        {
                            return Ok(mark_recovery_manual(
                                self,
                                journal,
                                "apply",
                                "Recovery data for the completed apply is unavailable.",
                                files,
                            ));
                        }
                        if journal.state != LifecycleState::ReviewReady {
                            return Ok(mark_recovery_manual(
                                self,
                                journal,
                                "apply",
                                "Journal state did not match the interrupted apply.",
                                files,
                            ));
                        }
                        // Persist the fingerprints actually on disk after apply
                        // so later undo checks compare exact bytes.
                        let files = match snapshot_files(&project, &files) {
                            Ok(current) => current,
                            Err(_) => files,
                        };
                        let applied = AppliedRecord {
                            candidate_fingerprint,
                            base_commit: journal.base_commit.clone(),
                            head: journal.base_commit.clone(),
                            applied_at_ms: now,
                            reverted_at_ms: None,
                            patch_path,
                            patch_sha256,
                            reverse_patch_path: patch.reverse_patch_path.clone(),
                            reverse_patch_sha256: patch.reverse_patch_sha256.clone(),
                            files,
                        };
                        journal.applied = Some(applied);
                        journal.pending = None;
                        journal.state = journal.state.transition_to(LifecycleState::Applied)?;
                        journal.last_error = None;
                        journal.touch();
                        self.journals.save(journal)?;
                        Ok(report_for(
                            journal,
                            RecoveryOutcome::ApplyCompleted,
                            "Interrupted apply had finished; the patch is recorded as applied.",
                        ))
                    }
                    FileState::AllBefore => {
                        journal.pending = None;
                        journal.touch();
                        self.journals.save(journal)?;
                        Ok(report_for(
                            journal,
                            RecoveryOutcome::ApplyNotStarted,
                            "Interrupted apply did not modify any files; candidate remains ready for review.",
                        ))
                    }
                    FileState::Mixed => Ok(mark_recovery_manual(
                        self,
                        journal,
                        "apply",
                        "Interrupted apply left affected files in a mixed state. Inspect them manually before continuing.",
                        files,
                    )),
                },
                PendingOperation::Undo { files, .. } => match state {
                    FileState::AllBefore => {
                        if journal.state != LifecycleState::Applied {
                            return Ok(mark_recovery_manual(
                                self,
                                journal,
                                "undo",
                                "Journal state did not match the interrupted undo.",
                                files,
                            ));
                        }
                        if let Some(applied) = journal.applied.as_mut() {
                            applied.reverted_at_ms = Some(now);
                        }
                        journal.pending = None;
                        journal.state = journal.state.transition_to(LifecycleState::Reverted)?;
                        journal.last_error = None;
                        journal.touch();
                        self.journals.save(journal)?;
                        Ok(report_for(
                            journal,
                            RecoveryOutcome::UndoCompleted,
                            "Interrupted undo had finished; the patch is recorded as reverted.",
                        ))
                    }
                    FileState::AllAfter => {
                        journal.pending = None;
                        journal.last_error = Some(
                            "Interrupted undo did not modify any files; the patch remains applied."
                                .into(),
                        );
                        journal.touch();
                        self.journals.save(journal)?;
                        Ok(report_for(
                            journal,
                            RecoveryOutcome::UndoNotStarted,
                            "Interrupted undo did not modify any files; the patch remains applied.",
                        ))
                    }
                    FileState::Mixed => Ok(mark_recovery_manual(
                        self,
                        journal,
                        "undo",
                        "Interrupted undo left affected files in a mixed state. Inspect them manually before continuing.",
                        files,
                    )),
                },
            }
        } else {
            match journal.state {
                LifecycleState::Preparing => self.recover_interrupted_create(journal),
                LifecycleState::Running => {
                    journal.state = journal.state.transition_to(LifecycleState::Blocked)?;
                    journal.evidence = None;
                    journal.last_error = Some(
                        "The run was interrupted before completion. Inspect the candidate workspace or start a new run."
                            .into(),
                    );
                    journal.touch();
                    self.journals.save(journal)?;
                    Ok(report_for(
                        journal,
                        RecoveryOutcome::InterruptedRun,
                        "Interrupted run marked blocked.",
                    ))
                }
                _ => Ok(report_for(
                    journal,
                    RecoveryOutcome::NoAction,
                    "Workspace journal is stable.",
                )),
            }
        }
    }

    fn recover_interrupted_create(
        &self,
        journal: &mut WorkspaceJournal,
    ) -> Result<RecoveryReport, WorkspaceError> {
        let candidate_id = journal.candidate_id;
        let expected = self.execution_dir_for(candidate_id);
        let owned = git::same_path(&journal.execution, &expected)
            && path_within(&journal.execution, &self.worktrees);
        if !owned {
            journal.state = journal.state.transition_to(LifecycleState::Blocked)?;
            journal.last_error = Some(
                "Interrupted workspace creation was not owned by this candidate; inspect manually."
                    .into(),
            );
            journal.manual_inspection = Some(ManualInspection {
                operation: "create".into(),
                detected_at_ms: now_ms(),
                detail: journal.last_error.clone().unwrap_or_default(),
                files: Vec::new(),
            });
            journal.touch();
            self.journals.save(journal)?;
            return Ok(RecoveryReport {
                candidate_id,
                project: journal.project.clone(),
                state: journal.state,
                outcome: RecoveryOutcome::InterruptedCreateUnverified,
                message: journal.last_error.clone().unwrap_or_default(),
                manual_inspection_required: true,
            });
        }
        let project = fs::canonicalize(&journal.project)
            .map(git::strip_verbatim_prefix)
            .ok();
        let registered = project
            .as_ref()
            .map(|project| git::worktree_registered(project, &journal.execution))
            .transpose()?
            .unwrap_or(false);
        let exists = fs::symlink_metadata(&journal.execution).is_ok();
        if registered {
            let project = project.expect("registered worktree has an existing project");
            match git::remove_worktree(&project, &journal.execution) {
                Ok(true) => {
                    journal.state = journal.state.transition_to(LifecycleState::Blocked)?;
                    journal.last_error = Some(
                        "Workspace creation was interrupted; the partial worktree was removed."
                            .into(),
                    );
                    journal.touch();
                    self.journals.save(journal)?;
                    Ok(report_for(
                        journal,
                        RecoveryOutcome::InterruptedCreateCleaned,
                        "Interrupted workspace creation was cleaned up.",
                    ))
                }
                Ok(false) => Ok(mark_recovery_manual(
                    self,
                    journal,
                    "create",
                    "Interrupted workspace creation could not be verified for cleanup.",
                    Vec::new(),
                )),
                Err(error) => Ok(mark_recovery_manual(
                    self,
                    journal,
                    "create",
                    &format!("Cannot remove interrupted worktree: {error}"),
                    Vec::new(),
                )),
            }
        } else if exists {
            Ok(mark_recovery_manual(
                self,
                journal,
                "create",
                &format!(
                    "Interrupted workspace creation left an unregistered directory at {}. Inspect it manually.",
                    journal.execution.display()
                ),
                Vec::new(),
            ))
        } else {
            journal.state = journal.state.transition_to(LifecycleState::Blocked)?;
            journal.last_error =
                Some("Workspace creation was interrupted before the worktree was created.".into());
            journal.touch();
            self.journals.save(journal)?;
            Ok(report_for(
                journal,
                RecoveryOutcome::InterruptedCreateCleaned,
                "Interrupted workspace creation left no worktree.",
            ))
        }
    }
}

/// Result of claiming a recheck request under the project lock.
pub(crate) enum RecheckClaim {
    /// The same idempotency key already completed; return this stored view.
    Cached(WorkspaceChanges),
    /// The candidate is eligible for an explicit verification re-run.
    Ready {
        candidate_id: Uuid,
        execution: PathBuf,
        base_commit: String,
        suite: Suite,
        spec: VerificationSpec,
        fingerprint: String,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum FileState {
    AllBefore,
    AllAfter,
    Mixed,
}

struct PlannedWrite {
    applied: AppliedFile,
    postimage: Option<Vec<u8>>,
}

fn classify_files(project: &Path, files: &[AppliedFile]) -> FileState {
    match snapshot_files(project, files) {
        Ok(current) => classify_snapshot(files, &current),
        Err(_) => FileState::Mixed,
    }
}

fn snapshot_files(
    project: &Path,
    files: &[AppliedFile],
) -> Result<Vec<AppliedFile>, WorkspaceError> {
    files
        .iter()
        .map(|file| -> Result<AppliedFile, WorkspaceError> {
            Ok(AppliedFile {
                path: file.path.clone(),
                status: file.status,
                before: file.before.clone(),
                after: FileFingerprint::read(project, &file.path)?,
            })
        })
        .collect()
}

fn classify_snapshot(expected: &[AppliedFile], current: &[AppliedFile]) -> FileState {
    if expected.is_empty() || expected.len() != current.len() {
        return FileState::Mixed;
    }
    let mut all_before = true;
    let mut all_after = true;
    for (expected, current) in expected.iter().zip(current) {
        let matches_before = current.after == expected.before;
        let matches_after = current.after == expected.after;
        if !matches_before && !matches_after {
            return FileState::Mixed;
        }
        all_before &= matches_before;
        all_after &= matches_after;
    }
    if all_after {
        FileState::AllAfter
    } else if all_before {
        FileState::AllBefore
    } else {
        FileState::Mixed
    }
}

fn read_conflict_fingerprint(root: &Path, path: &str) -> Result<FileFingerprint, WorkspaceError> {
    FileFingerprint::read(root, path).map_err(|error| match error {
        WorkspaceError::Unsupported(message) => {
            WorkspaceError::conflict(format!("Affected path conflict: {message}"))
        }
        other => other,
    })
}

/// Read a regular file without following links, returning `None` when absent.
fn read_conflict_file_bytes(root: &Path, path: &str) -> Result<Option<Vec<u8>>, WorkspaceError> {
    validate_relative_path(path)?;
    let target = root.join(path);
    let meta = match fs::symlink_metadata(&target) {
        Ok(meta) => meta,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => {
            return Err(WorkspaceError::Internal(anyhow::anyhow!(
                "Cannot inspect {}: {error}",
                target.display()
            )));
        }
    };
    if is_link_metadata(&meta) {
        return Err(WorkspaceError::conflict(format!(
            "Affected path conflict: Unsupported link at {path}"
        )));
    }
    if !meta.is_file() {
        return Err(WorkspaceError::conflict(format!(
            "Affected path conflict: Unsupported non-file path at {path}"
        )));
    }
    let bytes = fs::read(&target).map_err(|error| {
        WorkspaceError::Internal(anyhow::anyhow!("Cannot read {}: {error}", target.display()))
    })?;
    Ok(Some(bytes))
}

/// Read candidate content and normalize every error to a stale-review conflict.
fn read_candidate_file_bytes(root: &Path, path: &str) -> Result<Option<Vec<u8>>, WorkspaceError> {
    read_conflict_file_bytes(root, path).map_err(|_| {
        WorkspaceError::conflict(format!(
            "Candidate file content changed after review: {path}"
        ))
    })
}

/// Write exact bytes to a project path while preserving existing file permissions.
fn write_exact_file(root: &Path, relative: &str, bytes: &[u8]) -> Result<(), String> {
    validate_relative_path(relative).map_err(|error| error.to_string())?;
    let target = root.join(relative);
    let previous_permissions = fs::symlink_metadata(&target)
        .ok()
        .filter(|meta| meta.is_file())
        .map(|meta| meta.permissions());
    write_atomic(&target, bytes).map_err(|error| error.to_string())?;
    if let Some(permissions) = previous_permissions {
        fs::set_permissions(&target, permissions).map_err(|error| error.to_string())?;
    }
    Ok(())
}

/// Apply exact postimages without letting Git line-ending filters rewrite bytes.
fn write_postimages(root: &Path, planned: &[PlannedWrite]) -> Result<(), String> {
    for entry in planned {
        match entry.applied.status {
            FileStatus::Added | FileStatus::Modified => {
                let Some(bytes) = entry.postimage.as_deref() else {
                    return Err(format!(
                        "Missing candidate content for {}",
                        entry.applied.path
                    ));
                };
                write_exact_file(root, &entry.applied.path, bytes)?;
            }
            FileStatus::Deleted => {
                let target = root.join(&entry.applied.path);
                match fs::remove_file(&target) {
                    Ok(()) => {}
                    Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
                    Err(error) => return Err(error.to_string()),
                }
            }
        }
    }
    Ok(())
}

/// Restore byte-exact pre-apply content and remove files that were added.
fn restore_originals(
    root: &Path,
    files: &[AppliedFile],
    originals: &[Option<Vec<u8>>],
) -> Result<(), String> {
    if files.len() != originals.len() {
        return Err("Undo data is incomplete.".to_owned());
    }
    for (file, original) in files.iter().zip(originals) {
        if file.before.exists {
            let Some(bytes) = original.as_deref() else {
                return Err(format!("Undo data is unavailable for {}", file.path));
            };
            write_exact_file(root, &file.path, bytes)?;
        } else {
            let target = root.join(&file.path);
            match fs::remove_file(&target) {
                Ok(()) => {}
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
                Err(error) => return Err(error.to_string()),
            }
        }
    }
    Ok(())
}

fn finalize_applied(
    journals: &JournalStore,
    journal: &mut WorkspaceJournal,
    patch: &PatchRecord,
    head: &str,
    files: Vec<AppliedFile>,
    applied_at_ms: u64,
) -> Result<ApplyOutcome, WorkspaceError> {
    let record = AppliedRecord {
        candidate_fingerprint: patch.fingerprint.clone(),
        base_commit: journal.base_commit.clone(),
        head: head.to_owned(),
        applied_at_ms,
        reverted_at_ms: None,
        patch_path: patch.patch_path.clone(),
        patch_sha256: patch.patch_sha256.clone(),
        reverse_patch_path: patch.reverse_patch_path.clone(),
        reverse_patch_sha256: patch.reverse_patch_sha256.clone(),
        files: files.clone(),
    };
    journal.applied = Some(record);
    journal.pending = None;
    journal.state = journal.state.transition_to(LifecycleState::Applied)?;
    journal.last_error = None;
    journal.touch();
    journals.save(journal)?;
    Ok(ApplyOutcome {
        candidate_id: journal.candidate_id,
        state: journal.state,
        fingerprint: patch.fingerprint.clone(),
        applied_at_ms,
        files,
    })
}

fn finalize_reverted(
    journals: &JournalStore,
    journal: &mut WorkspaceJournal,
    applied: &AppliedRecord,
    reverted_at_ms: u64,
) -> Result<UndoOutcome, WorkspaceError> {
    if let Some(record) = journal.applied.as_mut() {
        record.reverted_at_ms = Some(reverted_at_ms);
    }
    journal.pending = None;
    journal.state = journal.state.transition_to(LifecycleState::Reverted)?;
    journal.last_error = None;
    journal.touch();
    journals.save(journal)?;
    Ok(UndoOutcome {
        candidate_id: journal.candidate_id,
        state: journal.state,
        reverted_at_ms,
        files: applied.files.clone(),
    })
}

fn mark_manual_inspection(
    journals: &JournalStore,
    journal: &mut WorkspaceJournal,
    operation: &str,
    detail: String,
    files: Vec<AppliedFile>,
) -> WorkspaceError {
    journal.pending = None;
    journal.evidence = None;
    journal.manual_inspection = Some(ManualInspection {
        operation: operation.to_owned(),
        detected_at_ms: now_ms(),
        detail: detail.clone(),
        files,
    });
    journal.state = journal
        .state
        .transition_to(LifecycleState::Blocked)
        .unwrap_or(LifecycleState::Blocked);
    journal.last_error = Some(detail.clone());
    journal.touch();
    if let Err(error) = journals.save(journal) {
        return error;
    }
    WorkspaceError::conflict(format!(
        "{} needs manual inspection: {detail}",
        if operation == "undo" { "Undo" } else { "Apply" }
    ))
}

fn mark_recovery_manual(
    engine: &Engine,
    journal: &mut WorkspaceJournal,
    operation: &str,
    detail: &str,
    files: Vec<AppliedFile>,
) -> RecoveryReport {
    let _ = mark_manual_inspection(
        &engine.journals,
        journal,
        operation,
        detail.to_owned(),
        files,
    );
    RecoveryReport {
        candidate_id: journal.candidate_id,
        project: journal.project.clone(),
        state: journal.state,
        outcome: RecoveryOutcome::ManualInspection,
        message: detail.to_owned(),
        manual_inspection_required: true,
    }
}

fn report_for(
    journal: &WorkspaceJournal,
    outcome: RecoveryOutcome,
    message: &str,
) -> RecoveryReport {
    RecoveryReport {
        candidate_id: journal.candidate_id,
        project: journal.project.clone(),
        state: journal.state,
        outcome,
        message: message.to_owned(),
        manual_inspection_required: journal.manual_inspection.is_some(),
    }
}

fn isolation_kind(error: &WorkspaceError) -> IsolationErrorKind {
    match error {
        WorkspaceError::Isolation(error) => error.kind,
        WorkspaceError::Unsupported(_) => IsolationErrorKind::Unsupported,
        _ => IsolationErrorKind::Other,
    }
}

fn bounded_detail(detail: &str) -> String {
    let trimmed = detail.trim();
    let mut text: String = trimmed.chars().take(600).collect();
    if trimmed.chars().count() > 600 {
        text.push_str("...");
    }
    text
}

/// Normalize a path that may not exist yet by canonicalizing its nearest
/// existing ancestor and appending the remaining components.
pub(crate) fn normalize_future_path(path: &Path) -> PathBuf {
    if let Ok(canonical) = fs::canonicalize(path) {
        return git::strip_verbatim_prefix(canonical);
    }
    let mut current = if path.is_absolute() {
        path.to_path_buf()
    } else {
        std::env::current_dir()
            .map(|cwd| cwd.join(path))
            .unwrap_or_else(|_| path.to_path_buf())
    };
    let mut suffix = Vec::new();
    loop {
        if let Ok(canonical) = fs::canonicalize(&current) {
            let mut out = git::strip_verbatim_prefix(canonical);
            for part in suffix.iter().rev() {
                out.push(part);
            }
            return out;
        }
        let Some(name) = current.file_name().map(|name| name.to_os_string()) else {
            return git::strip_verbatim_prefix(path.to_path_buf());
        };
        suffix.push(name);
        let Some(parent) = current.parent() else {
            return git::strip_verbatim_prefix(path.to_path_buf());
        };
        current = parent.to_path_buf();
    }
}

/// True when `candidate` equals or is inside `parent`.
pub(crate) fn path_within(candidate: &Path, parent: &Path) -> bool {
    let candidate = normalize_future_path(candidate);
    let parent = normalize_future_path(parent);
    #[cfg(windows)]
    {
        let candidate = PathBuf::from(candidate.to_string_lossy().to_ascii_lowercase());
        let parent = PathBuf::from(parent.to_string_lossy().to_ascii_lowercase());
        candidate == parent || candidate.starts_with(&parent)
    }
    #[cfg(not(windows))]
    {
        candidate == parent || candidate.starts_with(&parent)
    }
}

fn lock_key(project: &Path) -> PathBuf {
    let path = normalize_future_path(project);
    #[cfg(windows)]
    {
        PathBuf::from(path.to_string_lossy().to_ascii_lowercase())
    }
    #[cfg(not(windows))]
    {
        path
    }
}

#[derive(Default)]
struct ProjectLocks {
    held: Mutex<HashSet<PathBuf>>,
}

struct ProjectLockGuard<'a> {
    locks: &'a ProjectLocks,
    key: PathBuf,
}

impl Drop for ProjectLockGuard<'_> {
    fn drop(&mut self) {
        let mut held = self
            .locks
            .held
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        held.remove(&self.key);
    }
}

impl ProjectLocks {
    fn try_acquire<'a>(&'a self, project: &Path) -> Result<ProjectLockGuard<'a>, WorkspaceError> {
        let key = lock_key(project);
        let mut held = self.held.lock().unwrap_or_else(|error| error.into_inner());
        if held.contains(&key) {
            return Err(WorkspaceError::conflict(
                "Another workspace operation is already running for this project.",
            ));
        }
        held.insert(key.clone());
        Ok(ProjectLockGuard { locks: self, key })
    }
}

#[cfg(test)]
mod tests;

// Keep the run workspace helper close to the engine for callers that prefer
// the plain identity value.
impl From<&WorkspaceJournal> for RunWorkspace {
    fn from(journal: &WorkspaceJournal) -> Self {
        journal.run_workspace()
    }
}
