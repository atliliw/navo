//! Bounded, read-only Git commands used by local snapshot inspection.
//!
//! All commands use argument arrays, disable optional locks and fsmonitor,
//! block transports and lazy fetches, and run with a deadline. They never run
//! checkout, add, reset, or any command that applies filters to source files.

use std::ffi::OsString;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::thread;
use std::time::{Duration, Instant};

use anyhow::{anyhow, bail, Context, Result};
use sha2::{Digest, Sha256};

use crate::workspace::git::git_path;

/// Maximum time for one Git invocation.
const COMMAND_TIMEOUT: Duration = Duration::from_secs(60);
/// Maximum stdout retained for ordinary Git commands.
const DEFAULT_STDOUT_LIMIT: usize = 32 * 1024 * 1024;
/// Maximum stderr retained for error reporting.
const STDERR_LIMIT: usize = 2 * 1024 * 1024;

/// Captured output of one bounded Git command.
pub(super) struct GitOutput {
    pub success: bool,
    pub stdout: Vec<u8>,
    pub stderr: Vec<u8>,
    pub code: Option<i32>,
}

/// One raw entry from `git ls-tree`.
pub(super) struct TreeEntry {
    pub mode: String,
    pub kind: String,
    pub oid: String,
    pub size: Option<u64>,
    pub path: String,
}

/// Build a Git command with safe, fixed environment and configuration.
///
/// `config_overrides` contains extra `-c` argument pairs, such as disabling
/// newly discovered filter drivers for this process only.
fn git_command(cwd: &Path, config_overrides: &[OsString], args: &[OsString]) -> Command {
    let mut command = Command::new("git");
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        command.creation_flags(windows_sys::Win32::System::Threading::CREATE_NO_WINDOW);
    }
    // Ignore inherited Git environment overrides so every command operates
    // only on the explicit `-C` directory and its own object store.
    for name in [
        "GIT_DIR",
        "GIT_WORK_TREE",
        "GIT_INDEX_FILE",
        "GIT_OBJECT_DIRECTORY",
        "GIT_ALTERNATE_OBJECT_DIRECTORIES",
        "GIT_COMMON_DIR",
    ] {
        command.env_remove(name);
    }
    command
        .arg("--no-pager")
        .arg("-c")
        .arg("core.quotepath=false")
        .arg("-c")
        .arg("core.fsmonitor=false")
        .arg("-c")
        .arg("core.untrackedCache=false")
        .arg("-c")
        .arg("core.autocrlf=false")
        .arg("-c")
        .arg("core.safecrlf=false")
        .arg("-c")
        .arg("gc.auto=0")
        .arg("-c")
        .arg("maintenance.auto=0");
    command.args(config_overrides);
    command
        .arg("-C")
        .arg(git_path(cwd))
        .env("GIT_OPTIONAL_LOCKS", "0")
        .env("GIT_TERMINAL_PROMPT", "0")
        // Deny every transport and lazy fetch so no command can reach a remote.
        // Also ignore replace refs so commit checks always see the real commit
        // and tree stored in the local object database.
        .env("GIT_ALLOW_PROTOCOL", "none")
        .env("GIT_NO_LAZY_FETCH", "1")
        .env("GIT_NO_REPLACE_OBJECTS", "1")
        .env("GIT_LFS_SKIP_SMUDGE", "1")
        .stdin(Stdio::null());
    command.args(args);
    command
}

/// Remaining time before `deadline`, capped at the per-command timeout.
pub(super) fn command_timeout(deadline: Instant, context: &str) -> Result<Duration> {
    let now = Instant::now();
    if now >= deadline {
        bail!("{context} timed out");
    }
    Ok((deadline - now).min(COMMAND_TIMEOUT))
}

/// Read a stream while draining it completely, retaining at most `limit` bytes.
fn read_limited<R: Read>(mut reader: R, limit: usize) -> std::io::Result<(Vec<u8>, bool)> {
    let mut output = Vec::new();
    let mut buffer = [0u8; 8 * 1024];
    let mut exceeded = false;
    loop {
        let read = reader.read(&mut buffer)?;
        if read == 0 {
            break;
        }
        if output.len() < limit {
            let keep = (limit - output.len()).min(read);
            output.extend_from_slice(&buffer[..keep]);
            if keep < read {
                exceeded = true;
            }
        } else {
            exceeded = true;
        }
    }
    Ok((output, exceeded))
}

/// Run Git in `cwd` with bounded time and captured output.
pub(super) fn run_git(
    cwd: &Path,
    config_overrides: &[OsString],
    args: &[OsString],
    stdin: Option<&[u8]>,
    stdout_limit: usize,
    deadline: Instant,
    context: &str,
) -> Result<GitOutput> {
    let timeout = command_timeout(deadline, context)?;
    let mut command = git_command(cwd, config_overrides, args);
    if stdin.is_some() {
        command.stdin(Stdio::piped());
    }
    command.stdout(Stdio::piped()).stderr(Stdio::piped());

    let mut child = command.spawn().map_err(|error| {
        if error.kind() == std::io::ErrorKind::NotFound {
            anyhow!("Git was not found on PATH. Install Git to inspect local changes.")
        } else {
            anyhow!("Cannot run {context}: {error}")
        }
    })?;

    let writer = match stdin {
        Some(data) => {
            let mut pipe = child
                .stdin
                .take()
                .ok_or_else(|| anyhow!("Cannot open stdin for {context}"))?;
            let owned = data.to_vec();
            Some(thread::spawn(move || {
                let result = pipe.write_all(&owned).and_then(|_| pipe.flush());
                // A broken pipe is expected when Git exits early; the exit
                // status and stderr carry the useful error.
                let _ = result;
            }))
        }
        None => None,
    };
    let stdout_pipe = child
        .stdout
        .take()
        .ok_or_else(|| anyhow!("Cannot capture stdout for {context}"))?;
    let stderr_pipe = child
        .stderr
        .take()
        .ok_or_else(|| anyhow!("Cannot capture stderr for {context}"))?;
    let stdout_reader = thread::spawn(move || read_limited(stdout_pipe, stdout_limit));
    let stderr_reader = thread::spawn(move || read_limited(stderr_pipe, STDERR_LIMIT));

    let started = Instant::now();
    let mut timed_out = false;
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break Some(status),
            Ok(None) => {
                if started.elapsed() >= timeout {
                    let _ = child.kill();
                    let _ = child.wait();
                    timed_out = true;
                    break None;
                }
                thread::sleep(Duration::from_millis(5));
            }
            Err(error) => {
                let _ = child.kill();
                let _ = child.wait();
                let _ = stdout_reader.join();
                let _ = stderr_reader.join();
                if let Some(writer) = writer {
                    let _ = writer.join();
                }
                return Err(anyhow!("Cannot wait for {context}: {error}"));
            }
        }
    };

    if let Some(writer) = writer {
        let _ = writer.join();
    }
    let (stdout, stdout_exceeded) = stdout_reader
        .join()
        .map_err(|_| anyhow!("Output reader failed for {context}"))?
        .with_context(|| format!("Cannot read stdout from {context}"))?;
    let (stderr, stderr_exceeded) = stderr_reader
        .join()
        .map_err(|_| anyhow!("Error reader failed for {context}"))?
        .with_context(|| format!("Cannot read stderr from {context}"))?;
    if timed_out {
        bail!("{context} timed out");
    }
    if stdout_exceeded || stderr_exceeded {
        bail!("{context} produced more output than the snapshot limit");
    }
    let (success, code) = match status {
        Some(status) => (status.success(), status.code()),
        None => (false, None),
    };
    Ok(GitOutput {
        success,
        stdout,
        stderr,
        code,
    })
}

fn text_args(args: &[&str]) -> Vec<OsString> {
    args.iter().map(OsString::from).collect()
}

pub(super) fn run_git_text(
    cwd: &Path,
    args: &[&str],
    stdin: Option<&[u8]>,
    deadline: Instant,
    context: &str,
) -> Result<GitOutput> {
    run_git_text_config(cwd, &[], args, stdin, deadline, context)
}

/// Run a text Git command with extra per-command configuration overrides.
pub(super) fn run_git_text_config(
    cwd: &Path,
    config_overrides: &[OsString],
    args: &[&str],
    stdin: Option<&[u8]>,
    deadline: Instant,
    context: &str,
) -> Result<GitOutput> {
    run_git(
        cwd,
        config_overrides,
        &text_args(args),
        stdin,
        DEFAULT_STDOUT_LIMIT,
        deadline,
        context,
    )
}

/// Return captured output or a concise error built from stderr.
pub(super) fn require_success(output: GitOutput, context: &str) -> Result<GitOutput> {
    if output.success {
        return Ok(output);
    }
    let stderr = String::from_utf8_lossy(&output.stderr).trim().to_owned();
    if stderr.is_empty() {
        match output.code {
            Some(code) => bail!("{context} failed with exit status {code}"),
            None => bail!("{context} was terminated"),
        }
    }
    bail!("{context} failed: {stderr}")
}

pub(super) fn trimmed_stdout(output: &GitOutput) -> String {
    String::from_utf8_lossy(&output.stdout).trim().to_owned()
}

/// Validate a full Git commit identifier.
pub(super) fn validate_commit_id(commit: &str) -> Result<()> {
    let valid = (commit.len() == 40 || commit.len() == 64)
        && commit.bytes().all(|byte| byte.is_ascii_hexdigit());
    if valid {
        Ok(())
    } else {
        bail!("Unsupported commit identifier: {commit}")
    }
}

/// Resolve the canonical work-tree root and current `HEAD` commit.
pub(super) fn discover_repository(root: &Path, deadline: Instant) -> Result<(PathBuf, String)> {
    let canonical = std::fs::canonicalize(root)
        .map(crate::workspace::git::strip_verbatim_prefix)
        .with_context(|| format!("Project directory is not accessible: {}", root.display()))?;
    let meta = std::fs::metadata(&canonical)
        .with_context(|| format!("Cannot inspect project directory {}", canonical.display()))?;
    if !meta.is_dir() {
        bail!("The project path is not a directory");
    }
    let inside = run_git_text(
        &canonical,
        &["rev-parse", "--is-inside-work-tree"],
        None,
        deadline,
        "git rev-parse",
    )?;
    if !inside.success || trimmed_stdout(&inside) != "true" {
        bail!("The project is not a Git work tree");
    }
    let top = run_git_text(
        &canonical,
        &["rev-parse", "--show-toplevel"],
        None,
        deadline,
        "git rev-parse",
    )?;
    let top = require_success(top, "git rev-parse --show-toplevel")?;
    let top_text = trimmed_stdout(&top);
    let top_path = std::fs::canonicalize(Path::new(&top_text))
        .map(crate::workspace::git::strip_verbatim_prefix)
        .unwrap_or_else(|_| PathBuf::from(top_text));
    if !crate::workspace::git::same_path(&canonical, &top_path) {
        bail!("Open the Git repository root to inspect local changes");
    }
    let head_output = run_git_text(
        &canonical,
        &["rev-parse", "--verify", "HEAD^{commit}"],
        None,
        deadline,
        "git rev-parse HEAD",
    )?;
    if !head_output.success {
        let stderr = String::from_utf8_lossy(&head_output.stderr).to_lowercase();
        if stderr.contains("unknown revision")
            || stderr.contains("needed a single revision")
            || stderr.contains("ambiguous argument")
            || stderr.contains("bad revision")
        {
            bail!("The repository has no commits yet; create an initial commit first");
        }
        return Err(require_success(head_output, "git rev-parse HEAD")
            .err()
            .unwrap_or_else(|| anyhow!("Cannot resolve the repository HEAD commit")));
    }
    let head = trimmed_stdout(&head_output);
    validate_commit_id(&head)?;
    Ok((canonical, head))
}

/// Discover configured filter drivers that could run external commands.
///
/// Only configuration key names are requested, never command values, and no
/// filter is executed. Every detected driver is then disabled for this process
/// with per-command overrides, so globally configured filters such as Git LFS
/// stay harmless on ordinary repositories without being blocked.
pub(super) fn filter_overrides(root: &Path, deadline: Instant) -> Result<Vec<OsString>> {
    let output = run_git_text(
        root,
        &[
            "config",
            "--name-only",
            "--get-regexp",
            r"^filter\..*\.(clean|process)$",
        ],
        None,
        deadline,
        "git config filter",
    )?;
    let stdout = if output.success {
        output.stdout
    } else if output.code == Some(1) && output.stderr.iter().all(|byte| byte.is_ascii_whitespace())
    {
        Vec::new()
    } else {
        require_success(output, "git config filter")?.stdout
    };
    let text = std::str::from_utf8(&stdout)
        .context("Git filter configuration contains non-UTF-8 key names")?;
    let mut drivers = std::collections::BTreeSet::new();
    for line in text.lines() {
        let key = line.trim();
        if key.is_empty() {
            continue;
        }
        if let Some(driver) = filter_driver_name(key) {
            drivers.insert(driver.to_owned());
        }
    }
    let mut overrides = Vec::new();
    for driver in drivers {
        for key in [
            format!("filter.{driver}.clean="),
            format!("filter.{driver}.process="),
            format!("filter.{driver}.required=false"),
        ] {
            overrides.push(OsString::from("-c"));
            overrides.push(OsString::from(key));
        }
    }
    Ok(overrides)
}

/// Extract the filter driver name from a `filter.<driver>.<key>` config name.
fn filter_driver_name(key: &str) -> Option<&str> {
    let lower = key.to_ascii_lowercase();
    let suffix = if lower.ends_with(".clean") {
        ".clean"
    } else if lower.ends_with(".process") {
        ".process"
    } else {
        return None;
    };
    if !lower.starts_with("filter.") {
        return None;
    }
    let driver = key.get("filter.".len()..key.len().checked_sub(suffix.len())?)?;
    if driver.is_empty() {
        None
    } else {
        Some(driver)
    }
}

/// Read porcelain v1 status as NUL-delimited bytes without refreshing the index.
pub(super) fn status_bytes(
    root: &Path,
    config_overrides: &[OsString],
    deadline: Instant,
) -> Result<Vec<u8>> {
    let output = run_git_text_config(
        root,
        config_overrides,
        &[
            "status",
            "--porcelain=v1",
            "-z",
            "--untracked-files=all",
            "--no-renames",
            "--ignored=matching",
        ],
        None,
        deadline,
        "git status",
    )?;
    Ok(require_success(output, "git status")?.stdout)
}

/// Report whether sparse checkout is configured for this work tree.
pub(super) fn sparse_checkout_enabled(root: &Path, deadline: Instant) -> Result<bool> {
    for key in ["core.sparseCheckout", "core.sparseCheckoutCone"] {
        let output = run_git_text(
            root,
            &["config", "--bool", "--get", key],
            None,
            deadline,
            "git config sparse checkout",
        )?;
        if output.success {
            if trimmed_stdout(&output).eq_ignore_ascii_case("true") {
                return Ok(true);
            }
        } else if output.code != Some(1) {
            require_success(output, "git config sparse checkout")?;
        }
    }
    Ok(false)
}

/// List index entries that hide work-tree edits from `git status`.
///
/// `git ls-files -v -z` is read-only. Uppercase `S` marks skip-worktree and
/// lowercase tags mark assume-unchanged; both can make edited files look clean.
pub(super) fn hidden_index_entries(
    root: &Path,
    config_overrides: &[OsString],
    deadline: Instant,
) -> Result<Vec<(u8, String)>> {
    let args = text_args(&["ls-files", "-v", "-z"]);
    let output = run_git(
        root,
        config_overrides,
        &args,
        None,
        DEFAULT_STDOUT_LIMIT,
        deadline,
        "git ls-files",
    )?;
    let output = require_success(output, "git ls-files")?;
    let mut hidden = Vec::new();
    for record in output.stdout.split(|byte| *byte == 0) {
        if record.is_empty() {
            continue;
        }
        if record.len() < 3 || record[1] != b' ' {
            bail!("Unexpected git ls-files entry");
        }
        let tag = record[0];
        if !tag.eq_ignore_ascii_case(&b'S') && !tag.is_ascii_lowercase() {
            continue;
        }
        let path = std::str::from_utf8(&record[2..])
            .context("Index contains a non-UTF-8 path with hidden flags")?
            .to_owned();
        hidden.push((tag, path));
    }
    Ok(hidden)
}

/// List all tree and blob entries of `head`, including sizes where available.
pub(super) fn list_head_tree(root: &Path, head: &str, deadline: Instant) -> Result<Vec<TreeEntry>> {
    list_head_tree_with(root, head, &[], deadline)
}

/// List tree entries of `head` with explicit per-command configuration.
pub(super) fn list_head_tree_with(
    root: &Path,
    head: &str,
    config_overrides: &[OsString],
    deadline: Instant,
) -> Result<Vec<TreeEntry>> {
    let args = vec![
        OsString::from("ls-tree"),
        OsString::from("-r"),
        OsString::from("-l"),
        OsString::from("-t"),
        OsString::from("-z"),
        OsString::from(head),
    ];
    let output = run_git(
        root,
        config_overrides,
        &args,
        None,
        DEFAULT_STDOUT_LIMIT,
        deadline,
        "git ls-tree",
    )?;
    let output = require_success(output, "git ls-tree")?;
    let mut entries = Vec::new();
    for record in output.stdout.split(|byte| *byte == 0) {
        if record.is_empty() {
            continue;
        }
        let Some(tab) = record.iter().position(|byte| *byte == b'\t') else {
            bail!("Unexpected git ls-tree entry");
        };
        let meta = std::str::from_utf8(&record[..tab])
            .context("Non-UTF-8 metadata in git ls-tree entry")?;
        let path = std::str::from_utf8(&record[tab + 1..])
            .context("Non-UTF-8 path in git ls-tree entry is not supported")?
            .to_owned();
        let mut fields = meta.split_whitespace();
        let mode = fields
            .next()
            .ok_or_else(|| anyhow!("Missing mode in git ls-tree entry"))?
            .to_owned();
        let kind = fields
            .next()
            .ok_or_else(|| anyhow!("Missing type in git ls-tree entry"))?
            .to_owned();
        let oid = fields
            .next()
            .ok_or_else(|| anyhow!("Missing object id in git ls-tree entry"))?
            .to_owned();
        let size_text = fields.next().unwrap_or("-");
        // `-` marks trees and `BAD` marks a missing or unreadable object; both
        // are reported conservatively by callers instead of failing the parse.
        let size = if size_text == "-" || size_text == "BAD" {
            None
        } else {
            Some(
                size_text
                    .parse::<u64>()
                    .with_context(|| format!("Invalid size in git ls-tree entry for {path}"))?,
            )
        };
        validate_commit_or_object_id(&oid)?;
        entries.push(TreeEntry {
            mode,
            kind,
            oid,
            size,
            path,
        });
    }
    Ok(entries)
}

/// Whether the Git index lock file currently exists for this work tree.
///
/// The lock is only inspected; it is never removed or modified.
pub(super) fn index_lock_exists(root: &Path, deadline: Instant) -> Result<bool> {
    let output = run_git_text(
        root,
        &["rev-parse", "--git-path", "index.lock"],
        None,
        deadline,
        "git rev-parse --git-path",
    )?;
    if !output.success {
        return Ok(false);
    }
    let text = trimmed_stdout(&output);
    if text.is_empty() {
        return Ok(false);
    }
    let path = Path::new(&text);
    let resolved = if path.is_absolute() {
        path.to_path_buf()
    } else {
        root.join(path)
    };
    match std::fs::symlink_metadata(&resolved) {
        Ok(_) => Ok(true),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(error) => Err(error).context("Cannot inspect the Git index lock"),
    }
}

/// Read `git ls-files --stage -z` bytes without touching the index.
pub(super) fn ls_files_stage(
    root: &Path,
    config_overrides: &[OsString],
    deadline: Instant,
) -> Result<Vec<u8>> {
    let args = text_args(&["ls-files", "--stage", "-z"]);
    let output = run_git(
        root,
        config_overrides,
        &args,
        None,
        DEFAULT_STDOUT_LIMIT,
        deadline,
        "git ls-files --stage",
    )?;
    Ok(require_success(output, "git ls-files --stage")?.stdout)
}

/// Read `git ls-files --stage -z` bytes for one literal path only.
pub(super) fn ls_files_stage_path(root: &Path, path: &str, deadline: Instant) -> Result<Vec<u8>> {
    let args = vec![
        OsString::from("ls-files"),
        OsString::from("--stage"),
        OsString::from("-z"),
        OsString::from("--"),
        crate::workspace::git::literal_pathspec(path),
    ];
    let output = run_git(
        root,
        &[],
        &args,
        None,
        1024 * 1024,
        deadline,
        "git ls-files --stage",
    )?;
    Ok(require_success(output, "git ls-files --stage")?.stdout)
}

/// Read `git ls-files --debug -z` bytes to detect intent-to-add placeholders.
pub(super) fn ls_files_debug(
    root: &Path,
    config_overrides: &[OsString],
    deadline: Instant,
) -> Result<Vec<u8>> {
    let args = text_args(&["ls-files", "--debug", "-z"]);
    let output = run_git(
        root,
        config_overrides,
        &args,
        None,
        DEFAULT_STDOUT_LIMIT * 4,
        deadline,
        "git ls-files --debug",
    )?;
    Ok(require_success(output, "git ls-files --debug")?.stdout)
}

/// Look up blob sizes for the given object ids in one Git process.
///
/// Returns `None` for missing objects and non-blob objects.
pub(super) fn blob_sizes(
    root: &Path,
    oids: &[String],
    config_overrides: &[OsString],
    deadline: Instant,
) -> Result<Vec<Option<u64>>> {
    if oids.is_empty() {
        return Ok(Vec::new());
    }
    let args = text_args(&["cat-file", "--batch-check"]);
    let mut input = Vec::new();
    for oid in oids {
        input.extend_from_slice(oid.as_bytes());
        input.push(b'\n');
    }
    let output = run_git(
        root,
        config_overrides,
        &args,
        Some(&input),
        DEFAULT_STDOUT_LIMIT,
        deadline,
        "git cat-file --batch-check",
    )?;
    let output = require_success(output, "git cat-file --batch-check")?;
    let mut lines = output.stdout.split(|byte| *byte == b'\n');
    let mut results = Vec::with_capacity(oids.len());
    for oid in oids {
        let Some(line) = lines.next() else {
            bail!("git cat-file returned fewer results than requested");
        };
        let text = std::str::from_utf8(line).context("Non-UTF-8 git cat-file output")?;
        let fields: Vec<&str> = text.split_whitespace().collect();
        if fields.len() == 3 && fields[0].eq_ignore_ascii_case(oid) && fields[1] == "blob" {
            let size = fields[2]
                .parse::<u64>()
                .with_context(|| format!("Invalid object size for {oid}"))?;
            results.push(Some(size));
        } else {
            results.push(None);
        }
    }
    Ok(results)
}

/// Replace the index of an isolated repository with exactly `entries`.
///
/// Each tuple is `(mode, blob_oid, path)`. This is only called inside a
/// freshly created isolated copy, never in the user's project.
pub(super) fn write_index_entries(
    dest: &Path,
    entries: &[(String, String, String)],
    deadline: Instant,
) -> Result<()> {
    if entries.is_empty() {
        let output = run_git_text(
            dest,
            &["read-tree", "--empty"],
            None,
            deadline,
            "git read-tree",
        )?;
        require_success(output, "git read-tree --empty")?;
        return Ok(());
    }
    let mut input = Vec::new();
    for (mode, oid, path) in entries {
        input.extend_from_slice(mode.as_bytes());
        input.push(b' ');
        input.extend_from_slice(oid.as_bytes());
        input.extend_from_slice(b" 0\t");
        input.extend_from_slice(path.as_bytes());
        input.push(0);
    }
    let args = text_args(&["update-index", "--add", "--replace", "-z", "--index-info"]);
    let output = run_git(
        dest,
        &[],
        &args,
        Some(&input),
        8 * 1024,
        deadline,
        "git update-index",
    )?;
    require_success(output, "git update-index --index-info")?;
    Ok(())
}

/// Resolve the parent commits of `head` without honoring replace refs.
///
/// Returns `Ok(None)` when Git cannot resolve the commit or its history.
pub(super) fn commit_parents(
    root: &Path,
    head: &str,
    deadline: Instant,
) -> Result<Option<Vec<String>>> {
    validate_commit_id(head)?;
    let no_replace = [OsString::from("--no-replace-objects")];
    let output = run_git(
        root,
        &no_replace,
        &text_args(&["rev-list", "--parents", "-n", "1", head]),
        None,
        DEFAULT_STDOUT_LIMIT,
        deadline,
        "git rev-list",
    )?;
    if !output.success {
        return Ok(None);
    }
    let text = trimmed_stdout(&output);
    let mut fields = text.split_whitespace();
    let Some(first) = fields.next() else {
        return Ok(None);
    };
    if !first.eq_ignore_ascii_case(head) {
        return Ok(None);
    }
    let mut parents = Vec::new();
    for token in fields {
        validate_commit_or_object_id(token)?;
        parents.push(token.to_ascii_lowercase());
    }
    Ok(Some(parents))
}

fn validate_commit_or_object_id(oid: &str) -> Result<()> {
    let valid =
        (oid.len() == 40 || oid.len() == 64) && oid.bytes().all(|byte| byte.is_ascii_hexdigit());
    if valid {
        Ok(())
    } else {
        bail!("Unsupported Git object identifier: {oid}")
    }
}

/// Read the staged diff against `head` without applying filters or textconv.
pub(super) fn cached_diff_raw(
    root: &Path,
    head: &str,
    config_overrides: &[OsString],
    deadline: Instant,
) -> Result<Vec<u8>> {
    let args = vec![
        OsString::from("diff"),
        OsString::from("--cached"),
        OsString::from("--raw"),
        OsString::from("-z"),
        OsString::from("--no-renames"),
        OsString::from("--no-abbrev"),
        OsString::from("--full-index"),
        OsString::from("--no-color"),
        OsString::from("--no-ext-diff"),
        OsString::from("--no-textconv"),
        OsString::from(head),
        OsString::from("--"),
    ];
    let output = run_git(
        root,
        config_overrides,
        &args,
        None,
        DEFAULT_STDOUT_LIMIT,
        deadline,
        "git diff --cached",
    )?;
    Ok(require_success(output, "git diff --cached")?.stdout)
}

/// Read one raw blob from the project object database without filters.
pub(super) fn read_blob_with(
    root: &Path,
    oid: &str,
    max_bytes: usize,
    config_overrides: &[OsString],
    deadline: Instant,
) -> Result<Vec<u8>> {
    let args = vec![
        OsString::from("cat-file"),
        OsString::from("blob"),
        OsString::from(oid),
    ];
    let output = run_git(
        root,
        config_overrides,
        &args,
        None,
        max_bytes.saturating_add(1024),
        deadline,
        "git cat-file blob",
    )?;
    Ok(require_success(output, "git cat-file blob")?.stdout)
}

/// Compute `(size, sha256)` for the requested blob ids in one Git process.
///
/// Returns `None` for missing objects and non-blob objects. Used by the
/// worktree/staged comparison so many same-size files do not start one Git
/// process each.
pub(super) fn hash_blobs_batch(
    root: &Path,
    oids: &[String],
    config_overrides: &[OsString],
    deadline: Instant,
) -> Result<Vec<Option<(u64, String)>>> {
    if oids.is_empty() {
        return Ok(Vec::new());
    }
    let args = text_args(&["cat-file", "--batch"]);
    let mut command = git_command(root, config_overrides, &args);
    command
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut child = command.spawn().map_err(|error| {
        if error.kind() == std::io::ErrorKind::NotFound {
            anyhow!("Git was not found on PATH")
        } else {
            anyhow!("Cannot run git cat-file --batch: {error}")
        }
    })?;
    let mut stdin = child
        .stdin
        .take()
        .ok_or_else(|| anyhow!("Cannot open stdin for git cat-file"))?;
    let stdout = child
        .stdout
        .take()
        .ok_or_else(|| anyhow!("Cannot capture stdout for git cat-file"))?;
    let stderr = child
        .stderr
        .take()
        .ok_or_else(|| anyhow!("Cannot capture stderr for git cat-file"))?;
    let stderr_reader = thread::spawn(move || read_limited(stderr, STDERR_LIMIT));
    let result = hash_batch_stream(oids, deadline, &mut stdin, stdout);
    drop(stdin);
    let stderr_text = match stderr_reader.join() {
        Ok(Ok((bytes, _))) => String::from_utf8_lossy(&bytes).trim().to_owned(),
        _ => String::new(),
    };
    if result.is_err() {
        let _ = child.kill();
        let _ = child.wait();
        return result;
    }
    let status = wait_child(&mut child, deadline, "git cat-file")?;
    let hashes = result?;
    if !status.success() {
        if stderr_text.is_empty() {
            bail!("git cat-file failed while reading blobs");
        }
        bail!("git cat-file failed while reading blobs: {stderr_text}");
    }
    Ok(hashes)
}

fn hash_batch_stream(
    oids: &[String],
    deadline: Instant,
    stdin: &mut std::process::ChildStdin,
    stdout: std::process::ChildStdout,
) -> Result<Vec<Option<(u64, String)>>> {
    use std::io::{BufRead, BufReader};
    let mut reader = BufReader::new(stdout);
    let mut results = Vec::with_capacity(oids.len());
    let mut buffer = [0u8; 64 * 1024];
    for oid in oids {
        command_timeout(deadline, "git cat-file")?;
        stdin
            .write_all(oid.as_bytes())
            .and_then(|_| stdin.write_all(b"\n"))
            .and_then(|_| stdin.flush())
            .with_context(|| format!("Cannot request Git blob {oid}"))?;
        let mut header = Vec::new();
        let read = reader
            .read_until(b'\n', &mut header)
            .with_context(|| "Cannot read Git blob header")?;
        if read == 0 {
            bail!("git cat-file ended before reading {oid}");
        }
        let header_text = String::from_utf8_lossy(&header);
        let header_text = header_text.trim_end_matches(&['\r', '\n'][..]);
        let fields: Vec<&str> = header_text.split(' ').collect();
        if fields.len() == 2 && fields[1] == "missing" {
            results.push(None);
            continue;
        }
        if fields.len() != 3 {
            bail!("Malformed git cat-file response for {oid}");
        }
        if !fields[0].eq_ignore_ascii_case(oid) {
            bail!("Unexpected Git blob response order for {oid}");
        }
        let kind = fields[1];
        let size: u64 = fields[2]
            .parse()
            .with_context(|| format!("Invalid Git blob size for {oid}"))?;
        let mut remaining = size;
        let mut hasher = (kind == "blob").then(Sha256::new);
        while remaining > 0 {
            command_timeout(deadline, "git cat-file")?;
            let want = remaining.min(buffer.len() as u64) as usize;
            let read = reader
                .read(&mut buffer[..want])
                .with_context(|| format!("Cannot read Git object {oid}"))?;
            if read == 0 {
                bail!("Git object ended early for {oid}");
            }
            if let Some(hasher) = hasher.as_mut() {
                hasher.update(&buffer[..read]);
            }
            remaining -= read as u64;
        }
        let mut newline = [0u8; 1];
        let read = reader
            .read(&mut newline)
            .with_context(|| format!("Cannot finish Git response for {oid}"))?;
        if read == 0 || newline[0] != b'\n' {
            bail!("Malformed Git batch response for {oid}");
        }
        match hasher {
            Some(hasher) => results.push(Some((size, format!("{:x}", hasher.finalize())))),
            None => results.push(None),
        }
    }
    Ok(results)
}

/// Detect whether the repository uses SHA-1 or SHA-256 object identifiers.
pub(super) fn object_format(root: &Path, head: &str, deadline: Instant) -> Result<String> {
    let output = run_git_text(
        root,
        &["rev-parse", "--show-object-format"],
        None,
        deadline,
        "git rev-parse --show-object-format",
    )?;
    if output.success {
        let format = trimmed_stdout(&output).to_ascii_lowercase();
        if format == "sha1" || format == "sha256" {
            return Ok(format);
        }
        bail!("Unsupported Git object format: {format}");
    }
    // Older Git versions do not expose --show-object-format.
    match head.len() {
        40 => Ok("sha1".to_owned()),
        64 => Ok("sha256".to_owned()),
        _ => bail!("Cannot determine Git object format"),
    }
}

/// Resolve the root tree object id of `head`.
pub(super) fn head_tree_oid(root: &Path, head: &str, deadline: Instant) -> Result<String> {
    validate_commit_id(head)?;
    let tree_reference = format!("{head}^{{tree}}");
    let output = run_git_text(
        root,
        &["rev-parse", "--verify", &tree_reference],
        None,
        deadline,
        "git rev-parse HEAD^{tree}",
    )?;
    let output = require_success(output, "git rev-parse HEAD^{tree}")?;
    let oid = trimmed_stdout(&output);
    validate_commit_or_object_id(&oid)?;
    if oid.len() != head.len() {
        bail!("Root tree object id does not match the repository object format");
    }
    Ok(oid)
}

/// Pack the listed objects from `source_root` into `dest_pack_base` locally.
pub(super) fn pack_objects(
    source_root: &Path,
    dest_pack_base: &Path,
    oids: &std::collections::BTreeSet<String>,
    deadline: Instant,
) -> Result<()> {
    let mut input = Vec::new();
    for oid in oids {
        input.extend_from_slice(oid.as_bytes());
        input.push(b'\n');
    }
    let args = vec![
        OsString::from("pack-objects"),
        OsString::from("--window=0"),
        git_path(dest_pack_base).into_os_string(),
    ];
    let output = run_git(
        source_root,
        &[],
        &args,
        Some(&input),
        8 * 1024,
        deadline,
        "git pack-objects",
    )?;
    require_success(output, "git pack-objects")?;
    Ok(())
}

/// Initialize the destination index from `head` without touching the worktree.
pub(super) fn read_tree(dest: &Path, head: &str, deadline: Instant) -> Result<()> {
    let output = run_git_text(dest, &["read-tree", head], None, deadline, "git read-tree")?;
    require_success(output, "git read-tree")?;
    Ok(())
}

/// Resolve `HEAD` in an isolated repository and require a commit identifier.
pub(super) fn head_commit(dest: &Path, deadline: Instant) -> Result<String> {
    let output = run_git_text(
        dest,
        &["rev-parse", "--verify", "HEAD^{commit}"],
        None,
        deadline,
        "git rev-parse HEAD",
    )?;
    let output = require_success(output, "git rev-parse HEAD")?;
    let head = trimmed_stdout(&output);
    validate_commit_id(&head)?;
    Ok(head)
}

/// Stream raw blobs from the destination object store into regular files.
///
/// Each tuple is `(relative_path, blob_oid, git_mode)`. Files are written as
/// plain bytes, so no smudge filters, line-ending conversion or hooks run.
pub(super) fn write_blobs_to_worktree(
    dest: &Path,
    entries: &[(String, String, String)],
    deadline: Instant,
) -> Result<()> {
    if entries.is_empty() {
        return Ok(());
    }
    let args = text_args(&["cat-file", "--batch"]);
    let mut command = git_command(dest, &[], &args);
    command
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut child = command.spawn().map_err(|error| {
        if error.kind() == std::io::ErrorKind::NotFound {
            anyhow!("Git was not found on PATH")
        } else {
            anyhow!("Cannot run git cat-file --batch: {error}")
        }
    })?;
    let stdin = child
        .stdin
        .take()
        .ok_or_else(|| anyhow!("Cannot open stdin for git cat-file"))?;
    let stdout = child
        .stdout
        .take()
        .ok_or_else(|| anyhow!("Cannot capture stdout for git cat-file"))?;
    let stderr = child
        .stderr
        .take()
        .ok_or_else(|| anyhow!("Cannot capture stderr for git cat-file"))?;
    let stderr_reader = thread::spawn(move || read_limited(stderr, STDERR_LIMIT));

    let result = write_batch_stream(dest, entries, deadline, stdin, stdout);
    if result.is_err() {
        let _ = child.kill();
        let _ = child.wait();
    }
    let stderr_text = match stderr_reader.join() {
        Ok(Ok((bytes, _))) => String::from_utf8_lossy(&bytes).trim().to_owned(),
        _ => String::new(),
    };
    result?;
    let status = wait_child(&mut child, deadline, "git cat-file")?;
    if !status.success() {
        if stderr_text.is_empty() {
            bail!("git cat-file failed while writing snapshot files");
        }
        bail!("git cat-file failed while writing snapshot files: {stderr_text}");
    }
    Ok(())
}

fn write_batch_stream(
    dest: &Path,
    entries: &[(String, String, String)],
    deadline: Instant,
    mut stdin: std::process::ChildStdin,
    stdout: std::process::ChildStdout,
) -> Result<()> {
    use std::io::{BufRead, BufReader};
    let mut reader = BufReader::new(stdout);
    for (path, oid, mode) in entries {
        command_timeout(deadline, "git cat-file")?;
        stdin
            .write_all(oid.as_bytes())
            .and_then(|_| stdin.write_all(b"\n"))
            .and_then(|_| stdin.flush())
            .with_context(|| format!("Cannot request Git blob for {path}"))?;
        let mut header = Vec::new();
        let read = reader
            .read_until(b'\n', &mut header)
            .with_context(|| format!("Cannot read Git blob header for {path}"))?;
        if read == 0 {
            bail!("git cat-file ended before writing {path}");
        }
        let header = String::from_utf8_lossy(&header);
        let header = header.trim_end_matches(&['\r', '\n'][..]);
        let fields: Vec<&str> = header.split(' ').collect();
        if fields.len() != 3 || fields[1] != "blob" {
            bail!("Git blob is unavailable for {path}");
        }
        if !fields[0].eq_ignore_ascii_case(oid) {
            bail!("Unexpected Git blob response for {path}");
        }
        let size: u64 = fields[2]
            .parse()
            .with_context(|| format!("Invalid Git blob size for {path}"))?;
        if size > super::scan::MAX_SNAPSHOT_BYTES {
            bail!("Git blob for {path} exceeds the snapshot size limit");
        }
        let target = dest.join(path);
        if let Some(parent) = target.parent() {
            std::fs::create_dir_all(parent)
                .with_context(|| format!("Cannot create directory for {path}"))?;
        }
        let mut file = std::fs::File::create(&target)
            .with_context(|| format!("Cannot create snapshot file {path}"))?;
        let mut remaining = size;
        let mut buffer = [0u8; 64 * 1024];
        while remaining > 0 {
            let want = remaining.min(buffer.len() as u64) as usize;
            let read = reader
                .read(&mut buffer[..want])
                .with_context(|| format!("Cannot read Git blob for {path}"))?;
            if read == 0 {
                bail!("Git blob ended early for {path}");
            }
            file.write_all(&buffer[..read])
                .with_context(|| format!("Cannot write snapshot file {path}"))?;
            remaining -= read as u64;
        }
        let mut newline = [0u8; 1];
        let read = reader
            .read(&mut newline)
            .with_context(|| format!("Cannot finish Git blob for {path}"))?;
        if read == 0 || newline[0] != b'\n' {
            bail!("Malformed Git batch response for {path}");
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode_bits = if mode.as_str() == "100755" {
                0o755
            } else {
                0o644
            };
            std::fs::set_permissions(&target, std::fs::Permissions::from_mode(mode_bits))
                .with_context(|| format!("Cannot set permissions for {path}"))?;
        }
        #[cfg(not(unix))]
        let _ = mode;
    }
    drop(stdin);
    Ok(())
}

fn wait_child(
    child: &mut Child,
    deadline: Instant,
    context: &str,
) -> Result<std::process::ExitStatus> {
    loop {
        if let Some(status) = child
            .try_wait()
            .with_context(|| format!("Cannot wait for {context}"))?
        {
            return Ok(status);
        }
        if Instant::now() >= deadline {
            let _ = child.kill();
            let _ = child.wait();
            bail!("{context} timed out");
        }
        thread::sleep(Duration::from_millis(5));
    }
}
