//! Before/after regression proof for one named Node test case.
//!
//! The candidate worktree is checked out at the approved base commit with the
//! candidate changes left uncommitted. The base view is a real detached Git
//! worktree at that commit with only the identical regression test overlaid;
//! the candidate view is a disposable copy of the candidate files with the
//! same test bytes. Both sides use the same validated runner invocation and
//! the structured `node:test` event reporter. A source change and an
//! unmodified test file are required before either side runs.

use std::collections::HashSet;
use std::ffi::OsString;
use std::fs;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use anyhow::{bail, Context, Result};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use tokio::io::{AsyncRead, AsyncReadExt};

use super::node_events::{self, CaseStatus, NodeRunStatus};
use super::scratch::Scratch;
use super::targets::{self, VerificationSpec};
use super::{executable, Suite};

const MAX_TEST_BYTES: u64 = 4 * 1024 * 1024;
const MAX_GIT_STDOUT_BYTES: usize = 16 * 1024 * 1024;
const MAX_VIEW_FILES: usize = 20_000;
const MAX_VIEW_BYTES: u64 = 64 * 1024 * 1024;
const MAX_DIGEST_FILES: usize = 40_000;
const MAX_DIGEST_BYTES: u64 = 128 * 1024 * 1024;
const CLEANUP_GIT_TIMEOUT: Duration = Duration::from_secs(10);

/// Read-only verification summary returned with session changes.
#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct VerificationReport {
    #[serde(default)]
    pub spec: VerificationSpec,
    #[serde(default)]
    pub outcome: String,
    #[serde(default)]
    pub before: String,
    #[serde(default)]
    pub after: String,
    #[serde(default)]
    pub detail: String,
    #[serde(default)]
    pub elapsed_ms: u64,
    #[serde(default)]
    pub test_digest: String,
    #[serde(default)]
    pub protected_passed: bool,
}

/// Compare one named Node regression test on the base commit and candidate.
///
/// `protected_passed` is intentionally left false; the caller sets it after
/// running the existing protection and replay checks.
pub async fn compare(
    root: &Path,
    spec: &VerificationSpec,
    timeout: Duration,
) -> Result<VerificationReport> {
    let started = Instant::now();
    let deadline = started + timeout;
    spec.validate(Suite::Node)
        .context("Invalid regression verification specification")?;
    let regression = spec
        .regression
        .as_ref()
        .context("Regression comparison requires a regression specification")?;
    spec.validate_at(Suite::Node, root, false)
        .context("Regression verification is not valid for this project")?;
    let candidate_root =
        fs::canonicalize(root).context("Candidate worktree is unavailable for verification")?;
    let test_bytes = read_test_bytes(&candidate_root, &regression.path)?;
    let test_digest = sha256_hex(&test_bytes);

    let base_commit = git_head(&candidate_root, remaining(deadline)?).await?;
    let base_blob = base_blob(
        &candidate_root,
        &base_commit,
        &regression.path,
        remaining(deadline)?,
    )
    .await?;
    let changed = candidate_changes(&candidate_root, remaining(deadline)?).await?;
    let changed_set: HashSet<String> = changed.iter().cloned().collect();

    if regression.new_file {
        if base_blob.is_some() {
            return Ok(make_report(
                spec,
                "inconclusive",
                "not_run",
                "not_run",
                "The regression test file already exists in the base revision; a new-file proof requires a newly added test file.".to_string(),
                started,
                &test_digest,
            ));
        }
        if !contains_path(&changed_set, &regression.path) {
            return Ok(make_report(
                spec,
                "inconclusive",
                "not_run",
                "not_run",
                "The declared new regression test file is not part of the candidate changes."
                    .to_string(),
                started,
                &test_digest,
            ));
        }
    } else {
        match base_blob {
            None => {
                return Ok(make_report(
                    spec,
                    "inconclusive",
                    "not_run",
                    "not_run",
                    "The existing regression test is missing from the base revision.".to_string(),
                    started,
                    &test_digest,
                ))
            }
            Some(bytes) if !same_test_bytes(&bytes, &test_bytes) => {
                return Ok(make_report(
                    spec,
                    "inconclusive",
                    "not_run",
                    "not_run",
                    "The existing regression test was modified; regression proof requires the unmodified test file.".to_string(),
                    started,
                    &test_digest,
                ))
            }
            Some(_) => {}
        }
    }

    let has_source_change = changed.iter().any(|path| {
        crate::workspace::patch::exclusion_for(path).is_none()
            && !crate::workspace::patch::is_protected_test_path(path, Suite::Node)
    });
    if !has_source_change {
        return Ok(make_report(
            spec,
            "inconclusive",
            "not_run",
            "not_run",
            "The candidate changes only test files; regression proof requires a change to non-test source files.".to_string(),
            started,
            &test_digest,
        ));
    }

    let scratch = Scratch::create(&candidate_root, targets::MIN_FREE_BYTES)?;
    let scratch_root = scratch.path().to_path_buf();
    fs::write(
        scratch_root.join("reporter.mjs"),
        node_events::REPORTER_SOURCE,
    )
    .context("Cannot write the structured Node test reporter")?;
    let mut base_view = BaseView::create(
        &candidate_root,
        &base_commit,
        &scratch_root,
        remaining(deadline)?,
    )
    .await?;
    write_view_test(&base_view.root, &regression.path, &test_bytes)?;
    let candidate_view = scratch_root.join("candidate");
    copy_candidate_view(&candidate_root, &candidate_view)?;
    write_view_test(&candidate_view, &regression.path, &test_bytes)?;

    let root_before = tree_digest(&candidate_root)?;
    let base_before = tree_digest(&base_view.root)?;
    let candidate_before = tree_digest(&candidate_view)?;

    let node = executable("node")?;
    let events_base = scratch_root.join("events-base.ndjson");
    let events_candidate = scratch_root.join("events-candidate.ndjson");
    let base_run = match remaining(deadline) {
        Ok(limit) => {
            run_node(
                &node,
                &base_view.root,
                &regression.path,
                &events_base,
                limit,
            )
            .await?
        }
        Err(_) => timed_out_before_run(),
    };
    let base_eval = node_events::analyze(
        &events_base,
        &base_view.root,
        &regression.path,
        &regression.name,
        &base_run,
    );
    let candidate_run = match remaining(deadline) {
        Ok(limit) => {
            run_node(
                &node,
                &candidate_view,
                &regression.path,
                &events_candidate,
                limit,
            )
            .await?
        }
        Err(_) => timed_out_before_run(),
    };
    let candidate_eval = node_events::analyze(
        &events_candidate,
        &candidate_view,
        &regression.path,
        &regression.name,
        &candidate_run,
    );

    let drift = detect_drift(
        &candidate_root,
        &base_commit,
        &base_view.root,
        &candidate_view,
        &regression.path,
        &test_digest,
        &root_before,
        &base_before,
        &candidate_before,
    )
    .await;

    let before = base_eval.status.as_str();
    let after = candidate_eval.status.as_str();
    let (outcome, mut detail) = if let Some(reason) = drift {
        ("inconclusive".to_string(), reason)
    } else {
        match (base_eval.status, candidate_eval.status) {
            (CaseStatus::AssertionFailed, CaseStatus::Passed) => (
                "fixed".to_string(),
                format!(
                    "The regression test failed its assertion on the base revision and passed on the candidate. Base: {}. Candidate: {}.",
                    base_eval.detail, candidate_eval.detail
                ),
            ),
            (CaseStatus::Passed, CaseStatus::Passed) => (
                "not_reproduced".to_string(),
                "The regression test passed on both the base revision and the candidate; the bug is not reproduced."
                    .to_string(),
            ),
            (CaseStatus::AssertionFailed, CaseStatus::AssertionFailed) => (
                "still_failing".to_string(),
                "The regression test failed its assertion on both the base revision and the candidate."
                    .to_string(),
            ),
            (CaseStatus::Passed, CaseStatus::AssertionFailed) => (
                "regressed".to_string(),
                "The regression test passed on the base revision and failed its assertion on the candidate."
                    .to_string(),
            ),
            _ => (
                "inconclusive".to_string(),
                format!(
                    "Base revision: {}. Candidate: {}.",
                    base_eval.detail, candidate_eval.detail
                ),
            ),
        }
    };

    let mut cleanup_errors = Vec::new();
    if let Err(error) = base_view.remove() {
        cleanup_errors.push(error);
    }
    if let Err(error) = scratch.cleanup() {
        cleanup_errors.push(format!("{error:#}"));
    }
    if !cleanup_errors.is_empty() {
        detail.push_str(&format!(" Cleanup: {}.", cleanup_errors.join("; ")));
    }
    Ok(make_report(
        spec,
        &outcome,
        before,
        after,
        detail,
        started,
        &test_digest,
    ))
}

fn make_report(
    spec: &VerificationSpec,
    outcome: &str,
    before: &str,
    after: &str,
    detail: String,
    started: Instant,
    test_digest: &str,
) -> VerificationReport {
    VerificationReport {
        spec: spec.clone(),
        outcome: outcome.to_string(),
        before: before.to_string(),
        after: after.to_string(),
        detail: detail,
        elapsed_ms: started.elapsed().as_millis() as u64,
        test_digest: test_digest.to_string(),
        protected_passed: false,
    }
}

fn remaining(deadline: Instant) -> Result<Duration> {
    deadline
        .checked_duration_since(Instant::now())
        .filter(|duration| !duration.is_zero())
        .context("Verification time limit reached")
}

fn timed_out_before_run() -> NodeRunStatus {
    NodeRunStatus {
        timed_out: true,
        exit_code: None,
        success: false,
        output_tail: String::new(),
    }
}

fn contains_path(set: &HashSet<String>, path: &str) -> bool {
    if set.contains(path) {
        return true;
    }
    if cfg!(windows) {
        let lower = path.to_lowercase();
        return set.iter().any(|entry| entry.to_lowercase() == lower);
    }
    false
}

fn sha256_hex(bytes: &[u8]) -> String {
    let mut hash = Sha256::new();
    hash.update(bytes);
    format!("{:x}", hash.finalize())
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

fn read_test_bytes(root: &Path, relative: &str) -> Result<Vec<u8>> {
    let root_canonical = fs::canonicalize(root)?;
    let path = root.join(relative);
    let meta = fs::symlink_metadata(&path)
        .with_context(|| format!("Regression test file is unavailable: {relative}"))?;
    if crate::workspace::is_link_metadata(&meta) || !meta.is_file() {
        bail!("Regression test must be a regular file: {relative}");
    }
    if !fs::canonicalize(&path)?.starts_with(&root_canonical) {
        bail!("Regression test resolves outside the project: {relative}");
    }
    if meta.len() > MAX_TEST_BYTES {
        bail!("Regression test file is too large: {relative}");
    }
    let mut bytes = Vec::new();
    fs::File::open(&path)?
        .take(MAX_TEST_BYTES + 1)
        .read_to_end(&mut bytes)?;
    if bytes.len() as u64 > MAX_TEST_BYTES {
        bail!("Regression test file is too large: {relative}");
    }
    Ok(bytes)
}

fn file_digest(path: &Path) -> Result<String> {
    let mut bytes = Vec::new();
    fs::File::open(path)?
        .take(MAX_TEST_BYTES + 1)
        .read_to_end(&mut bytes)?;
    if bytes.len() as u64 > MAX_TEST_BYTES {
        bail!(
            "File exceeds the verification digest limit: {}",
            path.display()
        );
    }
    Ok(sha256_hex(&bytes))
}

// ---------------------------------------------------------------------------
// Bounded asynchronous Git helpers
// ---------------------------------------------------------------------------

struct GitResult {
    success: bool,
    code: Option<i32>,
    stdout: Vec<u8>,
    stderr: String,
}

impl GitResult {
    fn require(self, what: &str) -> Result<Self> {
        if self.success {
            Ok(self)
        } else if self.stderr.is_empty() {
            bail!("{what} failed with exit status {:?}", self.code)
        } else {
            bail!("{what} failed: {}", self.stderr)
        }
    }

    fn stdout_text(&self) -> String {
        String::from_utf8_lossy(&self.stdout).into_owned()
    }
}

fn os(value: &str) -> OsString {
    OsString::from(value)
}

fn config_path(prefix: &str, path: &Path) -> OsString {
    let mut value = OsString::from(prefix);
    value.push(crate::workspace::git::git_path(path));
    value
}

async fn read_bounded(
    mut reader: impl AsyncRead + Unpin,
    max: usize,
) -> std::io::Result<(Vec<u8>, bool)> {
    let mut data = Vec::new();
    let mut overflow = false;
    let mut chunk = vec![0u8; 8192];
    loop {
        let n = reader.read(&mut chunk).await?;
        if n == 0 {
            break;
        }
        if data.len() + n > max {
            overflow = true;
        } else {
            data.extend_from_slice(&chunk[..n]);
        }
    }
    Ok((data, overflow))
}

async fn git_args(cwd: &Path, args: &[OsString], timeout: Duration) -> Result<GitResult> {
    let mut command = tokio::process::Command::new("git");
    command
        .arg("--no-pager")
        .arg("-c")
        .arg("core.quotepath=false")
        .arg("-C")
        .arg(crate::workspace::git::git_path(cwd))
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("GIT_OPTIONAL_LOCKS", "0")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    for arg in args {
        command.arg(arg);
    }
    #[cfg(windows)]
    {
        command.creation_flags(0x08000000);
    }
    let mut child = command
        .spawn()
        .context("Cannot launch git for verification")?;
    #[cfg(windows)]
    let _job = crate::runtime::process_tree::attach(&child)?;
    let stdout = child.stdout.take().unwrap();
    let stderr = child.stderr.take().unwrap();
    let (status, (stdout_data, overflow), stderr_tail) =
        match tokio::time::timeout(timeout, async {
            tokio::try_join!(
                child.wait(),
                read_bounded(stdout, MAX_GIT_STDOUT_BYTES),
                crate::runtime::capture_tail(stderr)
            )
        })
        .await
        {
            Ok(result) => result?,
            Err(_) => bail!("Git timed out during verification"),
        };
    if overflow {
        bail!("Git output is too large for verification");
    }
    Ok(GitResult {
        success: status.success(),
        code: status.code(),
        stdout: stdout_data,
        stderr: stderr_tail.trim().to_string(),
    })
}

async fn git_head(root: &Path, timeout: Duration) -> Result<String> {
    let output = git_args(
        root,
        &[os("rev-parse"), os("--verify"), os("HEAD^{commit}")],
        timeout,
    )
    .await?
    .require("git rev-parse HEAD")?;
    let head = output.stdout_text().trim().to_string();
    let valid =
        (head.len() == 40 || head.len() == 64) && head.bytes().all(|byte| byte.is_ascii_hexdigit());
    if !valid {
        bail!("Unsupported Git commit identifier while verifying: {head}");
    }
    Ok(head)
}

async fn base_blob(
    root: &Path,
    commit: &str,
    path: &str,
    timeout: Duration,
) -> Result<Option<Vec<u8>>> {
    let output = git_args(
        root,
        &[os("ls-tree"), os("-z"), os(commit), os("--"), os(path)],
        timeout,
    )
    .await?
    .require("git ls-tree")?;
    let entries: Vec<&[u8]> = output
        .stdout
        .split(|byte| *byte == 0)
        .filter(|entry| !entry.is_empty())
        .collect();
    if entries.is_empty() {
        return Ok(None);
    }
    if entries.len() != 1 {
        bail!("Ambiguous base revision entry for {path}");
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
        bail!("Base revision path is not a regular file: {path}");
    }
    let valid = (object.len() == 40 || object.len() == 64)
        && object.bytes().all(|byte| byte.is_ascii_hexdigit());
    if !valid {
        bail!("Unexpected Git object identifier for {path}");
    }
    let output = git_args(root, &[os("cat-file"), os("blob"), os(object)], timeout)
        .await?
        .require("git cat-file")?;
    if output.stdout.len() as u64 > MAX_TEST_BYTES {
        bail!("Base revision test file is too large: {path}");
    }
    Ok(Some(output.stdout))
}

async fn candidate_changes(root: &Path, timeout: Duration) -> Result<Vec<String>> {
    let output = git_args(
        root,
        &[
            os("status"),
            os("--porcelain=v1"),
            os("-z"),
            os("--untracked-files=all"),
            os("--no-renames"),
        ],
        timeout,
    )
    .await?
    .require("git status")?;
    parse_status_paths(&output.stdout)
}

fn parse_status_paths(bytes: &[u8]) -> Result<Vec<String>> {
    let mut paths = Vec::new();
    for entry in bytes.split(|byte| *byte == 0) {
        if entry.is_empty() {
            continue;
        }
        if entry.len() < 4 || entry[2] != b' ' {
            bail!("Unexpected Git status output during verification");
        }
        let index = entry[0];
        let worktree = entry[1];
        if index == b'!' && worktree == b'!' {
            continue;
        }
        if index == b' ' && worktree == b' ' {
            continue;
        }
        let path = String::from_utf8_lossy(&entry[3..]).replace('\\', "/");
        if !path.is_empty() {
            paths.push(path);
        }
    }
    paths.sort();
    paths.dedup();
    Ok(paths)
}

// ---------------------------------------------------------------------------
// Base worktree and candidate copy
// ---------------------------------------------------------------------------

struct BaseView {
    repo: PathBuf,
    root: PathBuf,
    hooks: PathBuf,
    active: bool,
}

impl BaseView {
    async fn create(repo: &Path, commit: &str, scratch: &Path, timeout: Duration) -> Result<Self> {
        let hooks = scratch.join("empty-hooks");
        fs::create_dir(&hooks).context("Cannot create hook-free Git directory")?;
        let root = scratch.join("base");
        let args = vec![
            os("-c"),
            config_path("core.hooksPath=", &hooks),
            os("-c"),
            os("core.fsmonitor=false"),
            os("worktree"),
            os("add"),
            os("--detach"),
            os("--quiet"),
            crate::workspace::git::git_path(&root).into_os_string(),
            OsString::from(commit),
        ];
        let output = git_args(repo, &args, timeout).await?;
        if !output.success {
            let detail = if output.stderr.is_empty() {
                format!("git exited with {:?}", output.code)
            } else {
                output.stderr
            };
            bail!("Cannot create base verification worktree: {detail}");
        }
        Ok(Self {
            repo: repo.to_owned(),
            root,
            hooks,
            active: true,
        })
    }

    /// Remove only this registered worktree through Git; never prune others.
    fn remove(&mut self) -> std::result::Result<(), String> {
        if !self.active {
            return Ok(());
        }
        self.active = false;
        let output = Command::new("git")
            .arg("--no-pager")
            .arg("-c")
            .arg(config_path("core.hooksPath=", &self.hooks))
            .arg("-c")
            .arg("core.fsmonitor=false")
            .arg("-C")
            .arg(crate::workspace::git::git_path(&self.repo))
            .args(["worktree", "remove", "--force", "--force"])
            .arg(crate::workspace::git::git_path(&self.root))
            .env("GIT_TERMINAL_PROMPT", "0")
            .env("GIT_OPTIONAL_LOCKS", "0")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .output();
        match output {
            Ok(output) if output.status.success() => Ok(()),
            Ok(output) => {
                let stderr = String::from_utf8_lossy(&output.stderr).trim().to_string();
                Err(format!(
                    "Could not remove base verification worktree {}: {stderr}",
                    self.root.display()
                ))
            }
            Err(error) => Err(format!(
                "Could not run git worktree remove for {}: {error}",
                self.root.display()
            )),
        }
    }
}

impl Drop for BaseView {
    fn drop(&mut self) {
        let _ = self.remove();
    }
}

fn skipped_view_path(relative: &Path) -> bool {
    let name = relative
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or("");
    if matches!(name, ".git" | ".hg" | ".svn") {
        return true;
    }
    let text = relative.to_string_lossy().replace('\\', "/");
    if text
        .split('/')
        .any(|part| matches!(part, ".git" | ".hg" | ".svn"))
    {
        return true;
    }
    crate::workspace::patch::exclusion_for(&text).is_some()
}

fn copy_candidate_view(root: &Path, dest: &Path) -> Result<()> {
    fs::create_dir(dest).context("Cannot create candidate verification view")?;
    let mut stack = vec![PathBuf::new()];
    let mut files = 0usize;
    let mut left = MAX_VIEW_BYTES;
    while let Some(dir) = stack.pop() {
        let mut entries = Vec::new();
        for entry in fs::read_dir(root.join(&dir))
            .with_context(|| format!("Cannot list candidate directory {}", dir.display()))?
        {
            entries.push(entry?);
        }
        entries.sort_by_key(|entry| entry.file_name());
        for entry in entries {
            let relative = dir.join(entry.file_name());
            if skipped_view_path(&relative) {
                continue;
            }
            let meta = fs::symlink_metadata(entry.path())?;
            if crate::workspace::is_link_metadata(&meta) {
                continue;
            }
            if meta.is_dir() {
                fs::create_dir_all(dest.join(&relative))?;
                stack.push(relative);
            } else if meta.is_file() {
                files += 1;
                if files > MAX_VIEW_FILES {
                    bail!("Candidate view exceeds the file count limit");
                }
                if meta.len() > left {
                    bail!("Candidate view exceeds the size limit");
                }
                let target = dest.join(&relative);
                if let Some(parent) = target.parent() {
                    fs::create_dir_all(parent)?;
                }
                let mut source = fs::File::open(entry.path())?.take(left + 1);
                let mut output = fs::OpenOptions::new()
                    .write(true)
                    .create_new(true)
                    .open(&target)?;
                let copied = std::io::copy(&mut source, &mut output)?;
                left = left
                    .checked_sub(copied)
                    .context("Candidate view exceeds the size limit")?;
            }
        }
    }
    Ok(())
}

fn write_view_test(view: &Path, relative: &str, bytes: &[u8]) -> Result<()> {
    let view_canonical = fs::canonicalize(view)?;
    let parts: Vec<&str> = relative.split('/').collect();
    let mut cursor = view.to_path_buf();
    for (index, part) in parts.iter().enumerate() {
        cursor.push(part);
        let is_last = index + 1 == parts.len();
        match fs::symlink_metadata(&cursor) {
            Ok(meta) => {
                if crate::workspace::is_link_metadata(&meta) {
                    bail!("Verification view path is a link: {relative}");
                }
                if is_last {
                    if !meta.is_file() {
                        bail!("Verification test path is not a regular file: {relative}");
                    }
                } else if !meta.is_dir() {
                    bail!("Verification test parent is not a directory: {relative}");
                }
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                if is_last {
                    let parent = cursor
                        .parent()
                        .context("Verification test path has no parent")?;
                    let parent_canonical = fs::canonicalize(parent)?;
                    if !parent_canonical.starts_with(&view_canonical) {
                        bail!("Verification test path resolves outside the view: {relative}");
                    }
                    let mut file = fs::OpenOptions::new()
                        .write(true)
                        .create_new(true)
                        .open(&cursor)?;
                    file.write_all(bytes)?;
                    return Ok(());
                }
                fs::create_dir(&cursor)?;
            }
            Err(error) => {
                return Err(error)
                    .with_context(|| format!("Cannot inspect verification view path {relative}"))
            }
        }
    }
    let parent = cursor
        .parent()
        .context("Verification test path has no parent")?;
    if !fs::canonicalize(parent)?.starts_with(&view_canonical) {
        bail!("Verification test path resolves outside the view: {relative}");
    }
    fs::write(&cursor, bytes)?;
    Ok(())
}

fn tree_digest(root: &Path) -> Result<String> {
    let mut files = Vec::new();
    let mut stack = vec![PathBuf::new()];
    while let Some(dir) = stack.pop() {
        for entry in fs::read_dir(root.join(&dir))? {
            let entry = entry?;
            let relative = dir.join(entry.file_name());
            if skipped_view_path(&relative) {
                continue;
            }
            let meta = fs::symlink_metadata(entry.path())?;
            if crate::workspace::is_link_metadata(&meta) {
                continue;
            }
            if meta.is_dir() {
                stack.push(relative);
            } else if meta.is_file() {
                if files.len() >= MAX_DIGEST_FILES {
                    bail!("Too many files to fingerprint verification inputs");
                }
                files.push(relative);
            }
        }
    }
    files.sort();
    let mut hash = Sha256::new();
    let mut left = MAX_DIGEST_BYTES;
    for relative in files {
        let path = root.join(&relative);
        let meta = fs::symlink_metadata(&path)?;
        if meta.len() > left {
            bail!("Verification inputs exceed the fingerprint size limit");
        }
        let mut data = Vec::new();
        fs::File::open(&path)?
            .take(left + 1)
            .read_to_end(&mut data)?;
        if data.len() as u64 > left {
            bail!("Verification inputs exceed the fingerprint size limit");
        }
        left -= data.len() as u64;
        let name = relative.to_string_lossy().replace('\\', "/");
        hash.update(name.as_bytes());
        hash.update([0]);
        hash.update((data.len() as u64).to_le_bytes());
        hash.update(&data);
    }
    Ok(format!("{:x}", hash.finalize()))
}

// ---------------------------------------------------------------------------
// Node execution and drift checks
// ---------------------------------------------------------------------------

async fn run_node(
    executable: &Path,
    view: &Path,
    relative_test: &str,
    events: &Path,
    timeout: Duration,
) -> Result<NodeRunStatus> {
    if events.exists() {
        fs::remove_file(events)?;
    }
    let harness = view
        .parent()
        .context("Verification view has no scratch parent")?
        .join("reporter.mjs");
    let test_path = view.join(relative_test);
    let mut command = tokio::process::Command::new(executable);
    command
        .current_dir(view)
        .arg(&harness)
        .arg(&test_path)
        .env("NAVO_NODE_EVENTS_PATH", events)
        .env("NO_COLOR", "1")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    #[cfg(windows)]
    {
        command.creation_flags(0x08000000);
    }
    let mut child = command
        .spawn()
        .context("Cannot launch the Node test runner")?;
    #[cfg(windows)]
    let _job = crate::runtime::process_tree::attach(&child)?;
    let stdout = child.stdout.take().unwrap();
    let stderr = child.stderr.take().unwrap();
    match tokio::time::timeout(timeout, async {
        tokio::try_join!(
            child.wait(),
            crate::runtime::capture_tail(stdout),
            crate::runtime::capture_tail(stderr)
        )
    })
    .await
    {
        Ok(result) => {
            let (status, out, err) = result?;
            let tail = format!("{}\n{}", tail_chars(&out, 2000), tail_chars(&err, 2000))
                .trim()
                .to_string();
            Ok(NodeRunStatus {
                timed_out: false,
                exit_code: status.code(),
                success: status.success(),
                output_tail: tail,
            })
        }
        Err(_) => Ok(NodeRunStatus {
            timed_out: true,
            exit_code: None,
            success: false,
            output_tail: String::new(),
        }),
    }
}

fn tail_chars(text: &str, max: usize) -> String {
    let mut chars: Vec<char> = text.chars().rev().take(max).collect();
    chars.reverse();
    chars.into_iter().collect()
}

#[allow(clippy::too_many_arguments)]
async fn detect_drift(
    candidate_root: &Path,
    base_commit: &str,
    base_view: &Path,
    candidate_view: &Path,
    relative_test: &str,
    test_digest: &str,
    root_before: &str,
    base_before: &str,
    candidate_before: &str,
) -> Option<String> {
    let mut problems = Vec::new();
    match tree_digest(candidate_root) {
        Ok(after) if after != root_before => {
            problems.push("candidate worktree files changed during verification".to_string())
        }
        Err(error) => problems.push(format!(
            "candidate worktree could not be re-read after verification: {error:#}"
        )),
        _ => {}
    }
    match tree_digest(base_view) {
        Ok(after) if after != base_before => {
            problems.push("base verification view changed during verification".to_string())
        }
        Err(error) => problems.push(format!(
            "base verification view could not be re-read: {error:#}"
        )),
        _ => {}
    }
    match tree_digest(candidate_view) {
        Ok(after) if after != candidate_before => {
            problems.push("candidate verification view changed during verification".to_string())
        }
        Err(error) => problems.push(format!(
            "candidate verification view could not be re-read: {error:#}"
        )),
        _ => {}
    }
    for (label, path) in [
        ("base verification view", base_view.join(relative_test)),
        (
            "candidate verification view",
            candidate_view.join(relative_test),
        ),
        ("candidate worktree", candidate_root.join(relative_test)),
    ] {
        match file_digest(&path) {
            Ok(digest) if digest == test_digest => {}
            Ok(_) => problems.push(format!("the regression test bytes changed in the {label}")),
            Err(error) => problems.push(format!(
                "the regression test in the {label} could not be verified: {error:#}"
            )),
        }
    }
    match git_head(candidate_root, CLEANUP_GIT_TIMEOUT).await {
        Ok(head) if head == base_commit => {}
        Ok(_) => problems.push("repository HEAD changed during verification".to_string()),
        Err(error) => problems.push(format!(
            "repository HEAD could not be verified after the test runs: {error:#}"
        )),
    }
    if problems.is_empty() {
        None
    } else {
        Some(format!(
            "Verification inputs drifted while tests ran: {}.",
            problems.join("; ")
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::super::targets::RegressionSpec;
    use super::*;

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
        let node = executable("node").is_ok();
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

    fn spec_for(path: &str, name: &str, new_file: bool) -> VerificationSpec {
        VerificationSpec {
            scope: "targeted".into(),
            targets: vec![path.into()],
            regression: Some(RegressionSpec {
                case_id: "case-1".into(),
                worker_id: "worker-1".into(),
                expected: "Orders of 100 ship free".into(),
                path: path.into(),
                name: name.into(),
                new_file,
            }),
            reason: "Verify the shipping threshold".into(),
        }
    }

    fn shipping_with_threshold(threshold_operator: &str) -> String {
        format!(
            "'use strict';\nfunction shipping(total) {{\n  if (total {threshold_operator} 100) return 0;\n  return 5;\n}}\nmodule.exports = {{ shipping }};\n"
        )
    }

    fn test_source(amount: i64, expected: i64, name: &str, options: &str) -> String {
        format!(
            "'use strict';\nconst test = require('node:test');\nconst assert = require('node:assert/strict');\nconst {{ shipping }} = require('../shipping.js');\ntest('{name}', {options}(() => {{\n  assert.equal(shipping({amount}), {expected});\n}}));\n"
        )
    }

    fn test_source_plain(amount: i64, expected: i64, name: &str) -> String {
        format!(
            "'use strict';\nconst test = require('node:test');\nconst assert = require('node:assert/strict');\nconst {{ shipping }} = require('../shipping.js');\ntest('{name}', () => {{\n  assert.equal(shipping({amount}), {expected});\n}});\n"
        )
    }

    #[tokio::test]
    async fn fixed_regression_fails_base_assertion_and_passes_candidate() {
        if !tools_available() {
            return;
        }
        let repo = init_repo(&[("shipping.js", &shipping_with_threshold(">"))]);
        // Candidate fixes the boundary and adds the previously missing test.
        write_file(repo.path(), "shipping.js", &shipping_with_threshold(">="));
        write_file(
            repo.path(),
            "test/shipping.test.cjs",
            &test_source_plain(100, 0, "orders of 100 ship free"),
        );
        let spec = spec_for("test/shipping.test.cjs", "orders of 100 ship free", true);
        let report = compare(repo.path(), &spec, Duration::from_secs(30))
            .await
            .expect("comparison should run");
        assert_eq!(report.outcome, "fixed", "{}", report.detail);
        assert_eq!(report.before, "assertion_failed", "{}", report.detail);
        assert_eq!(report.after, "passed", "{}", report.detail);
        assert!(!report.protected_passed);
        assert_eq!(report.test_digest.len(), 64);
        assert!(report.detail.contains("assertion"), "{}", report.detail);
        assert_eq!(report.elapsed_ms > 0, true);
        // The temporary base worktree must be cleaned up.
        let worktrees = git(repo.path(), &["worktree", "list", "--porcelain"]);
        assert_eq!(
            worktrees
                .lines()
                .filter(|line| line.starts_with("worktree "))
                .count(),
            1
        );
    }

    #[tokio::test]
    async fn test_that_only_covers_101_is_not_reproduced() {
        if !tools_available() {
            return;
        }
        let repo = init_repo(&[("shipping.js", &shipping_with_threshold(">"))]);
        write_file(repo.path(), "shipping.js", &shipping_with_threshold(">="));
        write_file(
            repo.path(),
            "test/shipping.test.cjs",
            &test_source_plain(101, 0, "orders over 100 ship free"),
        );
        let spec = spec_for("test/shipping.test.cjs", "orders over 100 ship free", true);
        let report = compare(repo.path(), &spec, Duration::from_secs(30))
            .await
            .unwrap();
        assert_eq!(report.outcome, "not_reproduced", "{}", report.detail);
        assert_eq!(report.before, "passed");
        assert_eq!(report.after, "passed");
    }

    #[tokio::test]
    async fn unchanged_bug_is_still_failing_and_breaking_99_is_regressed() {
        if !tools_available() {
            return;
        }
        // Still failing: the candidate changes source but keeps the bug.
        let repo = init_repo(&[("shipping.js", &shipping_with_threshold(">"))]);
        write_file(
            repo.path(),
            "shipping.js",
            &format!("// candidate edit\n{}", shipping_with_threshold(">")),
        );
        write_file(
            repo.path(),
            "test/shipping.test.cjs",
            &test_source_plain(100, 0, "orders of 100 ship free"),
        );
        let spec = spec_for("test/shipping.test.cjs", "orders of 100 ship free", true);
        let report = compare(repo.path(), &spec, Duration::from_secs(30))
            .await
            .unwrap();
        assert_eq!(report.outcome, "still_failing", "{}", report.detail);
        assert_eq!(report.before, "assertion_failed");
        assert_eq!(report.after, "assertion_failed");

        // Regressed: an existing unmodified test passes on base and fails on candidate.
        let existing = test_source_plain(99, 5, "orders below 100 pay shipping");
        let repo = init_repo(&[
            ("shipping.js", &shipping_with_threshold(">=")),
            ("test/shipping.test.cjs", &existing),
        ]);
        write_file(
            repo.path(),
            "shipping.js",
            "'use strict';\nfunction shipping() { return 0; }\nmodule.exports = { shipping };\n",
        );
        let spec = spec_for(
            "test/shipping.test.cjs",
            "orders below 100 pay shipping",
            false,
        );
        let report = compare(repo.path(), &spec, Duration::from_secs(30))
            .await
            .unwrap();
        assert_eq!(report.outcome, "regressed", "{}", report.detail);
        assert_eq!(report.before, "passed");
        assert_eq!(report.after, "assertion_failed");
    }

    #[tokio::test]
    async fn test_only_change_and_modified_existing_test_are_inconclusive() {
        if !tools_available() {
            return;
        }
        // Only a test file added; source is unchanged.
        let repo = init_repo(&[("shipping.js", &shipping_with_threshold(">="))]);
        write_file(
            repo.path(),
            "test/shipping.test.cjs",
            &test_source_plain(99, 5, "orders below 100 pay shipping"),
        );
        let spec = spec_for(
            "test/shipping.test.cjs",
            "orders below 100 pay shipping",
            true,
        );
        let report = compare(repo.path(), &spec, Duration::from_secs(30))
            .await
            .unwrap();
        assert_eq!(report.outcome, "inconclusive", "{}", report.detail);
        assert_eq!(report.before, "not_run");
        assert_eq!(report.after, "not_run");
        assert!(report.detail.contains("source"), "{}", report.detail);

        // Existing test file modified in the candidate.
        let original = test_source_plain(99, 5, "orders below 100 pay shipping");
        let repo = init_repo(&[
            ("shipping.js", &shipping_with_threshold(">=")),
            ("test/shipping.test.cjs", &original),
        ]);
        write_file(
            repo.path(),
            "shipping.js",
            "'use strict';\nfunction shipping() { return 0; }\nmodule.exports = { shipping };\n",
        );
        write_file(
            repo.path(),
            "test/shipping.test.cjs",
            &test_source_plain(99, 0, "orders below 100 pay shipping"),
        );
        let spec = spec_for(
            "test/shipping.test.cjs",
            "orders below 100 pay shipping",
            false,
        );
        let report = compare(repo.path(), &spec, Duration::from_secs(30))
            .await
            .unwrap();
        assert_eq!(report.outcome, "inconclusive", "{}", report.detail);
        assert_eq!(report.before, "not_run");
        assert!(report.detail.contains("modified"), "{}", report.detail);
    }

    #[tokio::test]
    async fn skipped_case_is_inconclusive_not_fixed() {
        if !tools_available() {
            return;
        }
        let repo = init_repo(&[("shipping.js", &shipping_with_threshold(">"))]);
        write_file(repo.path(), "shipping.js", &shipping_with_threshold(">="));
        write_file(
            repo.path(),
            "test/shipping.test.cjs",
            &test_source(100, 0, "orders of 100 ship free", "{ skip: true }, "),
        );
        let spec = spec_for("test/shipping.test.cjs", "orders of 100 ship free", true);
        let report = compare(repo.path(), &spec, Duration::from_secs(30))
            .await
            .unwrap();
        assert_eq!(report.outcome, "inconclusive", "{}", report.detail);
        assert_eq!(report.before, "unknown", "{}", report.detail);
        assert_eq!(report.after, "unknown", "{}", report.detail);
    }

    #[test]
    fn status_parser_handles_modified_and_untracked_paths() {
        let mut raw = Vec::new();
        raw.extend_from_slice(b" M shipping.js\0");
        raw.extend_from_slice(b"?? test/new test.cjs\0");
        raw.extend_from_slice(b"!! ignored.js\0");
        let paths = parse_status_paths(&raw).unwrap();
        assert_eq!(paths, vec!["shipping.js", "test/new test.cjs"]);
        assert!(parse_status_paths(b"bad").is_err());
    }
}
