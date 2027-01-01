//! Before/after checks for the user's current working-tree snapshot.
//!
//! The source project is never modified. Callers materialize an independent
//! Git copy and invoke [`run`] against that disposable copy only. Node checks
//! reuse the 0.6 regression comparator and targeted runner; Cargo checks only
//! report the selected single `package:test` target. Every protective target
//! is checked individually and no fixed result is returned without passing
//! guards.

use std::collections::HashSet;
use std::ffi::OsString;
use std::fs;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use anyhow::{bail, Context, Result};
use serde::{Deserialize, Serialize};

use super::example_case;
use super::regression;
use super::targets::{RegressionSpec, VerificationSpec};
use super::{run_targeted_check, Suite};
use crate::workspace::local_snapshot::SnapshotInfo;

pub use super::example_case::Sample;

const MAX_TARGETS: usize = 64;
const MAX_TEST_BYTES: u64 = 4 * 1024 * 1024;
const MAX_SAMPLE_MODULE_BYTES: u64 = 4 * 1024 * 1024;

/// One named Node regression case from the working-tree snapshot.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct LocalCase {
    pub path: String,
    pub name: String,
}

/// Validated local check selection.
///
/// `targets` are protective targets (`Node` exact paths or one Cargo
/// `package:test`). `regression` and `sample` are mutually exclusive for Node
/// comparisons and absent for Cargo targeted checks.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct Selection {
    pub suite: Suite,
    pub targets: Vec<String>,
    #[serde(default)]
    pub regression: Option<LocalCase>,
    #[serde(default)]
    pub sample: Option<Sample>,
}

/// Bounded, non-sensitive result of one local check.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct LocalResult {
    pub outcome: String,
    pub before: String,
    pub after: String,
    pub protected_passed: Option<bool>,
    pub tests: u64,
    pub elapsed_ms: u64,
    pub detail: String,
}

/// Validate selection syntax and snapshot membership without starting a process.
pub fn validate(selection: &Selection, info: &SnapshotInfo) -> Result<()> {
    match selection.suite {
        Suite::Python => bail!("Local checks support only Node and Cargo projects"),
        Suite::Node => validate_node_selection(selection, info),
        Suite::Cargo => validate_cargo_selection(selection),
    }
}

fn validate_node_selection(selection: &Selection, info: &SnapshotInfo) -> Result<()> {
    if selection.regression.is_some() == selection.sample.is_some() {
        bail!("Select exactly one local regression case or input sample");
    }
    if selection.targets.len() > MAX_TARGETS {
        bail!("Too many local protective targets (maximum {MAX_TARGETS})");
    }
    let mut seen = HashSet::new();
    for target in &selection.targets {
        validate_node_target_syntax(target)?;
        if !seen.insert(path_key(target)) {
            bail!("Duplicate local protective target: {target}");
        }
        if !list_contains(&info.tests, target) {
            bail!("Protective target is not an available Node test: {target}");
        }
    }
    if let Some(case) = &selection.regression {
        // A file cannot be both the case under comparison and its own
        // protective guard: that would let a passing case vouch for itself and
        // report an unearned protected_passed=true.
        if selection
            .targets
            .iter()
            .any(|target| same_path(target, &case.path))
        {
            bail!(
                "The regression test file cannot also be a protective target: {}",
                case.path
            );
        }
        let spec = comparison_spec(&case.path, &case.name, false);
        spec.validate(Suite::Node)
            .context("Invalid local regression case")?;
        if !list_contains(&info.tests, &case.path) {
            bail!(
                "Regression test file is not an available Node test: {}",
                case.path
            );
        }
    }
    if let Some(sample) = &selection.sample {
        example_case::validate(sample)?;
        if !list_contains(&info.modules, &sample.module) {
            bail!(
                "Sample module is not an available .cjs file: {}",
                sample.module
            );
        }
    }
    Ok(())
}

fn validate_cargo_selection(selection: &Selection) -> Result<()> {
    if selection.regression.is_some() || selection.sample.is_some() {
        bail!("Cargo local checks support targeted verification only");
    }
    let spec = VerificationSpec {
        scope: "targeted".into(),
        targets: selection.targets.clone(),
        regression: None,
        reason: "Local Cargo target".into(),
    };
    spec.validate(Suite::Cargo)
}

fn validate_node_target_syntax(target: &str) -> Result<()> {
    let spec = VerificationSpec {
        scope: "targeted".into(),
        targets: vec![target.to_owned()],
        regression: None,
        reason: "Local protective target".into(),
    };
    spec.validate(Suite::Node)
}

fn path_key(path: &str) -> String {
    let normalized = normalize_relative(path);
    if cfg!(windows) {
        normalized.to_lowercase()
    } else {
        normalized
    }
}

fn normalize_relative(path: &str) -> String {
    let mut normalized = path.replace('\\', "/");
    while let Some(rest) = normalized.strip_prefix("./") {
        normalized = rest.to_owned();
    }
    normalized
}

fn same_path(left: &str, right: &str) -> bool {
    if cfg!(windows) {
        normalize_relative(left).eq_ignore_ascii_case(&normalize_relative(right))
    } else {
        normalize_relative(left) == normalize_relative(right)
    }
}

fn list_contains(list: &[String], path: &str) -> bool {
    list.iter().any(|item| same_path(item, path))
}

fn comparison_spec(path: &str, name: &str, new_file: bool) -> VerificationSpec {
    VerificationSpec {
        scope: "targeted".into(),
        targets: vec![path.to_owned()],
        regression: Some(RegressionSpec {
            case_id: "local-check".into(),
            worker_id: "local-check".into(),
            expected: "Local check comparison".into(),
            path: path.to_owned(),
            name: name.to_owned(),
            new_file,
        }),
        reason: "Local check comparison".into(),
    }
}

/// Run one local check on an already materialized independent Git copy.
///
/// `root` must be the disposable copy, never the user's source project.
pub async fn run(
    root: &Path,
    info: &SnapshotInfo,
    selection: &Selection,
    timeout: Duration,
) -> Result<LocalResult> {
    let started = Instant::now();
    let deadline = started + timeout;
    validate(selection, info)?;
    let root = fs::canonicalize(root).context("Local check copy is unavailable")?;
    let meta = fs::symlink_metadata(&root).context("Cannot inspect local check copy")?;
    if crate::workspace::is_link_metadata(&meta) || !meta.is_dir() {
        bail!("Local check copy must be a real directory");
    }
    let current_head = head_commit(&root)?;
    if !current_head.eq_ignore_ascii_case(&info.head) {
        return Ok(result_with(
            "inconclusive",
            "not_run",
            "not_run",
            None,
            0,
            started,
            "The local check copy does not match the inspected HEAD revision.",
        ));
    }
    let changes = working_changes(&root)?;
    match selection.suite {
        Suite::Node => run_node(&root, selection, &changes, deadline, started).await,
        Suite::Cargo => run_cargo(&root, selection, &changes, deadline, started).await,
        Suite::Python => bail!("Local checks support only Node and Cargo projects"),
    }
}

async fn run_node(
    root: &Path,
    selection: &Selection,
    changes: &WorkingChanges,
    deadline: Instant,
    started: Instant,
) -> Result<LocalResult> {
    for target in &selection.targets {
        if !guard_unchanged_original(root, target) {
            return Ok(result_with(
                "protected_failed",
                "not_run",
                "not_run",
                Some(false),
                0,
                started,
                format!(
                    "A protective test is missing or differs from the base revision: {target}."
                ),
            ));
        }
    }
    let regression_plan = if let Some(case) = &selection.regression {
        match precheck_regression(root, case, changes) {
            RegressionCheck::Ready { new_file } => Some((case, new_file)),
            RegressionCheck::Inconclusive(detail) => {
                return Ok(result_with(
                    "inconclusive",
                    "not_run",
                    "not_run",
                    None,
                    0,
                    started,
                    detail,
                ))
            }
        }
    } else {
        None
    };
    let regression_path = selection.regression.as_ref().map(|case| case.path.as_str());
    match changed_preexisting_test(root, changes, Suite::Node, regression_path) {
        Ok(Some(path)) => {
            return Ok(result_with(
                "protected_failed",
                "not_run",
                "not_run",
                Some(false),
                0,
                started,
                format!("A pre-existing test file differs from the base revision: {path}."),
            ))
        }
        Ok(None) => {}
        Err(_) => {
            return Ok(result_with(
                "protected_failed",
                "not_run",
                "not_run",
                Some(false),
                0,
                started,
                "Pre-existing test files could not be verified against the base revision.",
            ))
        }
    }
    if !has_source_delta(&changes.all, Suite::Node) {
        return Ok(result_with(
            "inconclusive",
            "not_run",
            "not_run",
            None,
            0,
            started,
            "No source file changes relative to HEAD; nothing to verify.",
        ));
    }
    if let Some(sample) = &selection.sample {
        if !sample_module_available(root, &sample.module) {
            return Ok(result_with(
                "inconclusive",
                "not_run",
                "not_run",
                None,
                0,
                started,
                "The sample module must exist as a regular .cjs file in both the base revision and the current snapshot.",
            ));
        }
    }
    let Some(limit) = remaining(deadline) else {
        return Ok(result_with(
            "inconclusive",
            "not_run",
            "not_run",
            None,
            0,
            started,
            "The local check timed out before the comparison started.",
        ));
    };
    let mut cleanup_note = String::new();
    let report = if let Some(sample) = &selection.sample {
        let source = example_case::harness_source(sample)?;
        let (relative, file) = write_sample_harness(root, &source)?;
        let spec = comparison_spec(&relative, example_case::CASE_NAME, true);
        let outcome = regression::compare(root, &spec, limit).await;
        let removed = file.remove();
        let report = outcome?;
        if !removed {
            cleanup_note = " The temporary sample file could not be removed from the copy.".into();
        }
        report
    } else {
        let (case, new_file) = regression_plan.context("Regression selection is missing")?;
        let spec = comparison_spec(&case.path, &case.name, new_file);
        regression::compare(root, &spec, limit).await?
    };
    let before = status_label(&report.before);
    let after = status_label(&report.after);
    let compared = match report.outcome.as_str() {
        "fixed" if before == "assertion_failed" && after == "passed" => "fixed",
        "not_reproduced" => "not_reproduced",
        "still_failing" => "still_failing",
        "regressed" => "regressed",
        _ => "inconclusive",
    };
    let case_tests: u64 = if after == "passed" || after == "assertion_failed" {
        1
    } else {
        0
    };
    let (guard_tests, failed_guard) = run_guards(root, &selection.targets, deadline).await;
    let tests = case_tests.saturating_add(guard_tests);
    if let Some(target) = failed_guard {
        return Ok(result_with(
            "protected_failed",
            &before,
            &after,
            Some(false),
            tests,
            started,
            format!("A protective test failed or could not run: {target}.{cleanup_note}"),
        ));
    }
    let has_guards = !selection.targets.is_empty();
    let protected_passed = if has_guards { Some(true) } else { None };
    let (outcome, mut detail) = match compared {
        "fixed" if has_guards => (
            "fixed",
            "The case failed on the base revision and passed on the candidate, and all protective tests passed."
                .to_string(),
        ),
        "fixed" => (
            "sample_only",
            "The case failed on the base revision and passed on the candidate; no protective tests were selected, so only this case is verified."
                .to_string(),
        ),
        "not_reproduced" => (
            "not_reproduced",
            "The case passed on both the base revision and the candidate; the issue is not reproduced."
                .to_string(),
        ),
        "still_failing" => (
            "still_failing",
            "The case failed on both the base revision and the candidate.".to_string(),
        ),
        "regressed" => (
            "regressed",
            "The case passed on the base revision but failed on the candidate.".to_string(),
        ),
        _ => (
            "inconclusive",
            "The comparison was inconclusive; the case could not be evaluated on both revisions."
                .to_string(),
        ),
    };
    detail.push_str(&cleanup_note);
    Ok(result_with(
        outcome,
        &before,
        &after,
        protected_passed,
        tests,
        started,
        detail,
    ))
}

async fn run_cargo(
    root: &Path,
    selection: &Selection,
    changes: &WorkingChanges,
    deadline: Instant,
    started: Instant,
) -> Result<LocalResult> {
    match changed_preexisting_test(root, changes, Suite::Cargo, None) {
        Ok(Some(path)) => {
            return Ok(result_with(
                "protected_failed",
                "not_run",
                "not_run",
                Some(false),
                0,
                started,
                format!("A pre-existing test file differs from the base revision: {path}."),
            ))
        }
        Ok(None) => {}
        Err(_) => {
            return Ok(result_with(
                "protected_failed",
                "not_run",
                "not_run",
                Some(false),
                0,
                started,
                "Pre-existing test files could not be verified against the base revision.",
            ))
        }
    }
    if !has_source_delta(&changes.all, Suite::Cargo) {
        return Ok(result_with(
            "inconclusive",
            "not_run",
            "not_run",
            None,
            0,
            started,
            "No source file changes relative to HEAD; nothing to verify.",
        ));
    }
    let Some(limit) = remaining(deadline) else {
        return Ok(result_with(
            "target_failed",
            "not_run",
            "unknown",
            Some(false),
            0,
            started,
            "The selected Cargo target timed out before it could start.",
        ));
    };
    let spec = VerificationSpec {
        scope: "targeted".into(),
        targets: selection.targets.clone(),
        regression: None,
        reason: "Local Cargo target".into(),
    };
    match run_targeted_check(root, Suite::Cargo, limit, &spec).await {
        Ok(check) => {
            let passed = check.passed && check.tests > 0;
            let after = if passed {
                "passed"
            } else if check.diagnostic.failed.unwrap_or(0) > 0 {
                "assertion_failed"
            } else {
                "unknown"
            };
            let (outcome, detail) = if passed {
                (
                    "target_passed",
                    "The selected Cargo target passed.".to_string(),
                )
            } else {
                (
                    "target_failed",
                    "The selected Cargo target failed.".to_string(),
                )
            };
            Ok(result_with(
                outcome,
                "not_run",
                after,
                Some(passed),
                check.tests,
                started,
                detail,
            ))
        }
        Err(_) => Ok(result_with(
            "target_failed",
            "not_run",
            "unknown",
            Some(false),
            0,
            started,
            "The selected Cargo target could not be run.",
        )),
    }
}

async fn run_guards(root: &Path, targets: &[String], deadline: Instant) -> (u64, Option<String>) {
    let mut tests = 0u64;
    for target in targets {
        let Some(limit) = remaining(deadline) else {
            return (tests, Some(target.clone()));
        };
        let spec = VerificationSpec {
            scope: "targeted".into(),
            targets: vec![target.clone()],
            regression: None,
            reason: "Local protective check".into(),
        };
        match run_targeted_check(root, Suite::Node, limit, &spec).await {
            Ok(check) if check.passed && check.tests > 0 => {
                tests = tests.saturating_add(check.tests);
            }
            _ => return (tests, Some(target.clone())),
        }
    }
    (tests, None)
}

enum RegressionCheck {
    Ready { new_file: bool },
    Inconclusive(String),
}

fn precheck_regression(root: &Path, case: &LocalCase, changes: &WorkingChanges) -> RegressionCheck {
    let disk = match read_regular_file_bounded(root, &case.path, MAX_TEST_BYTES) {
        Ok(Some(bytes)) => bytes,
        Ok(None) => {
            return RegressionCheck::Inconclusive(
                "The regression test file is missing from the current snapshot.".into(),
            )
        }
        Err(_) => {
            return RegressionCheck::Inconclusive(
                "The regression test file is unavailable in the current snapshot.".into(),
            )
        }
    };
    let head_object = match head_blob_object(root, &case.path) {
        Ok(value) => value,
        Err(_) => {
            return RegressionCheck::Inconclusive(
                "The base revision regression test could not be inspected.".into(),
            )
        }
    };
    match head_object {
        None => {
            if !list_contains(&changes.all, &case.path) {
                return RegressionCheck::Inconclusive(
                    "The new regression test file is not part of the candidate changes.".into(),
                );
            }
            RegressionCheck::Ready { new_file: true }
        }
        Some(_) => {
            let head =
                match head_blob(root, &case.path, MAX_TEST_BYTES) {
                    Ok(Some(bytes)) => bytes,
                    Ok(None) => return RegressionCheck::Inconclusive(
                        "The existing regression test is not a regular file in the base revision."
                            .into(),
                    ),
                    Err(_) => return RegressionCheck::Inconclusive(
                        "The existing regression test could not be read from the base revision."
                            .into(),
                    ),
                };
            if same_test_bytes(&head, &disk) {
                RegressionCheck::Ready { new_file: false }
            } else {
                RegressionCheck::Inconclusive(
                    "The existing regression test was modified relative to the base revision; choose an unmodified test or a sample."
                        .into(),
                )
            }
        }
    }
}

fn guard_unchanged_original(root: &Path, target: &str) -> bool {
    let disk = match read_regular_file_bounded(root, target, MAX_TEST_BYTES) {
        Ok(Some(bytes)) => bytes,
        _ => return false,
    };
    let head = match head_blob(root, target, MAX_TEST_BYTES) {
        Ok(Some(bytes)) => bytes,
        _ => return false,
    };
    same_test_bytes(&head, &disk)
}

fn sample_module_available(root: &Path, module: &str) -> bool {
    if !matches!(
        read_regular_file_bounded(root, module, MAX_SAMPLE_MODULE_BYTES),
        Ok(Some(_))
    ) {
        return false;
    }
    match head_blob_object(root, module) {
        Ok(Some(object)) => head_blob_size(root, &object)
            .map(|size| size <= MAX_SAMPLE_MODULE_BYTES)
            .unwrap_or(false),
        _ => false,
    }
}

/// Compare test contents while ignoring checkout line-ending conversion.
fn same_test_bytes(base: &[u8], candidate: &[u8]) -> bool {
    if base == candidate {
        return true;
    }
    let normalize = |data: &[u8]| {
        let mut output = Vec::with_capacity(data.len());
        let mut index = 0usize;
        while index < data.len() {
            if data[index] == b'\r' && index + 1 < data.len() && data[index + 1] == b'\n' {
                output.push(b'\n');
                index += 2;
            } else {
                output.push(data[index]);
                index += 1;
            }
        }
        output
    };
    normalize(base) == normalize(candidate)
}

struct WorkingChanges {
    /// All changed paths including tracked changes and untracked files.
    all: Vec<String>,
}

fn working_changes(root: &Path) -> Result<WorkingChanges> {
    let changes = crate::workspace::git::local_changes(root)
        .map_err(|error| anyhow::anyhow!("{error}"))
        .context("Cannot inspect working tree changes in the local check copy")?;
    let mut all: Vec<String> = changes
        .staged
        .into_iter()
        .chain(changes.unstaged)
        .chain(changes.untracked)
        .map(|path| normalize_relative(&path))
        .collect();
    all.sort();
    all.dedup();
    Ok(WorkingChanges { all })
}

fn has_source_delta(changed: &[String], suite: Suite) -> bool {
    changed.iter().any(|path| {
        let path = normalize_relative(path);
        crate::workspace::patch::exclusion_for(&path).is_none()
            && !crate::workspace::patch::is_protected_test_path(&path, suite)
    })
}

fn changed_preexisting_test(
    root: &Path,
    changes: &WorkingChanges,
    suite: Suite,
    skip: Option<&str>,
) -> Result<Option<String>> {
    for path in &changes.all {
        if skip.is_some_and(|skipped| same_path(skipped, path)) {
            continue;
        }
        if !crate::workspace::patch::is_protected_test_path(path, suite) {
            continue;
        }
        if head_blob_object(root, path)?.is_some() {
            return Ok(Some(path.clone()));
        }
    }
    Ok(None)
}

fn head_commit(root: &Path) -> Result<String> {
    let output =
        crate::workspace::git::run_git(root, &["rev-parse", "--verify", "HEAD^{commit}"], &[])
            .map_err(|error| anyhow::anyhow!("{error}"))
            .context("Cannot resolve the HEAD commit of the local check copy")?;
    if !output.success {
        bail!("Cannot resolve the HEAD commit of the local check copy");
    }
    let head = output.stdout_text().trim().to_string();
    let valid =
        (head.len() == 40 || head.len() == 64) && head.bytes().all(|byte| byte.is_ascii_hexdigit());
    if !valid {
        bail!("Unsupported Git commit identifier in the local check copy");
    }
    Ok(head)
}

fn head_blob_object(root: &Path, relative: &str) -> Result<Option<String>> {
    let args = vec![
        OsString::from("ls-tree"),
        OsString::from("-z"),
        OsString::from("HEAD"),
        OsString::from("--"),
        crate::workspace::git::literal_pathspec(relative),
    ];
    let output = crate::workspace::git::run_git_os(root, &args, &[])
        .map_err(|error| anyhow::anyhow!("{error}"))
        .context("Cannot inspect the base revision")?;
    if !output.success {
        bail!("Cannot inspect base revision files");
    }
    let entries: Vec<&[u8]> = output
        .stdout
        .split(|byte| *byte == 0)
        .filter(|entry| !entry.is_empty())
        .collect();
    if entries.is_empty() {
        return Ok(None);
    }
    if entries.len() != 1 {
        bail!("Ambiguous base revision entry for {relative}");
    }
    let entry = entries[0];
    let tab = entry
        .iter()
        .position(|byte| *byte == b'\t')
        .context("Unexpected git ls-tree output")?;
    let header = std::str::from_utf8(&entry[..tab]).context("Invalid git ls-tree header")?;
    let mut parts = header.split_whitespace();
    let mode = parts.next().unwrap_or("");
    let kind = parts.next().unwrap_or("");
    let object = parts.next().unwrap_or("");
    if kind != "blob" || !matches!(mode, "100644" | "100755") {
        return Ok(None);
    }
    let valid = (object.len() == 40 || object.len() == 64)
        && object.bytes().all(|byte| byte.is_ascii_hexdigit());
    if !valid {
        bail!("Unexpected Git object identifier for {relative}");
    }
    Ok(Some(object.to_owned()))
}

fn head_blob_size(root: &Path, object: &str) -> Result<u64> {
    let args = vec![
        OsString::from("cat-file"),
        OsString::from("-s"),
        OsString::from(object),
    ];
    let output = crate::workspace::git::run_git_os(root, &args, &[])
        .map_err(|error| anyhow::anyhow!("{error}"))
        .context("Cannot inspect base revision object size")?;
    if !output.success {
        bail!("Cannot inspect base revision object size");
    }
    output
        .stdout_text()
        .trim()
        .parse::<u64>()
        .context("Unexpected base revision object size")
}

fn head_blob(root: &Path, relative: &str, max: u64) -> Result<Option<Vec<u8>>> {
    let Some(object) = head_blob_object(root, relative)? else {
        return Ok(None);
    };
    if head_blob_size(root, &object)? > max {
        bail!("Base revision file is too large: {relative}");
    }
    let args = vec![
        OsString::from("cat-file"),
        OsString::from("blob"),
        OsString::from(&object),
    ];
    let output = crate::workspace::git::run_git_os(root, &args, &[])
        .map_err(|error| anyhow::anyhow!("{error}"))
        .context("Cannot read the base revision file")?;
    if !output.success {
        bail!("Cannot read base revision file: {relative}");
    }
    if output.stdout.len() as u64 > max {
        bail!("Base revision file is too large: {relative}");
    }
    Ok(Some(output.stdout))
}

fn read_regular_file_bounded(root: &Path, relative: &str, max: u64) -> Result<Option<Vec<u8>>> {
    let root_canonical = fs::canonicalize(root).context("Local check copy is unavailable")?;
    let parts: Vec<&str> = relative.split('/').collect();
    let mut cursor = root.to_path_buf();
    for (index, part) in parts.iter().enumerate() {
        cursor.push(part);
        let is_last = index + 1 == parts.len();
        match fs::symlink_metadata(&cursor) {
            Ok(meta) => {
                if crate::workspace::is_link_metadata(&meta) {
                    bail!("Path must not be a symbolic link or junction: {relative}");
                }
                if is_last {
                    if !meta.is_file() {
                        return Ok(None);
                    }
                    if meta.len() > max {
                        bail!("File is too large: {relative}");
                    }
                } else if !meta.is_dir() {
                    return Ok(None);
                }
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(error) => {
                return Err(error).with_context(|| format!("Cannot inspect file: {relative}"))
            }
        }
    }
    let canonical = fs::canonicalize(&cursor).context("Cannot resolve selected file")?;
    if !canonical.starts_with(&root_canonical) {
        bail!("Path resolves outside the project: {relative}");
    }
    let mut bytes = Vec::new();
    fs::File::open(&cursor)?
        .take(max + 1)
        .read_to_end(&mut bytes)?;
    if bytes.len() as u64 > max {
        bail!("File is too large: {relative}");
    }
    Ok(Some(bytes))
}

struct TemporaryFile {
    path: PathBuf,
    active: bool,
}

impl TemporaryFile {
    fn remove(mut self) -> bool {
        self.active = false;
        match fs::remove_file(&self.path) {
            Ok(()) => true,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => true,
            Err(_) => false,
        }
    }
}

impl Drop for TemporaryFile {
    fn drop(&mut self) {
        if self.active {
            self.active = false;
            let _ = fs::remove_file(&self.path);
        }
    }
}

fn write_sample_harness(root: &Path, source: &str) -> Result<(String, TemporaryFile)> {
    for _ in 0..8 {
        let name = example_case::temporary_file_name();
        if head_blob_object(root, &name)
            .map(|value| value.is_some())
            .unwrap_or(true)
        {
            continue;
        }
        let path = root.join(&name);
        if fs::symlink_metadata(&path).is_ok() {
            continue;
        }
        let mut file = match fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&path)
        {
            Ok(file) => file,
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(error) => return Err(error).context("Cannot create the temporary sample harness"),
        };
        if let Err(error) = file
            .write_all(source.as_bytes())
            .and_then(|_| file.sync_all())
        {
            drop(file);
            let _ = fs::remove_file(&path);
            return Err(error).context("Cannot write the temporary sample harness");
        }
        return Ok((name, TemporaryFile { path, active: true }));
    }
    bail!("Cannot allocate a unique temporary sample file name")
}

fn remaining(deadline: Instant) -> Option<Duration> {
    deadline
        .checked_duration_since(Instant::now())
        .filter(|duration| !duration.is_zero())
}

fn status_label(value: &str) -> String {
    match value {
        "passed" | "assertion_failed" | "not_run" | "unknown" => value.to_owned(),
        _ => "unknown".to_owned(),
    }
}

fn result_with(
    outcome: &str,
    before: &str,
    after: &str,
    protected_passed: Option<bool>,
    tests: u64,
    started: Instant,
    detail: impl Into<String>,
) -> LocalResult {
    LocalResult {
        outcome: outcome.to_owned(),
        before: status_label(before),
        after: status_label(after),
        protected_passed,
        tests,
        elapsed_ms: started.elapsed().as_millis() as u64,
        detail: detail.into(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::process::Command;

    fn git(dir: &Path, args: &[&str]) -> String {
        let output = Command::new("git")
            .arg("-C")
            .arg(dir)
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
        String::from_utf8_lossy(&output.stdout).trim().to_string()
    }

    fn tools_available() -> bool {
        let node = super::super::executable("node").is_ok();
        let git = Command::new("git")
            .arg("--version")
            .output()
            .map(|output| output.status.success())
            .unwrap_or(false);
        node && git
    }

    fn write_file(root: &Path, relative: &str, content: &str) {
        let path = root.join(relative);
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).unwrap();
        }
        fs::write(path, content).unwrap();
    }

    fn init_repo(files: &[(&str, &str)]) -> tempfile::TempDir {
        let dir = tempfile::tempdir().unwrap();
        git(dir.path(), &["init", "-q", "-b", "main"]);
        git(dir.path(), &["config", "user.name", "Test"]);
        git(dir.path(), &["config", "user.email", "test@example.com"]);
        git(dir.path(), &["config", "commit.gpgsign", "false"]);
        git(dir.path(), &["config", "core.autocrlf", "false"]);
        for (relative, content) in files {
            write_file(dir.path(), relative, content);
        }
        git(dir.path(), &["add", "-A"]);
        git(dir.path(), &["commit", "-q", "-m", "base"]);
        dir
    }

    fn shipping(operator: &str) -> String {
        format!(
            "'use strict';\nfunction shipping(total) {{\n  return total {operator} 100 ? 0 : 5;\n}}\nmodule.exports = {{ shipping }};\n"
        )
    }

    fn case_test(amount: i64, expected: i64, name: &str, import: &str) -> String {
        format!(
            "'use strict';\nconst test = require('node:test');\nconst assert = require('node:assert/strict');\nconst {{ shipping }} = require('{import}');\ntest('{name}', () => {{\n  assert.equal(shipping({amount}), {expected});\n}});\n"
        )
    }

    fn node_selection(targets: &[&str], regression: Option<(&str, &str)>) -> Selection {
        Selection {
            suite: Suite::Node,
            targets: targets.iter().map(|target| target.to_string()).collect(),
            regression: regression.map(|(path, name)| LocalCase {
                path: path.to_string(),
                name: name.to_string(),
            }),
            sample: None,
        }
    }

    fn sample_selection(
        module: &str,
        export: &str,
        args: serde_json::Value,
        expected: serde_json::Value,
    ) -> Selection {
        Selection {
            suite: Suite::Node,
            targets: Vec::new(),
            regression: None,
            sample: Some(Sample {
                module: module.to_string(),
                export: export.to_string(),
                args,
                expected,
            }),
        }
    }

    async fn run_copy(repo: &Path, selection: Selection) -> (LocalResult, tempfile::TempDir) {
        let info = crate::workspace::local_snapshot::inspect(repo).expect("inspect fixture");
        let parent = tempfile::tempdir().unwrap();
        let dest = parent.path().join("copy");
        crate::workspace::local_snapshot::materialize(repo, &info, &dest)
            .expect("materialize fixture");
        let result = run(&dest, &info, &selection, Duration::from_secs(30))
            .await
            .expect("local check should complete");
        (result, parent)
    }

    #[test]
    fn validation_requires_xor_and_snapshot_membership() {
        let info = SnapshotInfo {
            head: "a".repeat(40),
            fingerprint: "fingerprint".into(),
            staged: Vec::new(),
            unstaged: Vec::new(),
            untracked: Vec::new(),
            partial: Vec::new(),
            changed: Vec::new(),
            tests: vec!["test/a.test.cjs".into(), "test/b.test.cjs".into()],
            modules: vec!["shipping.cjs".into()],
            blocked: Vec::new(),
            estimated_bytes: 0,
        };
        assert!(validate(
            &node_selection(&["test/b.test.cjs"], Some(("test/a.test.cjs", "case"))),
            &info
        )
        .is_ok());
        // The regression case file must not double as its own protective guard.
        assert!(validate(
            &node_selection(&["test/a.test.cjs"], Some(("test/a.test.cjs", "case"))),
            &info
        )
        .is_err());
        #[cfg(windows)]
        assert!(validate(
            &node_selection(&["test/a.test.cjs"], Some(("TEST/a.test.cjs", "case"))),
            &info
        )
        .is_err());
        let none = node_selection(&[], None);
        assert!(validate(&none, &info).is_err());
        let mut both = node_selection(&[], Some(("test/a.test.cjs", "case")));
        both.sample = Some(Sample {
            module: "shipping.cjs".into(),
            export: "shipping".into(),
            args: json!([100]),
            expected: json!(0),
        });
        assert!(validate(&both, &info).is_err());
        assert!(validate(
            &node_selection(
                &["test/missing.test.cjs"],
                Some(("test/a.test.cjs", "case"))
            ),
            &info
        )
        .is_err());
        assert!(validate(
            &node_selection(&["src/app.js"], Some(("test/a.test.cjs", "case"))),
            &info
        )
        .is_err());
        assert!(validate(
            &sample_selection("shipping.cjs", "shipping", json!([100]), json!(0)),
            &info
        )
        .is_ok());
        assert!(validate(
            &sample_selection("missing.cjs", "shipping", json!([100]), json!(0)),
            &info
        )
        .is_err());
        assert!(validate(
            &sample_selection("shipping.cjs", "shipping", json!(100), json!(0)),
            &info
        )
        .is_err());
        let cargo = Selection {
            suite: Suite::Cargo,
            targets: vec!["shipping:threshold".into()],
            regression: None,
            sample: None,
        };
        assert!(validate(&cargo, &info).is_ok());
        let mut cargo_two = cargo.clone();
        cargo_two.targets = vec!["shipping:threshold".into(), "billing:billing".into()];
        assert!(validate(&cargo_two, &info).is_err());
        let mut cargo_regression = cargo;
        cargo_regression.regression = Some(LocalCase {
            path: "test/a.test.cjs".into(),
            name: "case".into(),
        });
        assert!(validate(&cargo_regression, &info).is_err());
    }

    #[tokio::test]
    async fn fixed_regression_with_passing_guard_is_fixed() {
        if !tools_available() {
            return;
        }
        let repo = init_repo(&[
            ("shipping.cjs", &shipping(">")),
            (
                "test/shipping.test.cjs",
                &case_test(99, 5, "orders below 100 pay shipping", "../shipping.cjs"),
            ),
        ]);
        write_file(repo.path(), "shipping.cjs", &shipping(">="));
        write_file(
            repo.path(),
            "test/free.test.cjs",
            &case_test(100, 0, "orders of 100 ship free", "../shipping.cjs"),
        );
        let (result, _parent) = run_copy(
            repo.path(),
            node_selection(
                &["test/shipping.test.cjs"],
                Some(("test/free.test.cjs", "orders of 100 ship free")),
            ),
        )
        .await;
        assert_eq!(result.outcome, "fixed", "{}", result.detail);
        assert_eq!(result.before, "assertion_failed");
        assert_eq!(result.after, "passed");
        assert_eq!(result.protected_passed, Some(true));
        assert!(result.tests >= 2, "{}", result.tests);
        assert!(!result.detail.contains("shipping.cjs"), "{}", result.detail);
    }

    #[tokio::test]
    async fn wrong_101_case_is_not_reproduced_and_no_guards_never_fixed() {
        if !tools_available() {
            return;
        }
        let repo = init_repo(&[("shipping.cjs", &shipping(">"))]);
        write_file(repo.path(), "shipping.cjs", &shipping(">="));
        write_file(
            repo.path(),
            "test/free.test.cjs",
            &case_test(101, 0, "orders over 100 ship free", "../shipping.cjs"),
        );
        let (result, _parent) = run_copy(
            repo.path(),
            node_selection(
                &[],
                Some(("test/free.test.cjs", "orders over 100 ship free")),
            ),
        )
        .await;
        assert_eq!(result.outcome, "not_reproduced", "{}", result.detail);
        assert_eq!(result.before, "passed");
        assert_eq!(result.after, "passed");
        assert_eq!(result.protected_passed, None);
    }

    #[tokio::test]
    async fn fixed_without_guards_is_only_sample_evidence() {
        if !tools_available() {
            return;
        }
        let repo = init_repo(&[("shipping.cjs", &shipping(">"))]);
        write_file(repo.path(), "shipping.cjs", &shipping(">="));
        write_file(
            repo.path(),
            "test/free.test.cjs",
            &case_test(100, 0, "orders of 100 ship free", "../shipping.cjs"),
        );
        let (result, _parent) = run_copy(
            repo.path(),
            node_selection(&[], Some(("test/free.test.cjs", "orders of 100 ship free"))),
        )
        .await;
        assert_eq!(result.outcome, "sample_only", "{}", result.detail);
        assert_eq!(result.before, "assertion_failed");
        assert_eq!(result.after, "passed");
        assert_eq!(result.protected_passed, None);
    }

    #[tokio::test]
    async fn failing_guard_is_protected_failed_even_when_case_is_fixed() {
        if !tools_available() {
            return;
        }
        let repo = init_repo(&[
            ("shipping.cjs", &shipping(">")),
            (
                "test/shipping.test.cjs",
                &case_test(99, 5, "orders below 100 pay shipping", "../shipping.cjs"),
            ),
        ]);
        write_file(
            repo.path(),
            "shipping.cjs",
            "'use strict';\nfunction shipping() {\n  return 0;\n}\nmodule.exports = { shipping };\n",
        );
        write_file(
            repo.path(),
            "test/free.test.cjs",
            &case_test(100, 0, "orders of 100 ship free", "../shipping.cjs"),
        );
        let (result, _parent) = run_copy(
            repo.path(),
            node_selection(
                &["test/shipping.test.cjs"],
                Some(("test/free.test.cjs", "orders of 100 ship free")),
            ),
        )
        .await;
        assert_eq!(result.outcome, "protected_failed", "{}", result.detail);
        assert_eq!(result.before, "assertion_failed");
        assert_eq!(result.after, "passed");
        assert_eq!(result.protected_passed, Some(false));
    }

    #[tokio::test]
    async fn modified_existing_regression_and_guard_tests_fail_closed() {
        if !tools_available() {
            return;
        }
        let repo = init_repo(&[
            ("shipping.cjs", &shipping(">")),
            (
                "test/shipping.test.cjs",
                &case_test(99, 5, "orders below 100 pay shipping", "../shipping.cjs"),
            ),
        ]);
        write_file(repo.path(), "shipping.cjs", &shipping(">="));
        write_file(
            repo.path(),
            "test/free.test.cjs",
            &case_test(100, 0, "orders of 100 ship free", "../shipping.cjs"),
        );
        // Modify the pre-existing guard test; it must not be trusted.
        write_file(
            repo.path(),
            "test/shipping.test.cjs",
            &format!(
                "// weakened\n{}",
                case_test(99, 5, "orders below 100 pay shipping", "../shipping.cjs")
            ),
        );
        let (result, _parent) = run_copy(
            repo.path(),
            node_selection(
                &["test/shipping.test.cjs"],
                Some(("test/free.test.cjs", "orders of 100 ship free")),
            ),
        )
        .await;
        assert_eq!(result.outcome, "protected_failed", "{}", result.detail);
        assert_eq!(result.before, "not_run");
        assert_eq!(result.protected_passed, Some(false));

        // A modified existing regression test is never reproduction evidence.
        let repo = init_repo(&[
            ("shipping.cjs", &shipping(">")),
            (
                "test/free.test.cjs",
                &case_test(100, 0, "orders of 100 ship free", "../shipping.cjs"),
            ),
        ]);
        write_file(repo.path(), "shipping.cjs", &shipping(">="));
        write_file(
            repo.path(),
            "test/free.test.cjs",
            &format!(
                "// edited\n{}",
                case_test(100, 0, "orders of 100 ship free", "../shipping.cjs")
            ),
        );
        let (result, _parent) = run_copy(
            repo.path(),
            node_selection(&[], Some(("test/free.test.cjs", "orders of 100 ship free"))),
        )
        .await;
        assert_eq!(result.outcome, "inconclusive", "{}", result.detail);
        assert_eq!(result.before, "not_run");
        assert!(result.detail.contains("modified"), "{}", result.detail);
    }

    #[tokio::test]
    async fn test_only_change_or_missing_source_delta_is_inconclusive() {
        if !tools_available() {
            return;
        }
        let repo = init_repo(&[("shipping.cjs", &shipping(">="))]);
        write_file(
            repo.path(),
            "test/free.test.cjs",
            &case_test(100, 0, "orders of 100 ship free", "../shipping.cjs"),
        );
        let (result, _parent) = run_copy(
            repo.path(),
            node_selection(&[], Some(("test/free.test.cjs", "orders of 100 ship free"))),
        )
        .await;
        assert_eq!(result.outcome, "inconclusive", "{}", result.detail);
        assert_eq!(result.before, "not_run");
        assert_eq!(result.after, "not_run");
        assert!(result.detail.contains("source"), "{}", result.detail);
    }

    #[tokio::test]
    async fn sample_fixed_is_cleaned_up_and_special_characters_stay_data() {
        if !tools_available() {
            return;
        }
        let repo = init_repo(&[(
            "echo.cjs",
            "'use strict';\nfunction echo(value) {\n  return 'old';\n}\nmodule.exports = { echo };\n",
        )]);
        write_file(
            repo.path(),
            "echo.cjs",
            "'use strict';\nfunction echo(value) {\n  return value;\n}\nmodule.exports = { echo };\n",
        );
        let tricky = "\"; throw new Error('injected'); //\n<script>\u{2028}";
        let (result, parent) = run_copy(
            repo.path(),
            sample_selection("echo.cjs", "echo", json!([tricky]), json!(tricky)),
        )
        .await;
        assert_eq!(result.outcome, "sample_only", "{}", result.detail);
        assert_eq!(result.before, "assertion_failed");
        assert_eq!(result.after, "passed");
        assert_eq!(result.protected_passed, None);
        assert!(!result.detail.contains("injected"), "{}", result.detail);
        let copy = parent.path().join("copy");
        for root in [repo.path(), copy.as_path()] {
            for entry in fs::read_dir(root).unwrap() {
                let name = entry.unwrap().file_name().to_string_lossy().into_owned();
                assert!(
                    !name.starts_with("navo-local-sample-"),
                    "temporary sample file left behind: {name}"
                );
            }
        }
    }

    #[tokio::test]
    async fn sample_runtime_assertion_thenable_and_missing_base_are_not_fixed() {
        if !tools_available() {
            return;
        }
        // Internal AssertionError thrown by the function is a runtime error,
        // not the harness's own comparison assertion.
        let repo = init_repo(&[(
            "boom.cjs",
            "'use strict';\nconst assert = require('node:assert');\nfunction boom() {\n  throw new assert.AssertionError({ message: 'internal assertion detail' });\n}\nmodule.exports = { boom };\n",
        )]);
        write_file(
            repo.path(),
            "boom.cjs",
            "'use strict';\n// candidate edit\nconst assert = require('node:assert');\nfunction boom() {\n  throw new assert.AssertionError({ message: 'internal assertion detail' });\n}\nmodule.exports = { boom };\n",
        );
        let (result, _parent) = run_copy(
            repo.path(),
            sample_selection("boom.cjs", "boom", json!([]), json!(null)),
        )
        .await;
        assert_eq!(result.outcome, "inconclusive", "{}", result.detail);
        assert_eq!(result.before, "unknown");
        assert_eq!(result.after, "unknown");
        assert!(
            !result.detail.contains("internal assertion detail"),
            "{}",
            result.detail
        );

        // Thenable return values are rejected as asynchronous results.
        let repo = init_repo(&[(
            "async.cjs",
            "'use strict';\nfunction load() {\n  return { then() {} };\n}\nmodule.exports = { load };\n",
        )]);
        write_file(
            repo.path(),
            "async.cjs",
            "'use strict';\n// candidate edit\nfunction load() {\n  return { then() {} };\n}\nmodule.exports = { load };\n",
        );
        let (result, _parent) = run_copy(
            repo.path(),
            sample_selection("async.cjs", "load", json!([]), json!(null)),
        )
        .await;
        assert_eq!(result.outcome, "inconclusive", "{}", result.detail);
        assert_eq!(result.before, "unknown");
        assert_eq!(result.after, "unknown");

        // The module must exist on the base side as well as in the snapshot.
        let repo = init_repo(&[("shipping.cjs", &shipping(">="))]);
        write_file(
            repo.path(),
            "newmod.cjs",
            "'use strict';\nfunction fee() {\n  return 0;\n}\nmodule.exports = { fee };\n",
        );
        let (result, _parent) = run_copy(
            repo.path(),
            sample_selection("newmod.cjs", "fee", json!([100]), json!(0)),
        )
        .await;
        assert_eq!(result.outcome, "inconclusive", "{}", result.detail);
        assert_eq!(result.before, "not_run");
        assert_eq!(result.after, "not_run");
        assert!(result.detail.contains("both"), "{}", result.detail);
    }

    #[tokio::test]
    async fn cargo_targeted_check_runs_only_selected_package_in_copy() {
        let cargo_program =
            crate::delivery::executable("cargo").unwrap_or_else(|_| PathBuf::from("cargo"));
        let cargo_ok = Command::new(&cargo_program)
            .arg("--version")
            .output()
            .map(|output| output.status.success())
            .unwrap_or(false);
        let git_ok = Command::new("git")
            .arg("--version")
            .output()
            .map(|output| output.status.success())
            .unwrap_or(false);
        if !cargo_ok || !git_ok {
            return;
        }
        let repo = tempfile::tempdir().unwrap();
        let root = repo.path();
        write_file(
            root,
            "Cargo.toml",
            "[workspace]\nresolver = \"2\"\nmembers = [\"crates/shipping\", \"crates/billing\"]\n",
        );
        write_file(
            root,
            "crates/shipping/Cargo.toml",
            "[package]\nname = \"shipping\"\nversion = \"0.1.0\"\nedition = \"2021\"\n",
        );
        write_file(
            root,
            "crates/shipping/src/lib.rs",
            "pub fn shipping_fee(total: u32) -> u32 { if total > 100 { 0 } else { 5 } }\n",
        );
        write_file(
            root,
            "crates/shipping/tests/threshold.rs",
            "#[test]\nfn free_shipping_threshold() { assert_eq!(shipping::shipping_fee(100), 0); }\n",
        );
        write_file(
            root,
            "crates/billing/Cargo.toml",
            "[package]\nname = \"billing\"\nversion = \"0.1.0\"\nedition = \"2021\"\n",
        );
        write_file(
            root,
            "crates/billing/src/lib.rs",
            "pub fn billing_total() -> u32 { 1 }\n",
        );
        // Marker-writing sentinel: any accidental execution of the unrelated
        // package becomes observable in the disposable copy.
        write_file(
            root,
            "crates/billing/tests/billing.rs",
            "#[test]\nfn unrelated_billing_case() {\n    std::fs::write(concat!(env!(\"CARGO_MANIFEST_DIR\"), \"/billing-ran.marker\"), \"ran\").unwrap();\n    panic!(\"unrelated billing test must never run\");\n}\n",
        );
        // Generate the lockfile offline for the temporary fixture and keep it
        // out of the Cargo target directory.
        let isolated = tempfile::Builder::new()
            .prefix("navo-local-check-cargo-")
            .tempdir()
            .unwrap();
        let lock_output = Command::new(&cargo_program)
            .arg("generate-lockfile")
            .arg("--offline")
            .current_dir(root)
            .env("CARGO_NET_OFFLINE", "true")
            .env("CARGO_TARGET_DIR", isolated.path())
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .output()
            .expect("cannot launch cargo generate-lockfile");
        assert!(
            lock_output.status.success(),
            "cargo generate-lockfile failed: {}",
            String::from_utf8_lossy(&lock_output.stderr)
        );
        assert!(root.join("Cargo.lock").is_file());
        git(root, &["init", "-q", "-b", "main"]);
        git(root, &["config", "user.name", "Test"]);
        git(root, &["config", "user.email", "test@example.com"]);
        git(root, &["config", "commit.gpgsign", "false"]);
        git(root, &["config", "core.autocrlf", "false"]);
        git(root, &["add", "-A"]);
        git(root, &["commit", "-q", "-m", "base"]);
        // One package source change in the working tree; the test file stays
        // identical to the base revision.
        write_file(
            root,
            "crates/shipping/src/lib.rs",
            "pub fn shipping_fee(total: u32) -> u32 { if total >= 100 { 0 } else { 5 } }\n",
        );
        let selection = Selection {
            suite: Suite::Cargo,
            targets: vec!["shipping:threshold".into()],
            regression: None,
            sample: None,
        };
        let info = crate::workspace::local_snapshot::inspect(root).expect("inspect fixture");
        let parent = tempfile::tempdir().unwrap();
        let dest = parent.path().join("copy");
        crate::workspace::local_snapshot::materialize(root, &info, &dest)
            .expect("materialize fixture");
        let result = run(&dest, &info, &selection, Duration::from_secs(120))
            .await
            .expect("local cargo check should complete");
        assert_eq!(result.outcome, "target_passed", "{}", result.detail);
        assert_eq!(result.before, "not_run");
        assert_eq!(result.after, "passed");
        assert_eq!(result.protected_passed, Some(true));
        assert!(result.tests >= 1, "{}", result.tests);
        // The unrelated package never executed and the source project was
        // neither built in place nor touched.
        for base in [root, dest.as_path()] {
            assert!(
                !base.join("crates/billing/billing-ran.marker").exists(),
                "unrelated billing test ran in {}",
                base.display()
            );
        }
        assert!(
            !root.join("target").exists(),
            "build target created in original"
        );
        assert!(!root.join("crates/shipping/target").exists());
        assert!(!root.join("crates/billing/target").exists());
    }
}
