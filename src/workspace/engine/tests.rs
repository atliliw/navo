use super::*;
use crate::workspace::evidence::AcceptanceEvidence;
use crate::workspace::journal::AppliedFile;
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
    init_repo_with_autocrlf(dir, false)
}

fn init_repo_with_autocrlf(dir: &Path, autocrlf: bool) -> String {
    git(dir, &["init", "-q", "-b", "main"]);
    git(dir, &["config", "user.name", "Test"]);
    git(dir, &["config", "user.email", "test@example.com"]);
    git(dir, &["config", "commit.gpgsign", "false"]);
    let autocrlf = if autocrlf { "true" } else { "false" };
    git(dir, &["config", "core.autocrlf", autocrlf]);
    fs::write(dir.join("shipping.cjs"), ORIGINAL).unwrap();
    fs::write(dir.join("shipping.test.cjs"), TEST_FILE).unwrap();
    fs::write(dir.join("other.cjs"), "exports.other = 1;\n").unwrap();
    fs::write(dir.join("staged.txt"), "base staged\n").unwrap();
    fs::write(dir.join("unstaged.txt"), "base unstaged\n").unwrap();
    git(dir, &["add", "-A"]);
    git(dir, &["commit", "-q", "-m", "initial"]);
    git(dir, &["rev-parse", "HEAD"])
}

fn add_user_changes(repo: &Path) {
    fs::write(repo.join("staged.txt"), "user staged\n").unwrap();
    git(repo, &["add", "staged.txt"]);
    fs::write(repo.join("unstaged.txt"), "user unstaged\n").unwrap();
    fs::write(repo.join("untracked.txt"), "user untracked\n").unwrap();
}

fn create_request(project: &Path, session_id: &str) -> CreateRequest {
    CreateRequest {
        session_id: session_id.to_owned(),
        project: project.to_path_buf(),
        suite: Suite::Node,
        parent_session_id: None,
        resume_candidate: false,
    }
}

fn passing() -> AcceptanceInput {
    AcceptanceInput {
        current_tests_passed: true,
        original_tests_passed: Some(true),
        original_replay_required: false,
        original_test_digest: Some("digest".into()),
    }
}

#[test]
fn create_generate_accept_apply_and_undo_preserve_user_work() {
    let repo = tempfile::tempdir().unwrap();
    let head = init_repo(repo.path());
    add_user_changes(repo.path());
    let data = tempfile::tempdir().unwrap();
    let engine = Engine::new(data.path());

    let created = engine
        .create(create_request(repo.path(), "session-1"))
        .unwrap();
    assert_eq!(created.state, LifecycleState::Running);
    assert_eq!(created.workspace.base_commit, head);
    let candidate_id = created.workspace.candidate_id;
    let execution = created.workspace.execution.clone();
    assert_ne!(execution, repo.path());
    assert!(execution.starts_with(normalize_future_path(data.path())));
    assert_eq!(git(&execution, &["rev-parse", "HEAD"]), head);
    assert_eq!(
        fs::read_to_string(repo.path().join("shipping.cjs")).unwrap(),
        ORIGINAL
    );
    assert_eq!(
        fs::read_to_string(execution.join("staged.txt")).unwrap(),
        "base staged\n"
    );
    assert!(!execution.join("untracked.txt").exists());

    fs::write(execution.join("shipping.cjs"), FIXED).unwrap();
    let generated = engine
        .generate_candidate(candidate_id, Suite::Node)
        .unwrap();
    assert_eq!(generated.status, "review_ready");
    assert_eq!(generated.files.len(), 1);
    assert_eq!(generated.files[0].path, "shipping.cjs");
    assert!(!generated.files[0].test);
    assert!(generated.diff.contains("shipping.cjs"));
    assert!(!generated.can_apply);

    let accepted = engine.record_acceptance(candidate_id, passing()).unwrap();
    assert_eq!(accepted.status, "review_ready");
    assert!(accepted.blocked_reasons.is_empty());
    assert!(accepted.can_apply);
    let fingerprint = accepted.fingerprint.clone();
    assert!(!fingerprint.is_empty());

    let stale = engine
        .apply(repo.path(), candidate_id, "not-the-fingerprint")
        .unwrap_err();
    assert!(matches!(stale, WorkspaceError::Conflict(_)), "{stale}");
    assert_eq!(
        fs::read_to_string(repo.path().join("shipping.cjs")).unwrap(),
        ORIGINAL
    );

    let applied = engine
        .apply(repo.path(), candidate_id, &fingerprint)
        .unwrap();
    assert_eq!(applied.state, LifecycleState::Applied);
    assert_eq!(applied.fingerprint, fingerprint);
    assert_eq!(
        fs::read_to_string(repo.path().join("shipping.cjs")).unwrap(),
        FIXED
    );
    assert_eq!(
        git(repo.path(), &["diff", "--cached", "--name-only"]),
        "staged.txt"
    );
    assert_eq!(
        fs::read_to_string(repo.path().join("unstaged.txt")).unwrap(),
        "user unstaged\n"
    );
    assert_eq!(
        fs::read_to_string(repo.path().join("untracked.txt")).unwrap(),
        "user untracked\n"
    );

    let repeated = engine
        .apply(repo.path(), candidate_id, &fingerprint)
        .unwrap_err();
    assert!(matches!(repeated, WorkspaceError::Conflict(_)));

    assert!(engine
        .undo(repo.path(), candidate_id, "wrong-fingerprint")
        .is_err());
    assert_eq!(
        fs::read_to_string(repo.path().join("shipping.cjs")).unwrap(),
        FIXED
    );
    let undone = engine
        .undo(repo.path(), candidate_id, &fingerprint)
        .unwrap();
    assert_eq!(undone.state, LifecycleState::Reverted);
    assert_eq!(
        fs::read_to_string(repo.path().join("shipping.cjs")).unwrap(),
        ORIGINAL
    );
    assert_eq!(
        git(repo.path(), &["diff", "--cached", "--name-only"]),
        "staged.txt"
    );
    assert_eq!(
        git(repo.path(), &["status", "--porcelain"]).lines().count(),
        3
    );
    let changes = engine.changes(candidate_id).unwrap();
    assert_eq!(changes.status, "reverted");
    assert!(!changes.can_apply);
    assert!(!changes.can_undo);
}

#[test]
fn candidate_changes_invalidate_acceptance_and_conflicts_refuse_apply() {
    let repo = tempfile::tempdir().unwrap();
    init_repo(repo.path());
    let data = tempfile::tempdir().unwrap();
    let engine = Engine::new(data.path());

    let created = engine.create(create_request(repo.path(), "s")).unwrap();
    let id = created.workspace.candidate_id;
    fs::write(created.workspace.execution.join("shipping.cjs"), FIXED).unwrap();
    engine.generate_candidate(id, Suite::Node).unwrap();
    let accepted = engine.record_acceptance(id, passing()).unwrap();
    fs::write(
        created.workspace.execution.join("shipping.cjs"),
        "exports.fee = () => 0;\n",
    )
    .unwrap();
    let err = engine
        .apply(repo.path(), id, &accepted.fingerprint)
        .unwrap_err();
    assert!(matches!(err, WorkspaceError::Conflict(_)), "{err}");
    let journal = engine.journals().load(id).unwrap();
    assert_eq!(journal.state, LifecycleState::NeedsRepair);
    assert!(journal.evidence.is_none());
    assert_eq!(
        fs::read_to_string(repo.path().join("shipping.cjs")).unwrap(),
        ORIGINAL
    );

    // A fresh candidate with an untracked target conflict is refused.
    let created = engine.create(create_request(repo.path(), "s2")).unwrap();
    let id = created.workspace.candidate_id;
    fs::write(created.workspace.execution.join("new.js"), "new\n").unwrap();
    engine.generate_candidate(id, Suite::Node).unwrap();
    let accepted = engine.record_acceptance(id, passing()).unwrap();
    fs::write(repo.path().join("new.js"), "local\n").unwrap();
    let err = engine
        .apply(repo.path(), id, &accepted.fingerprint)
        .unwrap_err();
    assert!(matches!(err, WorkspaceError::Conflict(_)), "{err}");
    assert_eq!(
        fs::read_to_string(repo.path().join("new.js")).unwrap(),
        "local\n"
    );

    // A staged conflict on a tracked target is refused.
    fs::remove_file(repo.path().join("new.js")).unwrap();
    let created = engine.create(create_request(repo.path(), "s3")).unwrap();
    let id = created.workspace.candidate_id;
    fs::write(created.workspace.execution.join("shipping.cjs"), FIXED).unwrap();
    engine.generate_candidate(id, Suite::Node).unwrap();
    let accepted = engine.record_acceptance(id, passing()).unwrap();
    fs::write(repo.path().join("shipping.cjs"), "staged change\n").unwrap();
    git(repo.path(), &["add", "shipping.cjs"]);
    let err = engine
        .apply(repo.path(), id, &accepted.fingerprint)
        .unwrap_err();
    assert!(matches!(err, WorkspaceError::Conflict(_)), "{err}");
    assert_eq!(
        fs::read_to_string(repo.path().join("shipping.cjs")).unwrap(),
        "staged change\n"
    );
}

#[test]
fn undo_refuses_to_overwrite_later_edits() {
    let repo = tempfile::tempdir().unwrap();
    init_repo(repo.path());
    let data = tempfile::tempdir().unwrap();
    let engine = Engine::new(data.path());
    let created = engine.create(create_request(repo.path(), "s")).unwrap();
    let id = created.workspace.candidate_id;
    fs::write(created.workspace.execution.join("shipping.cjs"), FIXED).unwrap();
    engine.generate_candidate(id, Suite::Node).unwrap();
    let accepted = engine.record_acceptance(id, passing()).unwrap();
    engine
        .apply(repo.path(), id, &accepted.fingerprint)
        .unwrap();
    fs::write(repo.path().join("shipping.cjs"), "later edit\n").unwrap();
    let err = engine
        .undo(repo.path(), id, &accepted.fingerprint)
        .unwrap_err();
    assert!(matches!(err, WorkspaceError::Conflict(_)), "{err}");
    assert_eq!(
        fs::read_to_string(repo.path().join("shipping.cjs")).unwrap(),
        "later edit\n"
    );
    let journal = engine.journals().load(id).unwrap();
    assert_eq!(journal.state, LifecycleState::Applied);
}

#[test]
fn discard_is_idempotent_and_checks_ownership_and_state() {
    let repo = tempfile::tempdir().unwrap();
    init_repo(repo.path());
    let data = tempfile::tempdir().unwrap();
    let engine = Engine::new(data.path());

    let running = engine.create(create_request(repo.path(), "run")).unwrap();
    let err = engine
        .discard(repo.path(), running.workspace.candidate_id, "")
        .unwrap_err();
    assert!(matches!(err, WorkspaceError::Conflict(_)), "{err}");
    assert!(running.workspace.execution.is_dir());

    let created = engine
        .create(create_request(repo.path(), "review"))
        .unwrap();
    let id = created.workspace.candidate_id;
    let execution = created.workspace.execution.clone();
    fs::write(execution.join("shipping.cjs"), FIXED).unwrap();
    engine.generate_candidate(id, Suite::Node).unwrap();
    let accepted = engine.record_acceptance(id, passing()).unwrap();
    let first = engine
        .discard(repo.path(), id, &accepted.fingerprint)
        .unwrap();
    assert!(first.removed_worktree);
    assert!(!first.already_discarded);
    assert!(!execution.exists());
    assert!(!git::worktree_registered(repo.path(), &execution).unwrap());
    let second = engine
        .discard(repo.path(), id, &accepted.fingerprint)
        .unwrap();
    assert!(!second.removed_worktree);
    assert!(second.already_discarded);
    assert_eq!(engine.changes(id).unwrap().status, "discarded");

    let applied = engine
        .create(create_request(repo.path(), "applied"))
        .unwrap();
    let applied_id = applied.workspace.candidate_id;
    fs::write(applied.workspace.execution.join("shipping.cjs"), FIXED).unwrap();
    engine.generate_candidate(applied_id, Suite::Node).unwrap();
    let accepted = engine.record_acceptance(applied_id, passing()).unwrap();
    engine
        .apply(repo.path(), applied_id, &accepted.fingerprint)
        .unwrap();
    assert!(matches!(
        engine.discard(repo.path(), applied_id, &accepted.fingerprint),
        Err(WorkspaceError::Conflict(_))
    ));
    engine
        .undo(repo.path(), applied_id, &accepted.fingerprint)
        .unwrap();
    assert!(
        engine
            .discard(repo.path(), applied_id, &accepted.fingerprint)
            .unwrap()
            .removed_worktree
    );
}

#[test]
fn finish_run_resume_and_touched_tests_flow() {
    let repo = tempfile::tempdir().unwrap();
    init_repo(repo.path());
    let data = tempfile::tempdir().unwrap();
    let engine = Engine::new(data.path());

    let parent = engine
        .create(create_request(repo.path(), "parent"))
        .unwrap();
    let id = parent.workspace.candidate_id;
    fs::write(
        parent.workspace.execution.join("shipping.test.cjs"),
        "assert.equal(fee(100), 5);\n",
    )
    .unwrap();
    engine.finish_run("parent", false).unwrap();
    let parent_changes = engine.changes(id).unwrap();
    assert_eq!(parent_changes.status, "needs_repair");
    assert!(!parent_changes.blocked_reasons.is_empty());
    assert!(parent_changes
        .files
        .iter()
        .any(|file| file.path == "shipping.test.cjs" && file.test));
    assert!(engine.resumable(repo.path(), id).unwrap());

    let resumed = engine
        .create(CreateRequest {
            session_id: "child".into(),
            project: repo.path().to_path_buf(),
            suite: Suite::Node,
            parent_session_id: Some("parent".into()),
            resume_candidate: true,
        })
        .unwrap();
    assert_eq!(resumed.workspace.candidate_id, id);
    assert_eq!(resumed.workspace.execution, parent.workspace.execution);
    assert_eq!(resumed.state, LifecycleState::Running);
    fs::write(
        resumed.workspace.execution.join("shipping.test.cjs"),
        TEST_FILE,
    )
    .unwrap();
    fs::write(resumed.workspace.execution.join("shipping.cjs"), FIXED).unwrap();
    engine.finish_run("child", true).unwrap();

    let journal = engine.journals().find_by_session("child").unwrap().unwrap();
    assert_eq!(journal.candidate_id, id);
    assert_eq!(journal.state, LifecycleState::ReviewReady);
    let child_changes = engine.changes(id).unwrap();
    assert_eq!(child_changes.status, "review_ready");
    assert!(child_changes.blocked_reasons.is_empty());
    assert!(child_changes.can_apply);
    assert!(child_changes
        .files
        .iter()
        .any(|file| file.path == "shipping.cjs" && !file.test));
    assert!(child_changes
        .files
        .iter()
        .any(|file| file.path == "shipping.test.cjs" && file.test));
    // The final patch itself only carries the source change.
    let patch = journal.patch.unwrap();
    assert_eq!(patch.files.len(), 1);
    assert_eq!(patch.files[0].path, "shipping.cjs");
}

#[test]
fn finish_run_preserves_delivery_error_when_patch_is_empty() {
    let repo = tempfile::tempdir().unwrap();
    init_repo(repo.path());
    let data = tempfile::tempdir().unwrap();
    let engine = Engine::new(data.path());
    let created = engine.create(create_request(repo.path(), "empty")).unwrap();
    engine.finish_run("empty", false).unwrap();
    let journal = engine
        .journals()
        .load(created.workspace.candidate_id)
        .unwrap();
    assert_eq!(journal.state, LifecycleState::NeedsRepair);
    assert!(journal.patch.is_some());
    assert!(!engine
        .changes(created.workspace.candidate_id)
        .unwrap()
        .blocked_reasons
        .is_empty());
}

#[test]
fn exclusions_binary_and_navo_artifacts_are_safeguarded() {
    let repo = tempfile::tempdir().unwrap();
    init_repo(repo.path());
    let data = tempfile::tempdir().unwrap();
    let engine = Engine::new(data.path());

    let created = engine
        .create(create_request(repo.path(), "secret"))
        .unwrap();
    fs::write(created.workspace.execution.join("shipping.cjs"), FIXED).unwrap();
    fs::write(created.workspace.execution.join(".env"), "TOKEN=secret\n").unwrap();
    engine.finish_run("secret", true).unwrap();
    let blocked = engine.changes(created.workspace.candidate_id).unwrap();
    assert_eq!(blocked.status, "blocked");
    assert!(!blocked.can_apply);
    assert!(blocked
        .blocked_reasons
        .iter()
        .any(|reason| reason.contains(".env")));
    assert!(blocked
        .excluded
        .iter()
        .any(|entry| entry.path == ".env" && entry.affects_acceptance));

    let created = engine.create(create_request(repo.path(), "navo")).unwrap();
    fs::write(created.workspace.execution.join("shipping.cjs"), FIXED).unwrap();
    fs::create_dir_all(created.workspace.execution.join(".agent-hub").join("runs")).unwrap();
    fs::write(
        created
            .workspace
            .execution
            .join(".agent-hub")
            .join("runs")
            .join("log.txt"),
        "log\n",
    )
    .unwrap();
    engine.finish_run("navo", true).unwrap();
    let ready = engine.changes(created.workspace.candidate_id).unwrap();
    assert_eq!(ready.status, "review_ready");
    assert!(ready.blocked_reasons.is_empty());
    assert!(ready.can_apply);
    assert!(ready
        .excluded
        .iter()
        .any(|entry| entry.path == ".agent-hub/runs/log.txt" && !entry.affects_acceptance));

    let created = engine
        .create(create_request(repo.path(), "binary"))
        .unwrap();
    fs::write(
        created.workspace.execution.join("blob.bin"),
        [0u8, 1, 2, 0, 255],
    )
    .unwrap();
    engine.finish_run("binary", true).unwrap();
    let blocked = engine.changes(created.workspace.candidate_id).unwrap();
    assert_eq!(blocked.status, "blocked");
    assert!(!blocked.can_apply);
}

#[test]
fn recovery_reconciles_completed_apply_undo_and_partial_writes() {
    let repo = tempfile::tempdir().unwrap();
    init_repo(repo.path());
    let data = tempfile::tempdir().unwrap();
    let engine = Engine::new(data.path());

    let created = engine
        .create(create_request(repo.path(), "recover"))
        .unwrap();
    let id = created.workspace.candidate_id;
    let execution = created.workspace.execution.clone();
    fs::write(execution.join("shipping.cjs"), FIXED).unwrap();
    engine.generate_candidate(id, Suite::Node).unwrap();
    engine.record_acceptance(id, passing()).unwrap();
    let mut journal = engine.journals().load(id).unwrap();
    let patch = journal.patch.clone().unwrap();
    let file = AppliedFile {
        path: "shipping.cjs".into(),
        status: FileStatus::Modified,
        before: FileFingerprint::read(repo.path(), "shipping.cjs").unwrap(),
        after: FileFingerprint::read(&execution, "shipping.cjs").unwrap(),
    };
    journal.pending = Some(PendingOperation::Apply {
        started_at_ms: 1,
        candidate_fingerprint: patch.fingerprint.clone(),
        files: vec![file.clone()],
        patch_path: patch.patch_path.clone(),
        patch_sha256: patch.patch_sha256.clone(),
    });
    engine.journals().save(&journal).unwrap();
    // Simulate a crash after every file was written.
    fs::write(repo.path().join("shipping.cjs"), FIXED).unwrap();
    let reports = engine.recover().unwrap();
    assert_eq!(reports.len(), 1);
    assert_eq!(reports[0].outcome, RecoveryOutcome::ApplyCompleted);
    let mut journal = engine.journals().load(id).unwrap();
    assert_eq!(journal.state, LifecycleState::Applied);
    assert!(journal.applied.is_some());
    assert!(journal.pending.is_none());

    journal.pending = Some(PendingOperation::Undo {
        started_at_ms: 2,
        candidate_fingerprint: patch.fingerprint.clone(),
        files: vec![file.clone()],
        patch_path: patch.reverse_patch_path.clone(),
        patch_sha256: patch.reverse_patch_sha256.clone(),
    });
    journal.state = LifecycleState::Applied;
    engine.journals().save(&journal).unwrap();
    // Simulate a crash after the reverse patch restored the file.
    fs::write(repo.path().join("shipping.cjs"), ORIGINAL).unwrap();
    let reports = engine.recover().unwrap();
    assert_eq!(reports[0].outcome, RecoveryOutcome::UndoCompleted);
    let journal = engine.journals().load(id).unwrap();
    assert_eq!(journal.state, LifecycleState::Reverted);
    assert!(journal
        .applied
        .as_ref()
        .and_then(|applied| applied.reverted_at_ms)
        .is_some());

    // Mixed partial write state requires manual inspection.
    let partial = engine
        .create(create_request(repo.path(), "partial"))
        .unwrap();
    let partial_id = partial.workspace.candidate_id;
    let partial_exec = partial.workspace.execution.clone();
    fs::write(partial_exec.join("shipping.cjs"), FIXED).unwrap();
    fs::write(partial_exec.join("other.cjs"), "exports.other = 2;\n").unwrap();
    engine.generate_candidate(partial_id, Suite::Node).unwrap();
    engine.record_acceptance(partial_id, passing()).unwrap();
    let mut journal = engine.journals().load(partial_id).unwrap();
    let patch = journal.patch.clone().unwrap();
    let files: Vec<AppliedFile> = patch
        .files
        .iter()
        .map(|entry| AppliedFile {
            path: entry.path.clone(),
            status: entry.status,
            before: FileFingerprint::read(repo.path(), &entry.path).unwrap(),
            after: FileFingerprint::read(&partial_exec, &entry.path).unwrap(),
        })
        .collect();
    journal.pending = Some(PendingOperation::Apply {
        started_at_ms: 3,
        candidate_fingerprint: patch.fingerprint.clone(),
        files,
        patch_path: patch.patch_path.clone(),
        patch_sha256: patch.patch_sha256.clone(),
    });
    engine.journals().save(&journal).unwrap();
    // Only the first file was written before the crash.
    fs::write(repo.path().join("shipping.cjs"), FIXED).unwrap();
    let reports = engine.recover().unwrap();
    let partial_report = reports
        .iter()
        .find(|report| report.candidate_id == partial_id)
        .unwrap();
    assert_eq!(partial_report.outcome, RecoveryOutcome::ManualInspection);
    assert!(partial_report.manual_inspection_required);
    let journal = engine.journals().load(partial_id).unwrap();
    assert_eq!(journal.state, LifecycleState::Blocked);
    assert!(journal.manual_inspection.is_some());
    assert!(journal.pending.is_none());
    // Unrelated file was not modified by recovery.
    assert_eq!(
        fs::read_to_string(repo.path().join("other.cjs")).unwrap(),
        "exports.other = 1;\n"
    );
}

#[test]
fn recovery_cleans_interrupted_creation_and_blocks_interrupted_runs() {
    let repo = tempfile::tempdir().unwrap();
    init_repo(repo.path());
    let data = tempfile::tempdir().unwrap();
    let engine = Engine::new(data.path());

    let created = engine
        .create(create_request(repo.path(), "preparing"))
        .unwrap();
    let preparing_id = created.workspace.candidate_id;
    let preparing_exec = created.workspace.execution.clone();
    let mut journal = engine.journals().load(preparing_id).unwrap();
    journal.state = LifecycleState::Preparing;
    engine.journals().save(&journal).unwrap();
    let running = engine
        .create(create_request(repo.path(), "running"))
        .unwrap();
    let running_id = running.workspace.candidate_id;

    let reports = engine.recover().unwrap();
    let preparing_report = reports
        .iter()
        .find(|report| report.candidate_id == preparing_id)
        .unwrap();
    assert_eq!(
        preparing_report.outcome,
        RecoveryOutcome::InterruptedCreateCleaned
    );
    assert!(!preparing_exec.exists());
    assert!(!git::worktree_registered(repo.path(), &preparing_exec).unwrap());
    let journal = engine.journals().load(preparing_id).unwrap();
    assert_eq!(journal.state, LifecycleState::Blocked);
    let running_report = reports
        .iter()
        .find(|report| report.candidate_id == running_id)
        .unwrap();
    assert_eq!(running_report.outcome, RecoveryOutcome::InterruptedRun);
    assert_eq!(
        engine.journals().load(running_id).unwrap().state,
        LifecycleState::Blocked
    );
}

#[test]
fn non_git_project_cannot_create_and_never_falls_back() {
    let dir = tempfile::tempdir().unwrap();
    fs::write(dir.path().join("file.txt"), "content").unwrap();
    let data = tempfile::tempdir().unwrap();
    let engine = Engine::new(data.path());
    let error = engine.create(create_request(dir.path(), "s")).unwrap_err();
    assert!(matches!(
        error,
        WorkspaceError::Isolation(ref inner) if inner.kind == IsolationErrorKind::NotRepository
    ));
    assert_eq!(
        fs::read_to_string(dir.path().join("file.txt")).unwrap(),
        "content"
    );
    assert!(engine.journals().list().unwrap().is_empty());

    let preview = engine.preview_isolation(dir.path());
    assert!(!preview.available);
    assert!(preview.reason.is_some());
    assert!(preview.base_commit.is_empty());
    assert!(preview.dirty_paths.is_empty());
    assert!(!preview.execution.is_empty());
}

#[test]
fn accepted_evidence_checks_are_exposed_in_changes_view() {
    let repo = tempfile::tempdir().unwrap();
    init_repo(repo.path());
    let data = tempfile::tempdir().unwrap();
    let engine = Engine::new(data.path());
    let created = engine.create(create_request(repo.path(), "s")).unwrap();
    let id = created.workspace.candidate_id;
    fs::write(created.workspace.execution.join("shipping.cjs"), FIXED).unwrap();
    engine.generate_candidate(id, Suite::Node).unwrap();
    engine.record_acceptance(id, passing()).unwrap();
    let journal = engine.journals().load(id).unwrap();
    let evidence: AcceptanceEvidence = journal.evidence.unwrap();
    assert!(evidence.accepted);
    let changes = engine.changes(id).unwrap();
    assert!(changes.can_apply);
    assert!(changes.can_discard);
    assert!(!changes.can_undo);
    assert_eq!(changes.base_commit, created.workspace.base_commit);
}

#[test]
fn apply_and_undo_support_added_and_deleted_files_and_keep_unrelated_edits() {
    let repo = tempfile::tempdir().unwrap();
    init_repo(repo.path());
    let data = tempfile::tempdir().unwrap();
    let engine = Engine::new(data.path());
    let created = engine.create(create_request(repo.path(), "s")).unwrap();
    let id = created.workspace.candidate_id;
    let execution = created.workspace.execution.clone();
    fs::write(execution.join("added.cjs"), "exports.added = true;\n").unwrap();
    fs::remove_file(execution.join("other.cjs")).unwrap();
    engine.generate_candidate(id, Suite::Node).unwrap();
    let accepted = engine.record_acceptance(id, passing()).unwrap();
    assert_eq!(accepted.files.len(), 2);

    engine
        .apply(repo.path(), id, &accepted.fingerprint)
        .unwrap();
    assert_eq!(
        fs::read_to_string(repo.path().join("added.cjs")).unwrap(),
        "exports.added = true;\n"
    );
    assert!(!repo.path().join("other.cjs").exists());

    // Unrelated edits after apply must survive undo untouched.
    fs::write(repo.path().join("staged.txt"), "unrelated later edit\n").unwrap();
    fs::write(repo.path().join("later.txt"), "new unrelated file\n").unwrap();
    engine.undo(repo.path(), id, &accepted.fingerprint).unwrap();
    assert!(!repo.path().join("added.cjs").exists());
    assert_eq!(
        fs::read_to_string(repo.path().join("other.cjs")).unwrap(),
        "exports.other = 1;\n"
    );
    assert_eq!(
        fs::read_to_string(repo.path().join("staged.txt")).unwrap(),
        "unrelated later edit\n"
    );
    assert_eq!(
        fs::read_to_string(repo.path().join("later.txt")).unwrap(),
        "new unrelated file\n"
    );
}

fn verbatim_path(path: &Path) -> PathBuf {
    #[cfg(windows)]
    {
        let text = path.display().to_string();
        if text.starts_with(r"\\?\") {
            return PathBuf::from(text);
        }
        PathBuf::from(format!(r"\\?\{text}"))
    }
    #[cfg(not(windows))]
    {
        path.to_path_buf()
    }
}

#[test]
fn create_normalizes_verbatim_project_and_execution_paths() {
    let repo = tempfile::tempdir().unwrap();
    init_repo(repo.path());
    let data = tempfile::tempdir().unwrap();
    let engine = Engine::new(&verbatim_path(data.path()));
    let created = engine
        .create(create_request(&verbatim_path(repo.path()), "verbatim"))
        .unwrap();
    let journal = engine
        .journals()
        .load(created.workspace.candidate_id)
        .unwrap();
    let expected_project = normalize_future_path(repo.path());
    let expected_execution = normalize_future_path(data.path())
        .join("workspaces")
        .join("worktrees")
        .join(journal.candidate_id.to_string());
    assert_eq!(journal.project, expected_project);
    assert_eq!(journal.execution, expected_execution);
    assert!(journal.execution.is_dir());
    assert!(git::worktree_registered(&journal.project, &journal.execution).unwrap());
    #[cfg(windows)]
    {
        for path in [&journal.project, &journal.execution] {
            let text = path.display().to_string();
            assert!(!text.starts_with(r"\\?\"), "verbatim path leaked: {text}");
            assert!(!text.starts_with("//?/"), "verbatim path leaked: {text}");
        }
    }
}

#[test]
fn apply_and_undo_under_autocrlf_preserve_exact_bytes() {
    let repo = tempfile::tempdir().unwrap();
    init_repo_with_autocrlf(repo.path(), true);
    assert_eq!(
        fs::read(repo.path().join("shipping.cjs")).unwrap(),
        ORIGINAL.as_bytes()
    );
    let other_original = fs::read(repo.path().join("other.cjs")).unwrap();
    let data = tempfile::tempdir().unwrap();
    let engine = Engine::new(data.path());

    let created = engine.create(create_request(repo.path(), "crlf")).unwrap();
    let id = created.workspace.candidate_id;
    let execution = created.workspace.execution.clone();
    fs::write(execution.join("shipping.cjs"), FIXED).unwrap();
    fs::write(execution.join("added.cjs"), "exports.added = true;\n").unwrap();
    fs::remove_file(execution.join("other.cjs")).unwrap();
    engine.generate_candidate(id, Suite::Node).unwrap();
    let accepted = engine.record_acceptance(id, passing()).unwrap();
    assert_eq!(accepted.files.len(), 3);

    engine
        .apply(repo.path(), id, &accepted.fingerprint)
        .unwrap();
    assert_eq!(
        fs::read(repo.path().join("shipping.cjs")).unwrap(),
        FIXED.as_bytes()
    );
    assert_eq!(
        fs::read(repo.path().join("added.cjs")).unwrap(),
        b"exports.added = true;\n".to_vec()
    );
    assert!(!repo.path().join("other.cjs").exists());

    engine.undo(repo.path(), id, &accepted.fingerprint).unwrap();
    assert_eq!(
        fs::read(repo.path().join("shipping.cjs")).unwrap(),
        ORIGINAL.as_bytes()
    );
    assert!(!repo.path().join("added.cjs").exists());
    assert_eq!(
        fs::read(repo.path().join("other.cjs")).unwrap(),
        other_original
    );
}

#[test]
fn undo_refuses_eol_only_edit_after_apply_under_autocrlf() {
    let repo = tempfile::tempdir().unwrap();
    init_repo_with_autocrlf(repo.path(), true);
    let data = tempfile::tempdir().unwrap();
    let engine = Engine::new(data.path());
    let created = engine.create(create_request(repo.path(), "eol")).unwrap();
    let id = created.workspace.candidate_id;
    fs::write(created.workspace.execution.join("shipping.cjs"), FIXED).unwrap();
    engine.generate_candidate(id, Suite::Node).unwrap();
    let accepted = engine.record_acceptance(id, passing()).unwrap();
    engine
        .apply(repo.path(), id, &accepted.fingerprint)
        .unwrap();
    assert_eq!(
        fs::read(repo.path().join("shipping.cjs")).unwrap(),
        FIXED.as_bytes()
    );

    // Changing only line endings after apply is a later edit and must survive.
    let eol_edited = FIXED.replace('\n', "\r\n");
    fs::write(repo.path().join("shipping.cjs"), &eol_edited).unwrap();
    let error = engine
        .undo(repo.path(), id, &accepted.fingerprint)
        .unwrap_err();
    assert!(matches!(error, WorkspaceError::Conflict(_)), "{error}");
    assert_eq!(
        fs::read(repo.path().join("shipping.cjs")).unwrap(),
        eol_edited.as_bytes()
    );
    assert_eq!(
        engine.journals().load(id).unwrap().state,
        LifecycleState::Applied
    );
}
