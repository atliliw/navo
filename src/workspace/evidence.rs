//! Acceptance evidence, baseline identity and apply/undo safeguards.
//!
//! Original-test baselines keep a stable identity based on the project path.
//! When the execution directory differs from the project, files are read from
//! the execution directory while the digest is computed over the stable
//! project identity. When both paths are identical the original path value is
//! hashed unchanged so existing fingerprints stay valid.
//!
//! This module also inspects uncommitted test changes before isolation and
//! evaluates whether the final test evidence permits applying a candidate.

use std::collections::BTreeMap;
use std::io::Read;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use super::git::{self, literal_pathspec, run_git_os, string_args};
use super::lifecycle::LifecycleState;
use super::patch::{is_protected_test_path, PatchRecord};
use super::WorkspaceError;
use crate::delivery::regression::VerificationReport;
use crate::delivery::targets::VerificationSpec;
use crate::delivery::verification::{self, VerificationGap};
use crate::delivery::Suite;

const MAX_BASELINE_DIFF_BYTES: usize = 64 * 1024;
const MAX_BASELINE_DIFF_PATHS: usize = 50;

/// Stable path used to compute an original-test digest.
///
/// Pass the returned path to the digest calculation and read test files from
/// `execution`. When `project` and `execution` are the same value, the exact
/// original bytes are preserved for legacy fingerprint compatibility.
pub fn baseline_identity_root(project: &Path, execution: &Path) -> PathBuf {
    if project == execution {
        project.to_path_buf()
    } else {
        stable_project_identity(project)
    }
}

/// Normalize a project path so worktrees, history and baselines share one
/// identity. On Windows ordinary drive paths expand 8.3 short names and all
/// paths drop the verbatim prefix without following symbolic links or
/// junctions; missing paths keep their recorded text so removed-project
/// history is preserved.
pub fn stable_project_identity(project: &Path) -> PathBuf {
    git::stable_path_identity(project)
}

/// One uncommitted change to a protected test file before isolation.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TestChange {
    pub path: String,
    pub staged: bool,
    pub unstaged: bool,
    pub untracked: bool,
}

/// User decision required when local tests differ from the base commit.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BaselineChoice {
    Rebuild,
    Stop,
}

/// Outcome of applying a [`BaselineChoice`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BaselineDecision {
    Stop,
    Proceed { rebuild_baseline: bool },
}

/// Comparison of uncommitted local tests with the base commit.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UncommittedTestCheck {
    pub base_commit: String,
    pub suite: Suite,
    pub changes: Vec<TestChange>,
    /// Bounded diff excerpt of changed and untracked test files.
    pub diff: String,
    pub diff_truncated: bool,
    /// True when the user must explicitly choose before isolation.
    pub requires_choice: bool,
}

impl UncommittedTestCheck {
    /// Require an explicit choice when local test changes exist.
    pub fn decision(
        &self,
        choice: Option<BaselineChoice>,
    ) -> Result<BaselineDecision, WorkspaceError> {
        match (self.requires_choice, choice) {
            (_, Some(BaselineChoice::Stop)) => Ok(BaselineDecision::Stop),
            (true, Some(BaselineChoice::Rebuild)) => {
                Ok(BaselineDecision::Proceed { rebuild_baseline: true })
            }
            (true, None) => Err(WorkspaceError::conflict(
                "Uncommitted test changes differ from the base commit. Choose to rebuild the baseline or stop.",
            )),
            (false, _) => Ok(BaselineDecision::Proceed {
                rebuild_baseline: false,
            }),
        }
    }
}

/// Compare uncommitted test files in the project with `base_commit`.
///
/// The returned diff is bounded because it may contain private source text.
pub fn inspect_uncommitted_tests(
    project: &Path,
    base_commit: &str,
    suite: Suite,
) -> Result<UncommittedTestCheck, WorkspaceError> {
    git::validate_commit_id(base_commit)?;
    let local = git::local_changes(project)?;
    let mut changes: BTreeMap<String, TestChange> = BTreeMap::new();
    {
        let mut record = |path: &str, staged: bool, unstaged: bool, untracked: bool| {
            if !is_protected_test_path(path, suite) {
                return;
            }
            let entry = changes
                .entry(path.to_owned())
                .or_insert_with(|| TestChange {
                    path: path.to_owned(),
                    staged: false,
                    unstaged: false,
                    untracked: false,
                });
            entry.staged |= staged;
            entry.unstaged |= unstaged;
            entry.untracked |= untracked;
        };
        for path in &local.staged {
            record(path, true, false, false);
        }
        for path in &local.unstaged {
            record(path, false, true, false);
        }
        for path in &local.untracked {
            record(path, false, false, true);
        }
    }
    let changes: Vec<TestChange> = changes.into_values().collect();
    let requires_choice = !changes.is_empty();
    let mut diff = String::new();
    let mut diff_truncated = false;
    let mut budget = MAX_BASELINE_DIFF_BYTES;

    for (rendered, change) in changes.iter().enumerate() {
        if rendered >= MAX_BASELINE_DIFF_PATHS || budget == 0 {
            diff_truncated = true;
            break;
        }
        let section = if change.untracked && !change.staged && !change.unstaged {
            untracked_preview(project, &change.path, budget)
        } else {
            tracked_diff(project, base_commit, &change.path, budget)?
        };
        let (section, truncated) = section;
        diff_truncated |= truncated;
        budget = budget.saturating_sub(section.len());
        diff.push_str(&section);
    }

    Ok(UncommittedTestCheck {
        base_commit: base_commit.to_owned(),
        suite,
        changes,
        diff,
        diff_truncated,
        requires_choice,
    })
}

fn tracked_diff(
    project: &Path,
    base_commit: &str,
    path: &str,
    budget: usize,
) -> Result<(String, bool), WorkspaceError> {
    let mut args = string_args(&[
        "diff",
        "--no-color",
        "--no-ext-diff",
        "--no-textconv",
        "--no-renames",
        base_commit,
        "--",
    ]);
    args.push(literal_pathspec(path));
    let output = run_git_os(project, &args, &[])?;
    if !output.success {
        return Err(WorkspaceError::Internal(anyhow::anyhow!(
            "Cannot diff uncommitted test file {path}: {}",
            output.stderr_text()
        )));
    }
    let text = String::from_utf8_lossy(&output.stdout);
    Ok(truncate_preview(&text, budget))
}

fn untracked_preview(project: &Path, path: &str, budget: usize) -> (String, bool) {
    let header = format!("diff --git a/{path} b/{path}\nnew file (untracked)\n");
    if budget == 0 {
        return (String::new(), true);
    }
    if header.len() > budget {
        return truncate_preview(&header, budget);
    }
    let remaining = budget.saturating_sub(header.len());
    let mut bytes = Vec::new();
    let result = std::fs::File::open(project.join(path))
        .and_then(|file| file.take(remaining as u64 + 1).read_to_end(&mut bytes));
    if result.is_err() {
        return (header, false);
    }
    let clipped = bytes.len() > remaining;
    let body = String::from_utf8_lossy(&bytes[..bytes.len().min(remaining)]);
    let mut text = header;
    for line in body.lines() {
        if text.len() >= budget {
            return (text, true);
        }
        if line.len() + 2 <= budget - text.len() {
            text.push('+');
            text.push_str(line);
            text.push('\n');
        } else {
            return (text, true);
        }
    }
    (text, clipped)
}

fn truncate_preview(text: &str, budget: usize) -> (String, bool) {
    if text.len() <= budget {
        return (text.to_owned(), false);
    }
    let mut end = budget;
    while end > 0 && !text.is_char_boundary(end) {
        end -= 1;
    }
    (text[..end].to_owned(), true)
}

/// Test-run results supplied by the delivery flow for one candidate
/// fingerprint.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AcceptanceInput {
    /// Whether the candidate's current tests passed.
    pub current_tests_passed: bool,
    /// Whether replayed original tests passed, when replay applied.
    #[serde(default)]
    pub original_tests_passed: Option<bool>,
    /// Whether the flow required replaying original tests.
    #[serde(default)]
    pub original_replay_required: bool,
    /// Original-test baseline digest, when one exists.
    #[serde(default)]
    pub original_test_digest: Option<String>,
}

/// Persisted acceptance evidence tied to one candidate fingerprint.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AcceptanceEvidence {
    pub candidate_fingerprint: String,
    pub base_commit: String,
    pub accepted: bool,
    pub current_tests_passed: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub original_tests_passed: Option<bool>,
    pub original_replay_required: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub original_test_digest: Option<String>,
    #[serde(default)]
    pub test_changes: Vec<String>,
    #[serde(default)]
    pub blocking_exclusions: Vec<String>,
    pub recorded_at_ms: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    /// Whether any changed test file was modified or deleted in the base tree
    /// and therefore requires original-test replay. New test files do not.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub test_changes_require_replay: Option<bool>,
    /// Required verification policy for this candidate, when the plan has one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub verification_spec: Option<VerificationSpec>,
    /// Structured verification proof bound to this candidate fingerprint.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub verification: Option<VerificationReport>,
}

/// Lifecycle disposition produced by evaluating acceptance evidence.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AcceptanceVerdict {
    Accepted,
    NeedsRepair,
    Blocked,
}

/// Evaluate whether test evidence permits accepting a candidate patch.
///
/// Excluded files that existed during testing block acceptance because the
/// deliverable differs from what was tested. Failed tests request repair;
/// missing replay evidence for changed test files blocks acceptance.
pub fn evaluate_acceptance(
    patch: &PatchRecord,
    input: &AcceptanceInput,
    recorded_at_ms: u64,
) -> (AcceptanceEvidence, AcceptanceVerdict) {
    evaluate_acceptance_with_verification(patch, input, recorded_at_ms, None, None)
}

/// Evaluate acceptance including an optional required verification policy and
/// its structured proof report.
///
/// Legacy callers keep [`evaluate_acceptance`] unchanged. Plans with targeted
/// or regression verification pass their approved specification here so the
/// persisted evidence binds the proof to the candidate fingerprint and base
/// commit alongside the existing test checks.
pub fn evaluate_acceptance_with_verification(
    patch: &PatchRecord,
    input: &AcceptanceInput,
    recorded_at_ms: u64,
    verification_spec: Option<&VerificationSpec>,
    verification_report: Option<&VerificationReport>,
) -> (AcceptanceEvidence, AcceptanceVerdict) {
    let test_changes = patch.test_changes();
    let blocking_exclusions: Vec<String> = patch
        .blocking_exclusions()
        .into_iter()
        .map(|entry| entry.path.clone())
        .collect();
    // New test files are welcome and were never part of the original test
    // snapshot; only modified or deleted original test files need replay.
    let test_changes_require_replay = patch
        .files
        .iter()
        .any(|file| file.is_test && file.status != super::patch::FileStatus::Added);
    let requires_replay = input.original_replay_required || test_changes_require_replay;

    let (mut verdict, mut reason) = if !blocking_exclusions.is_empty() {
        (
            AcceptanceVerdict::Blocked,
            Some(format!(
                "Excluded files were tested but are not included in the patch: {}",
                blocking_exclusions.join(", ")
            )),
        )
    } else if patch.is_empty() {
        (
            AcceptanceVerdict::NeedsRepair,
            Some("Candidate contains no supported changes".to_owned()),
        )
    } else if !input.current_tests_passed {
        (
            AcceptanceVerdict::NeedsRepair,
            Some("Current tests failed".to_owned()),
        )
    } else if input.original_tests_passed == Some(false) {
        (
            AcceptanceVerdict::NeedsRepair,
            Some("Original tests failed when replayed".to_owned()),
        )
    } else if requires_replay && input.original_tests_passed.is_none() {
        (
            AcceptanceVerdict::Blocked,
            Some("Original tests were not replayed for changed test files".to_owned()),
        )
    } else {
        (AcceptanceVerdict::Accepted, None)
    };

    if let Some(spec) = verification_spec {
        let gap = verification::proof_gap(spec, verification_report)
            .or_else(|| patch_proof_gap(spec, patch));
        if let Some(gap) = gap {
            let gap_verdict = if gap.is_blocked() {
                AcceptanceVerdict::Blocked
            } else {
                AcceptanceVerdict::NeedsRepair
            };
            // Verification can only make acceptance stricter.
            if verdict != AcceptanceVerdict::Blocked
                && (verdict == AcceptanceVerdict::Accepted
                    || gap_verdict == AcceptanceVerdict::Blocked)
            {
                verdict = gap_verdict;
                reason = Some(match reason {
                    Some(existing) if existing != gap.message() => {
                        format!("{existing}; {}", gap.message())
                    }
                    Some(existing) => existing,
                    None => gap.message().to_owned(),
                });
            }
        }
    }

    let evidence = AcceptanceEvidence {
        candidate_fingerprint: patch.fingerprint.clone(),
        base_commit: patch.base_commit.clone(),
        accepted: verdict == AcceptanceVerdict::Accepted,
        current_tests_passed: input.current_tests_passed,
        original_tests_passed: input.original_tests_passed,
        original_replay_required: requires_replay,
        original_test_digest: input.original_test_digest.clone(),
        test_changes,
        blocking_exclusions,
        recorded_at_ms,
        reason,
        test_changes_require_replay: Some(test_changes_require_replay),
        verification_spec: verification_spec.cloned(),
        verification: verification_report.cloned(),
    };
    (evidence, verdict)
}

/// Patch-level proof restrictions: a regression proof may not consist only of
/// test edits, the declared regression test must be new or left untouched, and
/// targeted plans reject test changes outside their approved targets.
pub(crate) fn patch_proof_gap(
    spec: &VerificationSpec,
    patch: &PatchRecord,
) -> Option<VerificationGap> {
    if let Some(regression) = &spec.regression {
        if !patch.files.is_empty() && patch.files.iter().all(|file| file.is_test) {
            return Some(VerificationGap::Blocked(
                "Verification proof requires a change outside test files".to_owned(),
            ));
        }
        if regression.new_file {
            match patch.file(&regression.path) {
                Some(file)
                    if file.status == super::patch::FileStatus::Added
                        && verification::normalize_path(&file.path)
                            == verification::normalize_path(&regression.path) =>
                {
                    if !file.is_test {
                        return Some(VerificationGap::Blocked(
                            "The declared new regression test is not a test file".to_owned(),
                        ));
                    }
                }
                _ => {
                    return Some(VerificationGap::Blocked(
                        "The declared new regression test file is missing from the candidate"
                            .to_owned(),
                    ));
                }
            }
        } else if patch.file(&regression.path).is_some() {
            return Some(VerificationGap::Blocked(
                "An existing regression test file must not be modified for proof".to_owned(),
            ));
        }
    }
    if spec.scope == "targeted" {
        for file in patch.files.iter().filter(|file| file.is_test) {
            if !verification::targets_allow_path(spec, &file.path) {
                return Some(VerificationGap::Blocked(format!(
                    "Unrelated test change is not allowed by targeted verification: {}",
                    file.path
                )));
            }
        }
    }
    None
}

/// Reasons a candidate cannot currently be applied, for the review payload.
pub fn apply_blocking_reasons(
    state: LifecycleState,
    patch: Option<&PatchRecord>,
    evidence: Option<&AcceptanceEvidence>,
) -> Vec<String> {
    let mut reasons = Vec::new();
    if state != LifecycleState::ReviewReady {
        reasons.push(format!(
            "Workspace state is {}; review_ready is required to apply",
            state.as_str()
        ));
    }
    let Some(patch) = patch else {
        reasons.push("No candidate patch has been generated".to_owned());
        return reasons;
    };
    if patch.is_empty() {
        reasons.push("Candidate contains no supported changes".to_owned());
    }
    if patch.has_blocking_exclusions() {
        let paths: Vec<&str> = patch
            .blocking_exclusions()
            .into_iter()
            .map(|entry| entry.path.as_str())
            .collect();
        reasons.push(format!(
            "Excluded files were tested but not included in the patch: {}",
            paths.join(", ")
        ));
    }
    let Some(evidence) = evidence else {
        reasons.push("No acceptance evidence is recorded".to_owned());
        return reasons;
    };
    if !evidence.accepted {
        reasons.push(
            evidence
                .reason
                .clone()
                .unwrap_or_else(|| "Acceptance evidence did not pass".to_owned()),
        );
    }
    if evidence.candidate_fingerprint != patch.fingerprint
        || evidence.base_commit != patch.base_commit
    {
        reasons.push("Acceptance evidence is stale for the current candidate".to_owned());
    }
    let requires_replay = evidence.original_replay_required
        || evidence
            .test_changes_require_replay
            .unwrap_or(!evidence.test_changes.is_empty());
    if requires_replay && evidence.original_tests_passed != Some(true) {
        reasons.push("Original tests have not passed for this candidate".to_owned());
    }
    if !evidence.current_tests_passed {
        reasons.push("Current tests have not passed for this candidate".to_owned());
    }
    if let Some(spec) = &evidence.verification_spec {
        if let Some(gap) = verification::proof_gap(spec, evidence.verification.as_ref())
            .or_else(|| patch_proof_gap(spec, patch))
        {
            reasons.push(gap.message().to_owned());
        }
    }
    let mut deduped = Vec::new();
    for reason in reasons {
        if !deduped.contains(&reason) {
            deduped.push(reason);
        }
    }
    deduped
}

/// Validate that the reviewed fingerprint and evidence allow applying `patch`.
pub fn evidence_allows_apply(
    state: LifecycleState,
    patch: &PatchRecord,
    evidence: Option<&AcceptanceEvidence>,
    reviewed_fingerprint: &str,
) -> Result<(), WorkspaceError> {
    if reviewed_fingerprint != patch.fingerprint {
        return Err(WorkspaceError::conflict(
            "The reviewed fingerprint does not match the current candidate. Review the latest changes and confirm again.",
        ));
    }
    let reasons = apply_blocking_reasons(state, Some(patch), evidence);
    if let Some(reason) = reasons.into_iter().next() {
        return Err(WorkspaceError::conflict(reason));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::workspace::patch::{ExcludedPath, ExclusionReason, FileStatus};
    use crate::workspace::FileFingerprint;
    use std::fs;
    use std::process::Command;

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
        fs::create_dir_all(dir.join("test")).unwrap();
        fs::write(dir.join("test").join("shop.test.js"), "assert(1);\n").unwrap();
        fs::write(dir.join("app.js"), "export const x = 1;\n").unwrap();
        git(dir, &["add", "-A"]);
        git(dir, &["commit", "-q", "-m", "initial"]);
        git(dir, &["rev-parse", "HEAD"])
    }

    fn patch_record(files: Vec<&str>, excluded: Vec<ExcludedPath>) -> PatchRecord {
        PatchRecord {
            fingerprint: "fp-1".into(),
            base_commit: "a".repeat(40),
            patch_path: PathBuf::from("candidate.patch"),
            patch_sha256: "sha".into(),
            reverse_patch_path: PathBuf::from("reverse.patch"),
            reverse_patch_sha256: "rsha".into(),
            patch_bytes: 10,
            generated_at_ms: 1,
            files: files
                .into_iter()
                .map(|path| super::super::patch::PatchFile {
                    path: path.into(),
                    status: FileStatus::Modified,
                    is_test: is_protected_test_path(path, Suite::Node),
                    additions: 1,
                    deletions: 1,
                    diff: String::new(),
                    diff_truncated: false,
                    content_fingerprint: FileFingerprint::from_bytes(b"x"),
                })
                .collect(),
            excluded,
        }
    }

    fn passed() -> AcceptanceInput {
        AcceptanceInput {
            current_tests_passed: true,
            original_tests_passed: Some(true),
            original_replay_required: false,
            original_test_digest: Some("digest".into()),
        }
    }

    #[test]
    fn baseline_identity_preserves_legacy_path_when_roots_match() {
        let relative = Path::new("some/relative/root");
        assert_eq!(baseline_identity_root(relative, relative), relative);
        let dir = tempfile::tempdir().unwrap();
        let project = dir.path().join("project");
        let worktree = dir.path().join("worktree");
        fs::create_dir_all(&project).unwrap();
        fs::create_dir_all(&worktree).unwrap();
        let identity = baseline_identity_root(&project, &worktree);
        assert_eq!(
            identity,
            git::strip_verbatim_prefix(fs::canonicalize(&project).unwrap())
        );
        assert_ne!(identity, worktree);
        assert_eq!(stable_project_identity(&project), identity);
    }

    #[test]
    fn inspects_uncommitted_test_changes_and_requires_choice() {
        let repo = tempfile::tempdir().unwrap();
        let head = init_repo(repo.path());
        fs::write(repo.path().join("app.js"), "export const x = 2;\n").unwrap();
        fs::write(
            repo.path().join("test").join("shop.test.js"),
            "assert(2);\n",
        )
        .unwrap();
        fs::write(repo.path().join("test").join("new.test.js"), "assert(3);\n").unwrap();
        git(repo.path(), &["add", "test/new.test.js"]);

        let check = inspect_uncommitted_tests(repo.path(), &head, Suite::Node).unwrap();
        assert!(check.requires_choice);
        assert_eq!(check.changes.len(), 2);
        let existing = check
            .changes
            .iter()
            .find(|change| change.path == "test/shop.test.js")
            .unwrap();
        assert!(!existing.staged && existing.unstaged && !existing.untracked);
        let new_file = check
            .changes
            .iter()
            .find(|change| change.path == "test/new.test.js")
            .unwrap();
        assert!(new_file.staged && !new_file.untracked);
        assert!(check.diff.contains("assert(2);"));
        assert!(check.diff.contains("assert(3);"));
        assert!(!check.diff.contains("app.js"));

        assert!(matches!(
            check.decision(None).unwrap_err(),
            WorkspaceError::Conflict(_)
        ));
        assert_eq!(
            check.decision(Some(BaselineChoice::Stop)).unwrap(),
            BaselineDecision::Stop
        );
        assert_eq!(
            check.decision(Some(BaselineChoice::Rebuild)).unwrap(),
            BaselineDecision::Proceed {
                rebuild_baseline: true
            }
        );
    }

    #[test]
    fn clean_tests_need_no_baseline_choice() {
        let repo = tempfile::tempdir().unwrap();
        let head = init_repo(repo.path());
        let check = inspect_uncommitted_tests(repo.path(), &head, Suite::Node).unwrap();
        assert!(!check.requires_choice);
        assert!(check.changes.is_empty());
        assert_eq!(
            check.decision(None).unwrap(),
            BaselineDecision::Proceed {
                rebuild_baseline: false
            }
        );
    }

    #[test]
    fn accepts_only_passing_current_and_original_tests() {
        let patch = patch_record(vec!["app.js"], vec![]);
        let (evidence, verdict) = evaluate_acceptance(&patch, &passed(), 99);
        assert_eq!(verdict, AcceptanceVerdict::Accepted);
        assert!(evidence.accepted);
        assert!(evidence_allows_apply(
            LifecycleState::ReviewReady,
            &patch,
            Some(&evidence),
            "fp-1"
        )
        .is_ok());

        let mut failed = passed();
        failed.current_tests_passed = false;
        let (evidence, verdict) = evaluate_acceptance(&patch, &failed, 99);
        assert_eq!(verdict, AcceptanceVerdict::NeedsRepair);
        assert!(!evidence.accepted);

        let mut original_failed = passed();
        original_failed.original_tests_passed = Some(false);
        let (_, verdict) = evaluate_acceptance(&patch, &original_failed, 99);
        assert_eq!(verdict, AcceptanceVerdict::NeedsRepair);
    }

    #[test]
    fn changed_tests_require_successful_original_replay() {
        let patch = patch_record(vec!["app.js", "test/shop.test.js"], vec![]);
        let mut missing = passed();
        missing.original_tests_passed = None;
        let (evidence, verdict) = evaluate_acceptance(&patch, &missing, 99);
        assert_eq!(verdict, AcceptanceVerdict::Blocked);
        assert!(evidence.original_replay_required);
        assert_eq!(evidence.test_changes, vec!["test/shop.test.js"]);

        let mut repaired = passed();
        repaired.original_replay_required = true;
        let (evidence, verdict) = evaluate_acceptance(&patch, &repaired, 99);
        assert_eq!(verdict, AcceptanceVerdict::Accepted);
        assert!(evidence_allows_apply(
            LifecycleState::ReviewReady,
            &patch,
            Some(&evidence),
            "fp-1"
        )
        .is_ok());
    }

    #[test]
    fn blocking_exclusions_and_stale_fingerprints_prevent_apply() {
        let patch = patch_record(
            vec!["app.js"],
            vec![ExcludedPath {
                path: ".env".into(),
                reason: ExclusionReason::Credential,
                affects_acceptance: true,
            }],
        );
        let (evidence, verdict) = evaluate_acceptance(&patch, &passed(), 99);
        assert_eq!(verdict, AcceptanceVerdict::Blocked);
        assert!(!evidence.accepted);
        let err =
            evidence_allows_apply(LifecycleState::ReviewReady, &patch, Some(&evidence), "fp-1")
                .unwrap_err();
        assert!(err.to_string().contains(".env"));

        let clean = patch_record(vec!["app.js"], vec![]);
        let (evidence, verdict) = evaluate_acceptance(&clean, &passed(), 99);
        assert_eq!(verdict, AcceptanceVerdict::Accepted);
        let err = evidence_allows_apply(
            LifecycleState::ReviewReady,
            &clean,
            Some(&evidence),
            "stale",
        )
        .unwrap_err();
        assert!(err.to_string().contains("fingerprint"));

        let reasons =
            apply_blocking_reasons(LifecycleState::Running, Some(&clean), Some(&evidence));
        assert!(reasons.iter().any(|reason| reason.contains("running")));
    }

    #[test]
    fn empty_candidate_requires_repair() {
        let patch = patch_record(vec![], vec![]);
        let (_, verdict) = evaluate_acceptance(&patch, &passed(), 99);
        assert_eq!(verdict, AcceptanceVerdict::NeedsRepair);
    }

    fn verification_spec() -> VerificationSpec {
        VerificationSpec {
            scope: "targeted".into(),
            targets: vec!["test/shop.test.js".into()],
            ..Default::default()
        }
    }

    #[test]
    fn added_test_file_does_not_require_original_replay() {
        let patch = PatchRecord {
            fingerprint: "fp-1".into(),
            base_commit: "a".repeat(40),
            patch_path: PathBuf::from("candidate.patch"),
            patch_sha256: "sha".into(),
            reverse_patch_path: PathBuf::from("reverse.patch"),
            reverse_patch_sha256: "rsha".into(),
            patch_bytes: 10,
            generated_at_ms: 1,
            files: vec![
                super::super::patch::PatchFile {
                    path: "app.js".into(),
                    status: FileStatus::Modified,
                    is_test: false,
                    additions: 1,
                    deletions: 1,
                    diff: String::new(),
                    diff_truncated: false,
                    content_fingerprint: FileFingerprint::from_bytes(b"x"),
                },
                super::super::patch::PatchFile {
                    path: "test/shop.test.js".into(),
                    status: FileStatus::Added,
                    is_test: true,
                    additions: 1,
                    deletions: 0,
                    diff: String::new(),
                    diff_truncated: false,
                    content_fingerprint: FileFingerprint::from_bytes(b"y"),
                },
            ],
            excluded: vec![],
        };
        let input = AcceptanceInput {
            current_tests_passed: true,
            original_tests_passed: None,
            original_replay_required: false,
            original_test_digest: Some("digest".into()),
        };
        let (evidence, verdict) = evaluate_acceptance_with_verification(
            &patch,
            &input,
            99,
            Some(&verification_spec()),
            None,
        );
        // Missing verification proof blocks, but the added test itself no
        // longer asks for a replay that the delivery flow never performs.
        assert_eq!(evidence.test_changes_require_replay, Some(false));
        assert!(!evidence.original_replay_required);
        assert_eq!(verdict, AcceptanceVerdict::Blocked);
        assert!(evidence
            .reason
            .as_deref()
            .is_some_and(|reason| reason.contains("verification")));
    }

    #[test]
    fn required_verification_proof_must_match_spec_and_protect_candidate() {
        let patch = patch_record(vec!["app.js"], vec![]);
        let spec = verification_spec();
        let fixed = crate::delivery::regression::VerificationReport {
            spec: spec.clone(),
            outcome: "target_passed".into(),
            before: "not_run".into(),
            after: "passed".into(),
            detail: "ok".into(),
            test_digest: "digest".into(),
            protected_passed: true,
            ..Default::default()
        };
        let (evidence, verdict) =
            evaluate_acceptance_with_verification(&patch, &passed(), 99, Some(&spec), Some(&fixed));
        assert_eq!(verdict, AcceptanceVerdict::Accepted);
        assert!(evidence_allows_apply(
            LifecycleState::ReviewReady,
            &patch,
            Some(&evidence),
            "fp-1"
        )
        .is_ok());

        let mut wrong_spec = fixed.clone();
        wrong_spec.spec.reason = "changed".into();
        let (_, verdict) = evaluate_acceptance_with_verification(
            &patch,
            &passed(),
            99,
            Some(&spec),
            Some(&wrong_spec),
        );
        assert_eq!(verdict, AcceptanceVerdict::Blocked);

        let mut unprotected = fixed;
        unprotected.protected_passed = false;
        let (_, verdict) = evaluate_acceptance_with_verification(
            &patch,
            &passed(),
            99,
            Some(&spec),
            Some(&unprotected),
        );
        assert_eq!(verdict, AcceptanceVerdict::NeedsRepair);
    }
}
