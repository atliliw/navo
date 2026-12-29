//! Git command wrapper for isolated worktrees and worktree-only patch checks.
//!
//! Every command is invoked with an argument array (never a shell). Read-only
//! commands run with `GIT_OPTIONAL_LOCKS=0` so status or diff never refreshes
//! or mutates the user's index. Candidate diffs use a dedicated temporary
//! index file selected through `GIT_INDEX_FILE`.

use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use serde::{Deserialize, Serialize};

use super::{is_disk_full_io_text, IsolationErrorKind, WorkspaceError};

/// Result of resolving a project's Git identity.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RepositoryInfo {
    /// Canonical path to the repository root.
    pub root: PathBuf,
    /// Full SHA of the checked-out commit.
    pub head: String,
}

/// Uncommitted paths grouped by where they live in Git.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct LocalChanges {
    pub staged: Vec<String>,
    pub unstaged: Vec<String>,
    pub untracked: Vec<String>,
}

/// Display-friendly alias for the local change summary.
pub type StatusSummary = LocalChanges;

impl LocalChanges {
    pub fn is_clean(&self) -> bool {
        self.staged.is_empty() && self.unstaged.is_empty() && self.untracked.is_empty()
    }
}

/// Captured output of one Git invocation.
#[derive(Debug, Clone)]
pub(crate) struct GitOutput {
    pub success: bool,
    pub stdout: Vec<u8>,
    pub stderr: Vec<u8>,
    pub status_code: Option<i32>,
}

impl GitOutput {
    pub(crate) fn stdout_text(&self) -> String {
        String::from_utf8_lossy(&self.stdout).into_owned()
    }

    pub(crate) fn stderr_text(&self) -> String {
        String::from_utf8_lossy(&self.stderr).trim().to_owned()
    }
}

/// Convert a list of string arguments into an `OsString` argument vector.
pub(crate) fn string_args(args: &[&str]) -> Vec<OsString> {
    args.iter().map(OsString::from).collect()
}

/// Build a `git` command with console window suppression on Windows.
fn git_command() -> Command {
    #[cfg(not(windows))]
    {
        Command::new("git")
    }
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        let mut command = Command::new("git");
        // Avoid flashing a console window whenever Git runs from the desktop app.
        command.creation_flags(windows_sys::Win32::System::Threading::CREATE_NO_WINDOW);
        command
    }
}

/// True when a usable `git` executable responds to `--version`.
pub fn is_git_available() -> bool {
    git_command()
        .arg("--version")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .map(|status| status.success())
        .unwrap_or(false)
}

fn git_missing_error() -> WorkspaceError {
    WorkspaceError::isolation(
        IsolationErrorKind::GitMissing,
        "Git was not found on PATH. Only local checks are available until Git is installed.",
    )
}

/// Run Git in `cwd` with argument arrays and optional environment overrides.
pub(crate) fn run_git_os(
    cwd: &Path,
    args: &[OsString],
    envs: &[(&str, OsString)],
) -> Result<GitOutput, WorkspaceError> {
    // Git for Windows rejects the `\\?\` verbatim prefix for some operations
    // (for example creating worktree directories), so always pass ordinary
    // drive or UNC paths to Git itself.
    let cwd = git_path(cwd);
    let mut command = git_command();
    command
        .arg("--no-pager")
        .arg("-c")
        .arg("core.quotepath=false")
        .arg("-C")
        .arg(&cwd)
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("GIT_OPTIONAL_LOCKS", "0")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    for (key, value) in envs {
        command.env(key, value);
    }
    command.args(args);
    let output = command.output().map_err(|err| {
        if err.kind() == std::io::ErrorKind::NotFound {
            git_missing_error()
        } else if is_disk_full_io_text(&err.to_string()) {
            WorkspaceError::isolation(
                IsolationErrorKind::DiskFull,
                "Not enough disk space to run Git.",
            )
        } else {
            WorkspaceError::Internal(anyhow::anyhow!("cannot run git: {err}"))
        }
    })?;
    Ok(GitOutput {
        success: output.status.success(),
        status_code: output.status.code(),
        stdout: output.stdout,
        stderr: output.stderr,
    })
}

/// Convenience wrapper for commands made only of text arguments.
pub(crate) fn run_git(
    cwd: &Path,
    args: &[&str],
    envs: &[(&str, OsString)],
) -> Result<GitOutput, WorkspaceError> {
    run_git_os(cwd, &string_args(args), envs)
}

fn require_success(output: GitOutput, context: &str) -> Result<GitOutput, WorkspaceError> {
    if output.success {
        return Ok(output);
    }
    let stderr = output.stderr_text();
    let detail = if stderr.is_empty() {
        match output.status_code {
            Some(code) => format!("git exited with status {code}"),
            None => "git was terminated".to_owned(),
        }
    } else {
        stderr
    };
    if is_disk_full_io_text(&detail) {
        return Err(WorkspaceError::isolation(
            IsolationErrorKind::DiskFull,
            format!("Not enough disk space while running {context}: {detail}"),
        ));
    }
    Err(WorkspaceError::Internal(anyhow::anyhow!(
        "{context} failed: {detail}"
    )))
}

fn trimmed_stdout(output: &GitOutput) -> String {
    String::from_utf8_lossy(&output.stdout).trim().to_owned()
}

/// Resolve the project directory to a committed Git repository root.
///
/// A subdirectory, a bare repository, a missing Git executable and an unborn
/// branch each produce a distinct [`IsolationErrorKind`] so the UI can explain
/// why only local checks are available.
pub fn discover_repository(project: &Path) -> Result<RepositoryInfo, WorkspaceError> {
    if !is_git_available() {
        return Err(git_missing_error());
    }
    let canonical = std::fs::canonicalize(project)
        .map(strip_verbatim_prefix)
        .map_err(|err| {
            WorkspaceError::not_found(format!(
                "Project directory is not accessible ({}): {err}",
                project.display()
            ))
        })?;
    let inside = run_git(&canonical, &["rev-parse", "--is-inside-work-tree"], &[])?;
    if !inside.success || trimmed_stdout(&inside) != "true" {
        return Err(WorkspaceError::isolation(
            IsolationErrorKind::NotRepository,
            "The project is not a Git repository. Only local checks are available.",
        ));
    }
    let top = run_git(&canonical, &["rev-parse", "--show-toplevel"], &[])?;
    if !top.success {
        return Err(WorkspaceError::isolation(
            IsolationErrorKind::NotRepository,
            "The project is not a Git work tree. Only local checks are available.",
        ));
    }
    let top_text = trimmed_stdout(&top);
    let root = std::fs::canonicalize(Path::new(&top_text))
        .map(strip_verbatim_prefix)
        .unwrap_or_else(|_| strip_verbatim_prefix(PathBuf::from(top_text)));
    if !same_path(&root, &canonical) {
        return Err(WorkspaceError::isolation(
            IsolationErrorKind::NotRepositoryRoot,
            "Only a Git repository root can be isolated. Open the repository root or run a local check.",
        ));
    }
    let head_output = run_git(&canonical, &["rev-parse", "--verify", "HEAD^{commit}"], &[])?;
    if !head_output.success {
        let stderr = head_output.stderr_text().to_lowercase();
        if stderr.contains("unknown revision")
            || stderr.contains("needed a single revision")
            || stderr.contains("ambiguous argument")
            || stderr.contains("bad revision")
        {
            return Err(WorkspaceError::isolation(
                IsolationErrorKind::NoCommits,
                "The repository has no commits yet. Create an initial commit before isolating a run.",
            ));
        }
        return Err(require_success(head_output, "git rev-parse HEAD")
            .err()
            .unwrap_or_else(|| {
                WorkspaceError::isolation(
                    IsolationErrorKind::Other,
                    "Cannot resolve the repository HEAD commit.",
                )
            }));
    }
    let head = trimmed_stdout(&head_output);
    validate_commit_id(&head)?;
    Ok(RepositoryInfo { root, head })
}

/// Read the current HEAD commit of a repository or worktree.
pub fn current_head(cwd: &Path) -> Result<String, WorkspaceError> {
    let output = run_git(cwd, &["rev-parse", "--verify", "HEAD^{commit}"], &[])?;
    if !output.success {
        return Err(WorkspaceError::conflict(format!(
            "Cannot resolve HEAD: {}",
            output.stderr_text()
        )));
    }
    let head = trimmed_stdout(&output);
    validate_commit_id(&head)?;
    Ok(head)
}

pub(crate) fn validate_commit_id(commit: &str) -> Result<(), WorkspaceError> {
    let valid = (commit.len() == 40 || commit.len() == 64)
        && commit.bytes().all(|byte| byte.is_ascii_hexdigit());
    if valid {
        Ok(())
    } else {
        Err(WorkspaceError::unsupported(format!(
            "Unsupported commit identifier: {commit}"
        )))
    }
}

/// Read staged, unstaged and untracked paths without modifying the index.
pub fn local_changes(project: &Path) -> Result<LocalChanges, WorkspaceError> {
    let output = run_git(
        project,
        &[
            "status",
            "--porcelain=v1",
            "-z",
            "--untracked-files=all",
            "--no-renames",
        ],
        &[],
    )?;
    if !output.success {
        let stderr = output.stderr_text();
        if stderr.to_lowercase().contains("not a git repository") {
            return Err(WorkspaceError::isolation(
                IsolationErrorKind::NotRepository,
                "The project is not a Git repository. Only local checks are available.",
            ));
        }
        return require_success(output, "git status").map(|_| LocalChanges::default());
    }
    parse_status_z(&output.stdout)
}

/// Parse `git status --porcelain=v1 -z --no-renames` output.
///
/// Entries are NUL-delimited so spaces and Unicode characters in paths are
/// preserved without C-style quoting.
pub(crate) fn parse_status_z(bytes: &[u8]) -> Result<LocalChanges, WorkspaceError> {
    let mut changes = LocalChanges::default();
    for entry in bytes.split(|byte| *byte == 0) {
        if entry.is_empty() {
            continue;
        }
        if entry.len() < 4 || entry[2] != b' ' {
            return Err(WorkspaceError::Internal(anyhow::anyhow!(
                "Unexpected git status entry"
            )));
        }
        let x = entry[0];
        let y = entry[1];
        let path = String::from_utf8_lossy(&entry[3..]).replace('\\', "/");
        if path.is_empty() {
            continue;
        }
        if x == b'?' && y == b'?' {
            changes.untracked.push(path);
            continue;
        }
        if x == b'!' && y == b'!' {
            continue;
        }
        if x != b' ' && x != b'?' && x != b'!' {
            changes.staged.push(path.clone());
        }
        if y != b' ' && y != b'?' && y != b'!' {
            changes.unstaged.push(path);
        }
    }
    for list in [
        &mut changes.staged,
        &mut changes.unstaged,
        &mut changes.untracked,
    ] {
        list.sort();
        list.dedup();
    }
    Ok(changes)
}

/// Build a literal pathspec so user-controlled names never act as globs.
pub(crate) fn literal_pathspec(path: &str) -> OsString {
    OsString::from(format!(":(literal){path}"))
}

/// True when the index differs from HEAD for the exact relative path.
pub fn path_has_staged_changes(project: &Path, path: &str) -> Result<bool, WorkspaceError> {
    super::validate_relative_path(path)?;
    let args = vec![
        OsString::from("diff"),
        OsString::from("--cached"),
        OsString::from("--name-only"),
        OsString::from("-z"),
        OsString::from("--no-renames"),
        OsString::from("--"),
        literal_pathspec(path),
    ];
    let output = require_success(run_git_os(project, &args, &[])?, "git diff --cached")?;
    Ok(output
        .stdout
        .split(|byte| *byte == 0)
        .any(|part| !part.is_empty()))
}

/// True when the working tree status reports any staged, unstaged or
/// untracked entry for the exact relative path.
pub fn path_has_local_changes(project: &Path, path: &str) -> Result<bool, WorkspaceError> {
    super::validate_relative_path(path)?;
    let args = vec![
        OsString::from("status"),
        OsString::from("--porcelain=v1"),
        OsString::from("-z"),
        OsString::from("--untracked-files=all"),
        OsString::from("--no-renames"),
        OsString::from("--"),
        literal_pathspec(path),
    ];
    let output = require_success(run_git_os(project, &args, &[])?, "git status")?;
    Ok(output
        .stdout
        .split(|byte| *byte == 0)
        .any(|part| !part.is_empty()))
}

/// List all worktrees registered for the repository, including the main one.
pub fn list_worktrees(project: &Path) -> Result<Vec<PathBuf>, WorkspaceError> {
    let output = require_success(
        run_git(project, &["worktree", "list", "--porcelain"], &[])?,
        "git worktree list",
    )?;
    let text = output.stdout_text();
    let mut worktrees = Vec::new();
    for line in text.lines() {
        let line = line.trim_end_matches('\r');
        if let Some(path) = line.strip_prefix("worktree ") {
            worktrees.push(strip_verbatim_prefix(PathBuf::from(path)));
        }
    }
    Ok(worktrees)
}

/// True when `execution` is registered as a worktree of `project`.
pub fn worktree_registered(project: &Path, execution: &Path) -> Result<bool, WorkspaceError> {
    let registered = list_worktrees(project)?;
    Ok(registered.iter().any(|path| same_path(path, execution)))
}

/// Add a detached worktree for `base_commit` at an application-chosen path.
///
/// The user's working tree is never modified; Git only creates the new
/// worktree directory and its metadata under the shared Git directory.
pub fn add_detached_worktree(
    project: &Path,
    base_commit: &str,
    execution: &Path,
) -> Result<(), WorkspaceError> {
    validate_commit_id(base_commit)?;
    if same_path(project, execution) {
        return Err(WorkspaceError::isolation(
            IsolationErrorKind::PathOccupied,
            "The isolated workspace must differ from the project directory.",
        ));
    }
    if path_exists(execution) {
        return Err(WorkspaceError::isolation(
            IsolationErrorKind::PathOccupied,
            "The isolated workspace directory is already in use.",
        ));
    }
    if worktree_registered(project, execution)? {
        return Err(WorkspaceError::isolation(
            IsolationErrorKind::PathOccupied,
            "The isolated workspace path is already registered as a Git worktree.",
        ));
    }
    if let Some(parent) = execution.parent() {
        std::fs::create_dir_all(parent).map_err(|err| map_fs_error(&err))?;
    }
    let args = vec![
        OsString::from("worktree"),
        OsString::from("add"),
        OsString::from("--detach"),
        git_path(execution).into_os_string(),
        OsString::from(base_commit),
    ];
    let output = run_git_os(project, &args, &[])?;
    if !output.success {
        let stderr = output.stderr_text();
        let lower = stderr.to_lowercase();
        let kind = if lower.contains("already exists")
            || lower.contains("already registered")
            || lower.contains("already checked out")
        {
            IsolationErrorKind::PathOccupied
        } else if is_disk_full_io_text(&stderr) {
            IsolationErrorKind::DiskFull
        } else {
            IsolationErrorKind::Other
        };
        let message = match kind {
            IsolationErrorKind::PathOccupied => {
                "The isolated workspace path is already occupied.".to_owned()
            }
            IsolationErrorKind::DiskFull => {
                "Not enough disk space to create the isolated workspace.".to_owned()
            }
            _ => format!("Cannot create isolated workspace: {stderr}"),
        };
        return Err(WorkspaceError::isolation(kind, message));
    }
    let head = current_head(execution)?;
    if head != base_commit {
        return Err(WorkspaceError::isolation(
            IsolationErrorKind::Other,
            "The isolated workspace was created at an unexpected commit.",
        ));
    }
    Ok(())
}

/// Remove a registered worktree only; never delete an unregistered directory.
///
/// Returns `Ok(false)` when the path is not registered so callers can refuse
/// to remove directories they do not own.
pub fn remove_worktree(project: &Path, execution: &Path) -> Result<bool, WorkspaceError> {
    if !worktree_registered(project, execution)? {
        return Ok(false);
    }
    if same_path(project, execution) {
        return Err(WorkspaceError::unsupported(
            "Refusing to remove the project working tree.",
        ));
    }
    let target = git_path(&canonical_or_absolute(execution));
    let args = vec![
        OsString::from("worktree"),
        OsString::from("remove"),
        OsString::from("--force"),
        target.into_os_string(),
    ];
    let output = run_git_os(project, &args, &[])?;
    if !output.success {
        return Err(WorkspaceError::Internal(anyhow::anyhow!(
            "Cannot remove isolated workspace: {}",
            output.stderr_text()
        )));
    }
    Ok(true)
}

/// Run `git apply --check` against the working tree only.
pub(crate) fn check_patch(project: &Path, patch_path: &Path) -> Result<(), String> {
    let args = vec![
        OsString::from("apply"),
        OsString::from("--check"),
        OsString::from("--whitespace=nowarn"),
        git_path(patch_path).into_os_string(),
    ];
    let output = run_git_os(project, &args, &[]).map_err(|err| err.to_string())?;
    if output.success {
        Ok(())
    } else {
        Err(output.stderr_text())
    }
}

/// Apply a patch to the working tree only, leaving the user's index unchanged.
pub(crate) fn apply_patch(project: &Path, patch_path: &Path) -> Result<(), String> {
    let args = vec![
        OsString::from("apply"),
        OsString::from("--whitespace=nowarn"),
        git_path(patch_path).into_os_string(),
    ];
    let output = run_git_os(project, &args, &[]).map_err(|err| err.to_string())?;
    if output.success {
        Ok(())
    } else {
        Err(output.stderr_text())
    }
}

/// Compare two paths, canonicalizing existing prefixes and ignoring case on
/// Windows so `C:\Repo` and `c:\repo` identify the same project. Forward and
/// trailing separators are normalized as well because Git may print worktree
/// paths with forward slashes.
pub(crate) fn same_path(left: &Path, right: &Path) -> bool {
    let left = canonical_or_absolute(left);
    let right = canonical_or_absolute(right);
    #[cfg(windows)]
    {
        windows_path_key(&left) == windows_path_key(&right)
    }
    #[cfg(not(windows))]
    {
        left == right
    }
}

/// Normalize an ordinary Windows path for case- and separator-insensitive
/// comparison without touching the filesystem.
#[cfg(windows)]
fn windows_path_key(path: &Path) -> String {
    let mut key = path
        .to_string_lossy()
        .replace('/', "\\")
        .to_ascii_lowercase();
    while key.len() > 3 && key.ends_with('\\') {
        key.pop();
    }
    key
}

/// Canonicalize an existing path, or make a non-existing path absolute.
/// Windows verbatim prefixes are removed in both cases so callers compare and
/// persist ordinary drive or UNC paths.
pub(crate) fn canonical_or_absolute(path: &Path) -> PathBuf {
    if let Ok(canonical) = std::fs::canonicalize(path) {
        return strip_verbatim_prefix(canonical);
    }
    if path.is_absolute() {
        return strip_verbatim_prefix(path.to_path_buf());
    }
    std::env::current_dir()
        .map(|cwd| strip_verbatim_prefix(cwd.join(path)))
        .unwrap_or_else(|_| strip_verbatim_prefix(path.to_path_buf()))
}

/// Convert a path into ordinary drive or UNC form for Git arguments and
/// environment variables. This is a no-op outside Windows.
pub(crate) fn git_path(path: &Path) -> PathBuf {
    strip_verbatim_prefix(path.to_path_buf())
}

/// Remove the Windows verbatim `\\?\` prefix so Git receives ordinary paths.
///
/// Uses UTF-16 encoding directly to preserve every path code unit, including
/// characters that `to_string_lossy` would replace. `\\?\UNC\server\share`
/// becomes `\\server\share`; `\\?\C:\...` becomes `C:\...`.
pub(crate) fn strip_verbatim_prefix(path: PathBuf) -> PathBuf {
    #[cfg(windows)]
    {
        use std::ffi::OsString;
        use std::os::windows::ffi::{OsStrExt, OsStringExt};

        const BACKSLASH: u16 = b'\\' as u16;
        const QUESTION: u16 = b'?' as u16;
        let wide: Vec<u16> = path.as_os_str().encode_wide().collect();
        if wide.len() < 4
            || wide[0] != BACKSLASH
            || wide[1] != BACKSLASH
            || wide[2] != QUESTION
            || wide[3] != BACKSLASH
        {
            return path;
        }
        let rest = &wide[4..];
        let is_unc = rest.len() > 4
            && matches!(rest[0], 0x55 | 0x75) // U or u
            && matches!(rest[1], 0x4E | 0x6E) // N or n
            && matches!(rest[2], 0x43 | 0x63) // C or c
            && rest[3] == BACKSLASH;
        if is_unc {
            let mut out = Vec::with_capacity(rest.len());
            out.push(BACKSLASH);
            out.push(BACKSLASH);
            out.extend_from_slice(&rest[4..]);
            return PathBuf::from(OsString::from_wide(&out));
        }
        // Only strip drive paths such as `\\?\C:\...`; other device paths
        // cannot be represented in ordinary form and are left untouched.
        let is_drive = rest.len() >= 3
            && matches!(rest[0], 0x41..=0x5A | 0x61..=0x7A) // A-Z or a-z
            && rest[1] == b':' as u16
            && rest[2] == BACKSLASH;
        if is_drive {
            return PathBuf::from(OsString::from_wide(rest));
        }
        path
    }
    #[cfg(not(windows))]
    {
        path
    }
}

/// True only for an ordinary absolute Windows drive path such as `C:\repo`.
///
/// UNC paths (`\\server\share`), device namespaces (`\\?\Volume{...}`,
/// `\\?\GLOBALROOT\...`, `\\.\...`) and drive-relative paths are rejected so
/// caller-supplied paths never trigger a network or device lookup.
#[cfg(windows)]
fn is_ordinary_disk_path(path: &Path) -> bool {
    use std::os::windows::ffi::OsStrExt;

    let wide: Vec<u16> = path.as_os_str().encode_wide().collect();
    wide.len() >= 3
        && matches!(wide[0], 0x41..=0x5A | 0x61..=0x7A) // A-Z or a-z
        && wide[1] == b':' as u16
        && (wide[2] == b'\\' as u16 || wide[2] == b'/' as u16)
}

/// Normalize a path to a stable identity without following symbolic links or
/// directory junctions and without probing unregistered paths.
///
/// On Windows the verbatim `\\?\` prefix is removed. Only ordinary absolute
/// drive paths are checked with `GetLongPathNameW` to expand 8.3 short
/// components; UNC and device paths are kept lexically so comparison never
/// contacts a network share or device. Missing paths keep their recorded text
/// so history for removed projects is preserved and never merged with a
/// different directory. Other platforms compare paths lexically so project
/// authorization never resolves symlinks or probes the filesystem.
pub(crate) fn stable_path_identity(path: &Path) -> PathBuf {
    #[cfg(windows)]
    {
        let stripped = strip_verbatim_prefix(path.to_path_buf());
        if !is_ordinary_disk_path(&stripped) {
            return stripped;
        }
        windows_long_path(&stripped).unwrap_or(stripped)
    }
    #[cfg(not(windows))]
    {
        strip_verbatim_prefix(path.to_path_buf())
    }
}

#[cfg(windows)]
fn windows_long_path(path: &Path) -> Option<PathBuf> {
    use std::ffi::OsString;
    use std::os::windows::ffi::{OsStrExt, OsStringExt};
    use windows_sys::Win32::Storage::FileSystem::GetLongPathNameW;

    let mut input: Vec<u16> = path
        .as_os_str()
        .encode_wide()
        .map(|unit| {
            if unit == b'/' as u16 {
                b'\\' as u16
            } else {
                unit
            }
        })
        .collect();
    if input.is_empty() || input.contains(&0) {
        return None;
    }
    input.push(0);
    let mut capacity = input.len().saturating_add(260).max(512);
    loop {
        let mut buffer = vec![0u16; capacity];
        // SAFETY: `input` is NUL-terminated and `buffer` is writable for
        // `capacity` UTF-16 units.
        let written =
            unsafe { GetLongPathNameW(input.as_ptr(), buffer.as_mut_ptr(), capacity as u32) };
        if written == 0 {
            return None;
        }
        let written = written as usize;
        if written < capacity {
            buffer.truncate(written);
            let resolved = PathBuf::from(OsString::from_wide(&buffer));
            return Some(strip_verbatim_prefix(resolved));
        }
        capacity = written.saturating_add(1);
        if capacity > 32_768 {
            return None;
        }
    }
}

/// Compare paths using [`stable_path_identity`] without resolving symbolic
/// links or directory junctions. Windows comparisons ignore case and
/// separator differences.
pub(crate) fn same_stable_path(left: &Path, right: &Path) -> bool {
    let left = stable_path_identity(left);
    let right = stable_path_identity(right);
    #[cfg(windows)]
    {
        windows_path_key(&left) == windows_path_key(&right)
    }
    #[cfg(not(windows))]
    {
        left == right
    }
}

fn path_exists(path: &Path) -> bool {
    std::fs::symlink_metadata(path).is_ok()
}

fn map_fs_error(err: &std::io::Error) -> WorkspaceError {
    if super::is_disk_full_io(err) || is_disk_full_io_text(&err.to_string()) {
        WorkspaceError::isolation(
            IsolationErrorKind::DiskFull,
            "Not enough disk space to create the isolated workspace.",
        )
    } else {
        WorkspaceError::Internal(anyhow::anyhow!(
            "Cannot create the isolated workspace directory: {err}"
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    /// Normalize CRLF line endings so checkout assertions pass when Git's
    /// `core.autocrlf` setting rewrites committed LF text on check out.
    fn normalize_crlf(text: &str) -> String {
        text.replace("\r\n", "\n")
    }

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
        fs::write(dir.join("lib.js"), "export const value = 1;\n").unwrap();
        fs::create_dir_all(dir.join("test")).unwrap();
        fs::write(dir.join("test").join("lib.test.js"), "one\n").unwrap();
        git(dir, &["add", "-A"]);
        git(dir, &["commit", "-q", "-m", "initial"]);
        git(dir, &["rev-parse", "HEAD"])
    }

    #[test]
    fn parses_nul_delimited_status_with_spaces_and_unicode() {
        let mut bytes = Vec::new();
        bytes.extend_from_slice(" M file one.js\0".as_bytes());
        bytes.extend_from_slice(b"A  staged.txt\0");
        bytes.extend_from_slice("?? new \u{4e2d}\u{6587}.txt\0".as_bytes());
        bytes.extend_from_slice(b"MM both.txt\0");
        bytes.extend_from_slice(b"?? \xe4\xb8\xad\xe6\x96\x87.txt\0");
        let changes = parse_status_z(&bytes).unwrap();
        assert_eq!(changes.unstaged, vec!["both.txt", "file one.js"]);
        assert_eq!(changes.staged, vec!["both.txt", "staged.txt"]);
        assert_eq!(
            changes.untracked,
            vec!["new \u{4e2d}\u{6587}.txt", "\u{4e2d}\u{6587}.txt"]
        );
    }

    #[test]
    fn discovers_repository_and_preserves_local_changes() {
        let dir = tempfile::tempdir().unwrap();
        let head = init_repo(dir.path());
        fs::write(dir.path().join("staged.txt"), "staged\n").unwrap();
        git(dir.path(), &["add", "staged.txt"]);
        fs::write(dir.path().join("lib.js"), "export const value = 2;\n").unwrap();
        fs::write(dir.path().join("untracked file.txt"), "local\n").unwrap();

        let info = discover_repository(dir.path()).unwrap();
        assert_eq!(info.head, head);
        assert!(same_path(&info.root, dir.path()));

        let changes = local_changes(dir.path()).unwrap();
        assert_eq!(changes.staged, vec!["staged.txt"]);
        assert_eq!(changes.unstaged, vec!["lib.js"]);
        assert_eq!(changes.untracked, vec!["untracked file.txt"]);
    }

    #[test]
    fn reports_missing_commits_and_non_repository_roots() {
        let repo = tempfile::tempdir().unwrap();
        git(repo.path(), &["init", "-q", "-b", "main"]);
        let err = discover_repository(repo.path()).unwrap_err();
        assert!(matches!(
            err,
            WorkspaceError::Isolation(ref e) if e.kind == IsolationErrorKind::NoCommits
        ));

        let plain = tempfile::tempdir().unwrap();
        let err = discover_repository(plain.path()).unwrap_err();
        assert!(matches!(
            err,
            WorkspaceError::Isolation(ref e) if e.kind == IsolationErrorKind::NotRepository
        ));

        let head = init_repo(repo.path());
        assert_eq!(head.len(), 40);
        fs::create_dir_all(repo.path().join("sub")).unwrap();
        let err = discover_repository(&repo.path().join("sub")).unwrap_err();
        assert!(matches!(
            err,
            WorkspaceError::Isolation(ref e) if e.kind == IsolationErrorKind::NotRepositoryRoot
        ));
    }

    #[test]
    fn detaches_worktree_without_touching_user_changes() {
        let project = tempfile::tempdir().unwrap();
        let head = init_repo(project.path());
        fs::write(project.path().join("lib.js"), "local edit\n").unwrap();
        fs::write(project.path().join("note \u{4e2d}\u{6587}.txt"), "keep\n").unwrap();

        let managed = tempfile::tempdir().unwrap();
        let execution = managed.path().join("worktrees").join("candidate-1");
        add_detached_worktree(project.path(), &head, &execution).unwrap();
        assert!(worktree_registered(project.path(), &execution).unwrap());
        assert_eq!(current_head(&execution).unwrap(), head);
        assert_eq!(
            normalize_crlf(&fs::read_to_string(execution.join("lib.js")).unwrap()),
            normalize_crlf("export const value = 1;\n")
        );
        assert!(!execution.join("note \u{4e2d}\u{6587}.txt").exists());
        assert_eq!(
            fs::read_to_string(project.path().join("lib.js")).unwrap(),
            "local edit\n"
        );

        let changes = local_changes(project.path()).unwrap();
        assert_eq!(changes.unstaged, vec!["lib.js"]);
        assert_eq!(changes.untracked, vec!["note \u{4e2d}\u{6587}.txt"]);

        assert!(remove_worktree(project.path(), &execution).unwrap());
        assert!(!worktree_registered(project.path(), &execution).unwrap());
        assert!(fs::read_to_string(project.path().join("lib.js")).unwrap() == "local edit\n");
    }

    #[test]
    fn refuses_occupied_worktree_path() {
        let project = tempfile::tempdir().unwrap();
        let head = init_repo(project.path());
        let managed = tempfile::tempdir().unwrap();
        let execution = managed.path().join("taken");
        fs::create_dir_all(&execution).unwrap();
        let err = add_detached_worktree(project.path(), &head, &execution).unwrap_err();
        assert!(matches!(
            err,
            WorkspaceError::Isolation(ref e) if e.kind == IsolationErrorKind::PathOccupied
        ));
    }

    #[test]
    fn remove_worktree_does_not_delete_unregistered_directory() {
        let project = tempfile::tempdir().unwrap();
        init_repo(project.path());
        let managed = tempfile::tempdir().unwrap();
        let stray = managed.path().join("stray");
        fs::create_dir_all(&stray).unwrap();
        fs::write(stray.join("keep.txt"), "x").unwrap();
        assert!(!remove_worktree(project.path(), &stray).unwrap());
        assert!(stray.join("keep.txt").exists());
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
    fn strips_verbatim_prefix_for_drive_and_unc_paths() {
        #[cfg(windows)]
        {
            assert_eq!(
                strip_verbatim_prefix(PathBuf::from(r"\\?\C:\Users\dev\repo")),
                PathBuf::from(r"C:\Users\dev\repo")
            );
            assert_eq!(
                strip_verbatim_prefix(PathBuf::from(r"\\?\UNC\server\share\repo")),
                PathBuf::from(r"\\server\share\repo")
            );
            assert_eq!(
                strip_verbatim_prefix(PathBuf::from(r"C:\Users\dev\repo")),
                PathBuf::from(r"C:\Users\dev\repo")
            );
            assert_eq!(
                strip_verbatim_prefix(PathBuf::from(r"\\server\share\repo")),
                PathBuf::from(r"\\server\share\repo")
            );
            assert_eq!(
                strip_verbatim_prefix(PathBuf::from(r"\\?\Volume{abc}\repo")),
                PathBuf::from(r"\\?\Volume{abc}\repo")
            );
            assert_eq!(
                strip_verbatim_prefix(PathBuf::from(r"\\?\GLOBALROOT\Device\HarddiskVolume1")),
                PathBuf::from(r"\\?\GLOBALROOT\Device\HarddiskVolume1")
            );
        }
    }

    #[test]
    fn same_path_ignores_windows_case_and_separators() {
        #[cfg(windows)]
        {
            assert!(same_path(
                Path::new(r"C:\Repo\Worktree"),
                Path::new("c:/repo/worktree/")
            ));
            assert!(same_path(
                Path::new(r"\\?\C:\Repo\Worktree"),
                Path::new(r"c:\repo\worktree")
            ));
            assert!(!same_path(
                Path::new(r"C:\Repo\Worktree"),
                Path::new(r"C:\Repo\Other")
            ));
        }
    }

    #[test]
    fn worktree_operations_normalize_verbatim_paths_for_git() {
        let project = tempfile::tempdir().unwrap();
        let head = init_repo(project.path());
        let managed = tempfile::tempdir().unwrap();
        let execution = managed.path().join("worktrees").join("candidate-verbatim");
        let execution_arg = verbatim_path(&execution);

        let info = discover_repository(&verbatim_path(project.path())).unwrap();
        #[cfg(windows)]
        {
            let root = info.root.display().to_string();
            assert!(!root.starts_with(r"\\?\"), "verbatim root leaked: {root}");
            assert!(!root.starts_with("//?/"), "verbatim root leaked: {root}");
        }
        add_detached_worktree(&info.root, &head, &execution_arg).unwrap();
        assert!(worktree_registered(&info.root, &execution_arg).unwrap());
        assert!(worktree_registered(&info.root, &execution).unwrap());
        assert!(execution.is_dir());
        assert_eq!(
            normalize_crlf(&fs::read_to_string(execution.join("lib.js")).unwrap()),
            normalize_crlf("export const value = 1;\n")
        );
        assert!(remove_worktree(&info.root, &execution_arg).unwrap());
        assert!(!worktree_registered(&info.root, &execution).unwrap());
        assert!(!execution.exists());
    }

    #[cfg(windows)]
    fn short_path(path: &Path) -> Option<PathBuf> {
        use std::ffi::OsString;
        use std::os::windows::ffi::{OsStrExt, OsStringExt};
        use windows_sys::Win32::Storage::FileSystem::GetShortPathNameW;

        let mut input: Vec<u16> = path.as_os_str().encode_wide().collect();
        input.push(0);
        let mut buffer = vec![0u16; 32_768];
        // SAFETY: `input` is NUL-terminated and `buffer` is writable.
        let written =
            unsafe { GetShortPathNameW(input.as_ptr(), buffer.as_mut_ptr(), buffer.len() as u32) };
        if written == 0 || written as usize >= buffer.len() {
            return None;
        }
        buffer.truncate(written as usize);
        Some(PathBuf::from(OsString::from_wide(&buffer)))
    }

    #[test]
    fn stable_identity_expands_aliases_and_preserves_missing_paths() {
        let dir = tempfile::tempdir().unwrap();
        let root = stable_path_identity(dir.path());
        let project = root.join("Navo Long Project Folder");
        let other = root.join("Navo Long Project Folder Other");
        fs::create_dir_all(&project).unwrap();
        fs::create_dir_all(&other).unwrap();
        let identity = stable_path_identity(&project);
        assert_eq!(stable_path_identity(&identity), identity);
        assert!(!identity.to_string_lossy().starts_with(r"\\?\"));
        assert!(same_stable_path(&project, &identity));
        assert_ne!(identity, stable_path_identity(&other));
        #[cfg(windows)]
        let short = short_path(&project);
        #[cfg(windows)]
        if let Some(short) = short {
            if short != project {
                assert_eq!(stable_path_identity(&short), identity);
                assert!(same_stable_path(&short, &project));
            }
        }
        #[cfg(windows)]
        {
            let slashes = PathBuf::from(project.display().to_string().replace('\\', "/"));
            assert_eq!(stable_path_identity(&slashes), identity);
            let verbatim = verbatim_path(&project);
            assert_eq!(stable_path_identity(&verbatim), identity);
        }
        // Missing directories keep their recorded text (minus any verbatim
        // prefix) instead of being collapsed into another path.
        let missing = root.join("removed project");
        assert_eq!(stable_path_identity(&missing), missing);
        #[cfg(windows)]
        assert_eq!(stable_path_identity(&verbatim_path(&missing)), missing);
    }

    #[test]
    fn stable_identity_keeps_unc_device_and_non_windows_paths_lexical() {
        #[cfg(windows)]
        {
            let unc = PathBuf::from(r"\\server\share\Project");
            assert_eq!(stable_path_identity(&unc), unc);
            assert!(same_stable_path(
                Path::new(r"\\Server\Share\Project"),
                Path::new(r"\\server\share\project")
            ));
            assert_eq!(
                stable_path_identity(Path::new(r"\\?\UNC\server\share\Project")),
                unc
            );
            let volume = PathBuf::from(r"\\?\Volume{abc}\Project");
            assert_eq!(stable_path_identity(&volume), volume);
            let global = PathBuf::from(r"\\?\GLOBALROOT\Device\HarddiskVolume1\Project");
            assert_eq!(stable_path_identity(&global), global);
            let dot_device = PathBuf::from(r"\\.\C:\Project");
            assert_eq!(stable_path_identity(&dot_device), dot_device);
        }
        #[cfg(unix)]
        {
            let dir = tempfile::tempdir().unwrap();
            let real = dir.path().join("real project");
            let link = dir.path().join("linked project");
            fs::create_dir_all(&real).unwrap();
            std::os::unix::fs::symlink(&real, &link).unwrap();
            assert_eq!(stable_path_identity(&link), PathBuf::from(&link));
            assert_eq!(stable_path_identity(&real), PathBuf::from(&real));
            assert!(!same_stable_path(&link, &real));
        }
    }
}
