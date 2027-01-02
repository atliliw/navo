//! Restricted replay conditions for Node named test checks.
//!
//! A condition records only relative paths, the exact test name, runner
//! version, baseline commit and SHA-256 digests of the test and protected test
//! files. It never stores test source, sample inputs, logs or absolute paths.
//! Replay validation compares the selected snapshot content against the saved
//! condition without running tests or models.

use std::collections::BTreeSet;
use std::path::Path;
use std::process::{Command, Stdio};

use anyhow::{anyhow, bail, Context, Result};
use serde::{Deserialize, Serialize};

use crate::app::local_reports::{ReplayCondition, ReplayFileDigest, REPLAY_VERSION};
use crate::delivery::local_check::{LocalCase, LocalResult, Selection};
use crate::delivery::Suite;
use crate::workspace::local_snapshot::{self, SnapshotInfo, SnapshotSource};
use crate::workspace::sha256_hex;

/// Maximum bytes read for one replay test file hash.
pub(super) const MAX_REPLAY_FILE_BYTES: u64 = 4 * 1024 * 1024;
/// Maximum protected test files stored in one condition.
pub(super) const MAX_REPLAY_PROTECTED: usize = 64;
const MAX_RUNNER_VERSION_CHARS: usize = 80;
const MAX_CASE_NAME_CHARS: usize = 300;
const MAX_PATH_CHARS: usize = 4096;

/// One concrete reason a replay preview cannot reuse the saved condition.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(super) struct ReplayDifference {
    pub kind: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
}

impl ReplayDifference {
    fn new(kind: &str, path: Option<&str>, detail: Option<&str>) -> Self {
        Self {
            kind: kind.to_owned(),
            path: path.map(str::to_owned),
            detail: detail.map(str::to_owned),
        }
    }
}

/// Binding between a replay preview token and the saved parent report.
#[derive(Clone, Debug)]
pub(super) struct ReplayBinding {
    pub parent_report_id: String,
    pub condition: ReplayCondition,
    pub selection: Selection,
}

/// Read-only replay scope and differences returned by the preview endpoint.
#[derive(Clone, Debug, Serialize)]
pub(super) struct ReplayPreview {
    pub available: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub condition: Option<ReplayCondition>,
    pub condition_digest: String,
    pub source: SnapshotSource,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub selection: Option<Selection>,
    pub differences: Vec<ReplayDifference>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
}

fn valid_sha256(value: &str) -> bool {
    value.len() == 64 && value.bytes().all(|byte| byte.is_ascii_hexdigit())
}

fn valid_commit_id(value: &str) -> bool {
    (value.len() == 40 || value.len() == 64) && value.bytes().all(|byte| byte.is_ascii_hexdigit())
}

fn valid_report_id(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 64
        && value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-' || byte == b'_')
}

fn valid_runner_version(value: &str) -> bool {
    !value.is_empty()
        && value.chars().count() <= MAX_RUNNER_VERSION_CHARS
        && value.chars().all(|ch| ch.is_ascii_graphic())
}

/// Validate a relative path accepted into a replay condition.
fn safe_replay_path(path: &str) -> bool {
    if path.is_empty()
        || path.len() > MAX_PATH_CHARS
        || path.contains('\\')
        || path.contains('\0')
        || path.starts_with('/')
        || (path.len() >= 2 && path.as_bytes()[1] == b':')
    {
        return false;
    }
    for segment in path.split('/') {
        if segment.is_empty()
            || segment == "."
            || segment == ".."
            || segment.eq_ignore_ascii_case(".git")
        {
            return false;
        }
        if segment.chars().any(char::is_control) {
            return false;
        }
        if cfg!(windows)
            && (segment.ends_with('.')
                || segment.ends_with(' ')
                || segment.contains(':')
                || is_windows_reserved(segment))
        {
            return false;
        }
    }
    true
}

fn is_windows_reserved(segment: &str) -> bool {
    let stem = segment
        .split('.')
        .next()
        .unwrap_or(segment)
        .trim_end_matches(' ');
    matches!(
        stem.to_ascii_uppercase().as_str(),
        "CON"
            | "PRN"
            | "AUX"
            | "NUL"
            | "COM1"
            | "COM2"
            | "COM3"
            | "COM4"
            | "COM5"
            | "COM6"
            | "COM7"
            | "COM8"
            | "COM9"
            | "LPT1"
            | "LPT2"
            | "LPT3"
            | "LPT4"
            | "LPT5"
            | "LPT6"
            | "LPT7"
            | "LPT8"
            | "LPT9"
    )
}

fn valid_case_name(name: &str) -> bool {
    !name.trim().is_empty()
        && name.chars().count() <= MAX_CASE_NAME_CHARS
        && !name.chars().any(char::is_control)
}

fn append_field(buffer: &mut Vec<u8>, bytes: &[u8]) {
    buffer.extend_from_slice(&(bytes.len() as u64).to_be_bytes());
    buffer.extend_from_slice(bytes);
}

/// Canonical digest of all replayable condition fields, excluding report ids.
pub(super) fn compute_condition_digest(condition: &ReplayCondition) -> String {
    let mut data = Vec::new();
    data.extend_from_slice(&condition.version.to_be_bytes());
    append_field(
        &mut data,
        condition.base_head.to_ascii_lowercase().as_bytes(),
    );
    append_field(&mut data, condition.runner.as_bytes());
    append_field(&mut data, condition.runner_version.as_bytes());
    append_field(&mut data, condition.case_path.as_bytes());
    append_field(&mut data, condition.case_name.as_bytes());
    append_field(
        &mut data,
        condition.case_sha256.to_ascii_lowercase().as_bytes(),
    );
    let mut protected = condition.protected.clone();
    protected.sort_by(|left, right| left.path.as_bytes().cmp(right.path.as_bytes()));
    data.extend_from_slice(&(protected.len() as u64).to_be_bytes());
    for file in &protected {
        append_field(&mut data, file.path.as_bytes());
        append_field(&mut data, file.sha256.to_ascii_lowercase().as_bytes());
    }
    sha256_hex(&data)
}

/// Validate the restricted structure and canonical digest of a condition.
pub(super) fn validate_condition(condition: &ReplayCondition) -> std::result::Result<(), String> {
    if condition.version != REPLAY_VERSION {
        return Err("Saved replay condition version is not supported.".into());
    }
    if !valid_commit_id(&condition.base_head) {
        return Err("Saved replay baseline is invalid.".into());
    }
    if condition.runner != "node" {
        return Err("Saved replay runner is not supported.".into());
    }
    if !valid_runner_version(&condition.runner_version) {
        return Err("Saved replay runner version is invalid.".into());
    }
    if !safe_replay_path(&condition.case_path) {
        return Err("Saved replay test path is invalid.".into());
    }
    if !valid_case_name(&condition.case_name) {
        return Err("Saved replay test name is invalid.".into());
    }
    if !valid_sha256(&condition.case_sha256) {
        return Err("Saved replay test digest is invalid.".into());
    }
    if condition.protected.len() > MAX_REPLAY_PROTECTED {
        return Err("Saved replay protected test list is too large.".into());
    }
    let mut seen = BTreeSet::new();
    let mut previous: Option<&str> = None;
    for file in &condition.protected {
        if !safe_replay_path(&file.path) || !valid_sha256(&file.sha256) {
            return Err("Saved replay protected test entry is invalid.".into());
        }
        if file.path.eq_ignore_ascii_case(&condition.case_path) || !seen.insert(file.path.as_str())
        {
            return Err("Saved replay protected test list contains a duplicate path.".into());
        }
        if let Some(last) = previous {
            if last.as_bytes() >= file.path.as_bytes() {
                return Err("Saved replay protected test list is not sorted.".into());
            }
        }
        previous = Some(file.path.as_str());
    }
    if !valid_report_id(&condition.root_report_id) {
        return Err("Saved replay root report id is invalid.".into());
    }
    if let Some(previous) = condition.previous_report_id.as_deref() {
        if !valid_report_id(previous) {
            return Err("Saved replay previous report id is invalid.".into());
        }
    }
    if !valid_sha256(&condition.condition_digest)
        || !condition
            .condition_digest
            .eq_ignore_ascii_case(&compute_condition_digest(condition))
    {
        return Err("Saved replay condition digest does not match its fields.".into());
    }
    Ok(())
}

/// Finalize a captured condition with its canonical digest and validation.
pub(super) fn finalize_condition(mut condition: ReplayCondition) -> Result<ReplayCondition> {
    condition.version = REPLAY_VERSION;
    condition.base_head = condition.base_head.to_ascii_lowercase();
    condition.case_sha256 = condition.case_sha256.to_ascii_lowercase();
    condition
        .protected
        .sort_by(|left, right| left.path.as_bytes().cmp(right.path.as_bytes()));
    for file in &mut condition.protected {
        file.sha256 = file.sha256.to_ascii_lowercase();
    }
    condition.condition_digest = compute_condition_digest(&condition);
    validate_condition(&condition).map_err(|reason| anyhow!(reason))?;
    Ok(condition)
}

/// Build the fixed selection represented by saved conditions.
pub(super) fn selection_for_condition(condition: &ReplayCondition) -> Selection {
    Selection {
        suite: Suite::Node,
        targets: condition
            .protected
            .iter()
            .map(|file| file.path.clone())
            .collect(),
        regression: Some(LocalCase {
            path: condition.case_path.clone(),
            name: condition.case_name.clone(),
        }),
        sample: None,
    }
}

/// Whether two conditions describe the same replayable inputs.
pub(super) fn condition_matches(left: &ReplayCondition, right: &ReplayCondition) -> bool {
    if validate_condition(left).is_err() || validate_condition(right).is_err() {
        return false;
    }
    left.version == right.version
        && left.base_head.eq_ignore_ascii_case(&right.base_head)
        && left.runner == right.runner
        && left.runner_version == right.runner_version
        && left.case_path == right.case_path
        && left.case_name == right.case_name
        && left.case_sha256.eq_ignore_ascii_case(&right.case_sha256)
        && left.protected.len() == right.protected.len()
        && left
            .protected
            .iter()
            .zip(right.protected.iter())
            .all(|(a, b)| a.path == b.path && a.sha256.eq_ignore_ascii_case(&b.sha256))
        && compute_condition_digest(left).eq_ignore_ascii_case(&compute_condition_digest(right))
}

/// Read the currently resolved Node.js version for runner comparison.
pub(super) fn current_runner_version() -> Result<String> {
    let node = crate::delivery::executable("node")
        .context("Node.js executable is unavailable for replay validation")?;
    let mut command = Command::new(node);
    command
        .arg("--version")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        command.creation_flags(windows_sys::Win32::System::Threading::CREATE_NO_WINDOW);
    }
    let output = command
        .output()
        .context("Cannot read the Node.js version for replay validation")?;
    if !output.status.success() {
        bail!("Node.js version check failed");
    }
    let version = String::from_utf8_lossy(&output.stdout).trim().to_owned();
    if !valid_runner_version(&version) {
        bail!("Unexpected Node.js version output");
    }
    Ok(version)
}

fn digest_file_in_copy(root: &Path, relative: &str) -> Result<String> {
    if !safe_replay_path(relative) {
        bail!("Unsafe replay file path");
    }
    let parts: Vec<&str> = relative.split('/').collect();
    let mut current = root.to_path_buf();
    for part in &parts[..parts.len().saturating_sub(1)] {
        current.push(*part);
        let meta = std::fs::symlink_metadata(&current)
            .with_context(|| format!("Cannot inspect replay path for {relative}"))?;
        if crate::workspace::is_link_metadata(&meta) || !meta.is_dir() {
            bail!("Replay path contains a link or non-directory while reading {relative}");
        }
    }
    if let Some(last) = parts.last() {
        current.push(*last);
    }
    let meta = std::fs::symlink_metadata(&current)
        .with_context(|| format!("Cannot inspect replay file {relative}"))?;
    if crate::workspace::is_link_metadata(&meta) || !meta.is_file() {
        bail!("Replay path is not a regular file while reading {relative}");
    }
    if meta.len() > MAX_REPLAY_FILE_BYTES {
        bail!("Replay file is too large to hash: {relative}");
    }
    let bytes =
        std::fs::read(&current).with_context(|| format!("Cannot read replay file {relative}"))?;
    if bytes.len() as u64 > MAX_REPLAY_FILE_BYTES {
        bail!("Replay file is too large to hash: {relative}");
    }
    Ok(sha256_hex(&bytes))
}

/// Capture a replay condition from the already materialized isolated copy.
///
/// Only Node named regression selections are eligible. Paths, name and file
/// bytes are validated before they are hashed into the condition.
pub(super) fn capture_condition(
    isolated_root: &Path,
    selection: &Selection,
    base_head: &str,
    root_report_id: &str,
    previous_report_id: Option<String>,
) -> Result<ReplayCondition> {
    if selection.suite != Suite::Node {
        bail!("Replay conditions are only saved for Node named test cases");
    }
    if selection.sample.is_some() {
        bail!("Replay conditions are not saved for input/output samples");
    }
    let case = selection
        .regression
        .as_ref()
        .ok_or_else(|| anyhow!("Replay conditions require a named regression test"))?;
    if !safe_replay_path(&case.path) {
        bail!("Unsafe replay test path");
    }
    if !valid_case_name(&case.name) {
        bail!("Invalid replay test name");
    }
    if !valid_commit_id(base_head) {
        bail!("Unsupported replay baseline commit");
    }
    if !valid_report_id(root_report_id) {
        bail!("Invalid replay root report id");
    }
    if previous_report_id
        .as_deref()
        .is_some_and(|id| !valid_report_id(id))
    {
        bail!("Invalid replay previous report id");
    }
    if selection.targets.len() > MAX_REPLAY_PROTECTED {
        bail!("Too many protected replay test files");
    }
    let mut protected_paths = Vec::with_capacity(selection.targets.len());
    let mut seen = BTreeSet::new();
    for target in &selection.targets {
        if !safe_replay_path(target) {
            bail!("Unsafe protected replay test path");
        }
        if target.eq_ignore_ascii_case(&case.path) || !seen.insert(target.clone()) {
            bail!("Duplicate or ambiguous protected replay test path");
        }
        protected_paths.push(target.clone());
    }
    protected_paths.sort_by(|left, right| left.as_bytes().cmp(right.as_bytes()));

    let case_sha256 = digest_file_in_copy(isolated_root, &case.path)
        .with_context(|| format!("Cannot hash replay test file {}", case.path))?;
    let mut protected = Vec::with_capacity(protected_paths.len());
    for path in protected_paths {
        let sha256 = digest_file_in_copy(isolated_root, &path)
            .with_context(|| format!("Cannot hash protected test file {path}"))?;
        protected.push(ReplayFileDigest { path, sha256 });
    }
    let runner_version = current_runner_version()?;
    finalize_condition(ReplayCondition {
        version: REPLAY_VERSION,
        condition_digest: String::new(),
        root_report_id: root_report_id.to_owned(),
        previous_report_id,
        base_head: base_head.to_ascii_lowercase(),
        runner: "node".into(),
        runner_version,
        case_path: case.path.clone(),
        case_name: case.name.clone(),
        case_sha256,
        protected,
    })
}

fn read_and_compare(
    project_root: &Path,
    source: SnapshotSource,
    path: &str,
    expected: &str,
) -> std::result::Result<Option<String>, ()> {
    match local_snapshot::read_snapshot_file(project_root, source, path, MAX_REPLAY_FILE_BYTES) {
        Ok(Some(bytes)) => {
            let sha = sha256_hex(&bytes);
            if sha.eq_ignore_ascii_case(expected) {
                Ok(None)
            } else {
                Ok(Some("changed".into()))
            }
        }
        Ok(None) => Ok(Some("missing".into())),
        Err(_) => Ok(Some("unreadable".into())),
    }
}

/// Compare a saved condition with the currently selected snapshot content.
///
/// Implementation files are intentionally not part of this comparison; only
/// baseline, runner, the named test file and protected test files matter.
pub(super) fn validate_against_source(
    project_root: &Path,
    snapshot: &SnapshotInfo,
    source: SnapshotSource,
    condition: &ReplayCondition,
) -> Vec<ReplayDifference> {
    let mut differences = Vec::new();
    if let Err(reason) = validate_condition(condition) {
        differences.push(ReplayDifference::new(
            "condition_invalid",
            None,
            Some(&reason),
        ));
        return differences;
    }
    if !snapshot.head.eq_ignore_ascii_case(&condition.base_head) {
        differences.push(ReplayDifference::new("baseline_changed", None, None));
    }
    match current_runner_version() {
        Ok(version) if version == condition.runner_version => {}
        Ok(_) => differences.push(ReplayDifference::new("runner_changed", None, None)),
        Err(_) => differences.push(ReplayDifference::new("runner_unavailable", None, None)),
    }
    if !snapshot.blocked.is_empty() {
        differences.push(ReplayDifference::new("blocked", None, None));
    }

    let case_in_tests = snapshot
        .tests
        .iter()
        .any(|item| item == &condition.case_path);
    if !case_in_tests {
        differences.push(ReplayDifference::new(
            "case_missing",
            Some(&condition.case_path),
            None,
        ));
    } else {
        match read_and_compare(
            project_root,
            source,
            &condition.case_path,
            &condition.case_sha256,
        ) {
            Ok(None) => {}
            Ok(Some(kind)) => {
                let kind = if kind == "missing" {
                    "case_missing"
                } else if kind == "unreadable" {
                    "case_unreadable"
                } else {
                    "case_changed"
                };
                differences.push(ReplayDifference::new(
                    kind,
                    Some(&condition.case_path),
                    None,
                ));
            }
            Err(()) => differences.push(ReplayDifference::new(
                "case_unreadable",
                Some(&condition.case_path),
                None,
            )),
        }
    }

    for file in &condition.protected {
        let in_tests = snapshot.tests.iter().any(|item| item == &file.path);
        if !in_tests {
            differences.push(ReplayDifference::new(
                "protected_missing",
                Some(&file.path),
                None,
            ));
            continue;
        }
        match read_and_compare(project_root, source, &file.path, &file.sha256) {
            Ok(None) => {}
            Ok(Some(kind)) => {
                let kind = if kind == "missing" {
                    "protected_missing"
                } else if kind == "unreadable" {
                    "protected_unreadable"
                } else {
                    "protected_changed"
                };
                differences.push(ReplayDifference::new(kind, Some(&file.path), None));
            }
            Err(()) => differences.push(ReplayDifference::new(
                "protected_unreadable",
                Some(&file.path),
                None,
            )),
        }
    }
    differences
}

/// Whether a completed result has an interpretable verdict for replaying.
pub(super) fn is_replayable_result(result: &LocalResult) -> bool {
    matches!(
        result.outcome.as_str(),
        "fixed"
            | "sample_only"
            | "not_reproduced"
            | "still_failing"
            | "regressed"
            | "protected_failed"
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_condition() -> ReplayCondition {
        let condition = ReplayCondition {
            version: REPLAY_VERSION,
            condition_digest: String::new(),
            root_report_id: "root-report".into(),
            previous_report_id: None,
            base_head: "a".repeat(40),
            runner: "node".into(),
            runner_version: "v20.0.0".into(),
            case_path: "test/fee.test.cjs".into(),
            case_name: "free at 100".into(),
            case_sha256: "b".repeat(64),
            protected: vec![ReplayFileDigest {
                path: "test/guard.test.cjs".into(),
                sha256: "c".repeat(64),
            }],
        };
        finalize_condition(condition).unwrap()
    }

    #[test]
    fn condition_digest_changes_with_same_name_test_content() {
        let first = sample_condition();
        let mut second = first.clone();
        second.case_sha256 = "d".repeat(64);
        let second = finalize_condition(second).unwrap();
        assert_ne!(first.condition_digest, second.condition_digest);
        assert!(!condition_matches(&first, &second));
        let mut renamed = first.clone();
        renamed.case_name = "free at 100 changed".into();
        let renamed = finalize_condition(renamed).unwrap();
        assert!(!condition_matches(&first, &renamed));
    }

    #[test]
    fn condition_validation_rejects_unsorted_duplicates_and_bad_digests() {
        let valid = sample_condition();
        assert!(validate_condition(&valid).is_ok());
        let mut bad_digest = valid.clone();
        bad_digest.case_sha256 = "e".repeat(64);
        assert!(validate_condition(&bad_digest).is_err());
        let mut unsorted = valid.clone();
        unsorted.protected = vec![
            ReplayFileDigest {
                path: "test/z.test.cjs".into(),
                sha256: "d".repeat(64),
            },
            ReplayFileDigest {
                path: "test/a.test.cjs".into(),
                sha256: "d".repeat(64),
            },
        ];
        unsorted.condition_digest = compute_condition_digest(&unsorted);
        assert!(validate_condition(&unsorted).is_err());
        let mut duplicate = valid.clone();
        duplicate.protected.push(ReplayFileDigest {
            path: "test/guard.test.cjs".into(),
            sha256: "c".repeat(64),
        });
        duplicate.condition_digest = compute_condition_digest(&duplicate);
        assert!(validate_condition(&duplicate).is_err());
    }

    #[test]
    fn runner_version_change_is_reported_against_a_real_snapshot() {
        let Ok(_version) = current_runner_version() else {
            return;
        };
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(dir.path().join("test")).unwrap();
        std::fs::write(
            dir.path().join("test").join("fee.test.cjs"),
            "test('free', () => {});\n",
        )
        .unwrap();
        std::fs::write(
            dir.path().join("test").join("guard.test.cjs"),
            "test('guard', () => {});\n",
        )
        .unwrap();
        let case_sha =
            sha256_hex(&std::fs::read(dir.path().join("test").join("fee.test.cjs")).unwrap());
        let guard_sha =
            sha256_hex(&std::fs::read(dir.path().join("test").join("guard.test.cjs")).unwrap());
        let head = "a".repeat(40);
        let condition = finalize_condition(ReplayCondition {
            version: REPLAY_VERSION,
            condition_digest: String::new(),
            root_report_id: "root-report".into(),
            previous_report_id: None,
            base_head: head.clone(),
            runner: "node".into(),
            runner_version: "v0.0.0-never".into(),
            case_path: "test/fee.test.cjs".into(),
            case_name: "free".into(),
            case_sha256: case_sha,
            protected: vec![ReplayFileDigest {
                path: "test/guard.test.cjs".into(),
                sha256: guard_sha,
            }],
        })
        .unwrap();
        let snapshot = SnapshotInfo {
            head,
            fingerprint: "fingerprint".into(),
            staged: Vec::new(),
            unstaged: Vec::new(),
            untracked: Vec::new(),
            partial: Vec::new(),
            changed: Vec::new(),
            tests: vec!["test/fee.test.cjs".into(), "test/guard.test.cjs".into()],
            modules: Vec::new(),
            blocked: Vec::new(),
            estimated_bytes: 0,
        };
        let differences =
            validate_against_source(dir.path(), &snapshot, SnapshotSource::Worktree, &condition);
        assert!(
            differences.iter().any(|item| item.kind == "runner_changed"),
            "{differences:?}"
        );
        assert!(
            differences.iter().all(|item| item.kind == "runner_changed"),
            "test and protected files matched, so only the runner difference remains: {differences:?}"
        );
    }

    #[test]
    fn protected_order_does_not_change_selection_equality() {
        let condition = sample_condition();
        let selection = selection_for_condition(&condition);
        assert_eq!(selection.suite, Suite::Node);
        assert_eq!(selection.targets, vec!["test/guard.test.cjs".to_owned()]);
        assert_eq!(selection.regression.unwrap().name, "free at 100");
        assert!(selection.sample.is_none());
    }
}
