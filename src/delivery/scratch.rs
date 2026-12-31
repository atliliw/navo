//! Per-run temporary verification directories with ownership records.
//!
//! Every verification run gets its own directory outside the project. Cleanup
//! only removes a directory that still carries this module's ownership marker,
//! has an expected canonical path, and contains no links that could redirect
//! deletion outside the scratch tree. Failed removals report the path and
//! byte size so callers can surface leftover temporary data.

use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};

use anyhow::{bail, Context, Result};
use uuid::Uuid;

use super::targets::MIN_FREE_BYTES;

const PREFIX: &str = "navo-verify-";
const OWNER_FILE: &str = ".navo-verify-owner";
const OWNER_CONTENT: &str = "navo-verification-scratch-v1";
/// Advisory measurement caps for reporting leftover scratch size. Exceeding a
/// cap stops measurement early but never blocks removal of an owned directory.
const MAX_TREE_ENTRIES: usize = 100_000;
const MAX_TREE_BYTES: u64 = 512 * 1024 * 1024;

#[derive(Clone, Copy)]
struct MeasureLimits {
    entries: usize,
    bytes: u64,
}

const DEFAULT_MEASURE_LIMITS: MeasureLimits = MeasureLimits {
    entries: MAX_TREE_ENTRIES,
    bytes: MAX_TREE_BYTES,
};

/// Owned temporary directory for one verification run.
///
/// Dropping the guard performs a best-effort cleanup. Call [`Scratch::cleanup`]
/// explicitly when cleanup failures should be reported to the caller.
pub(crate) struct Scratch {
    root: PathBuf,
    active: bool,
}

impl Scratch {
    /// Create a scratch directory under the system temporary directory.
    ///
    /// The project root is only used to reject a temporary directory that
    /// resolves inside the project. Free space is checked on the temporary
    /// volume before anything is written.
    pub(crate) fn create(project_root: &Path, min_free_bytes: u64) -> Result<Self> {
        let temp = std::env::temp_dir();
        if let Some(free) = super::targets::free_bytes(&temp) {
            if free < min_free_bytes {
                bail!(
                    "Not enough disk space for temporary verification files: {} bytes available, {} required",
                    free,
                    min_free_bytes
                );
            }
        }
        let project = fs::canonicalize(project_root).ok();
        let mut created: Option<PathBuf> = None;
        for _ in 0..8 {
            let candidate = temp.join(format!("{PREFIX}{}", Uuid::new_v4()));
            match fs::create_dir(&candidate) {
                Ok(()) => {
                    created = Some(candidate);
                    break;
                }
                Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => continue,
                Err(error) => {
                    return Err(error).with_context(|| {
                        format!(
                            "Cannot create temporary verification directory under {}",
                            temp.display()
                        )
                    })
                }
            }
        }
        let root = created.context("Cannot allocate a unique temporary verification directory")?;
        let canonical = fs::canonicalize(&root)
            .with_context(|| format!("Cannot resolve temporary directory {}", root.display()))?;
        if let Some(project) = project {
            if canonical.starts_with(&project) {
                let _ = fs::remove_dir(&root);
                bail!("The temporary verification directory must be outside the project");
            }
        }
        let marker = canonical.join(OWNER_FILE);
        let mut file = fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&marker)
            .with_context(|| {
                format!(
                    "Cannot create scratch ownership record {}",
                    marker.display()
                )
            })?;
        file.write_all(format!("{OWNER_CONTENT}\n").as_bytes())?;
        file.sync_all()?;
        Ok(Self {
            root: canonical,
            active: true,
        })
    }

    /// Canonical root of this run's temporary directory.
    pub(crate) fn path(&self) -> &Path {
        &self.root
    }

    /// Remove this run's directory and report failures with path and size.
    pub(crate) fn cleanup(mut self) -> Result<()> {
        let result = cleanup_owned(&self.root);
        self.active = false;
        result
    }

    fn cleanup_inner(&self) -> Result<()> {
        cleanup_owned(&self.root)
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        if self.active {
            self.active = false;
            let _ = self.cleanup_inner();
        }
    }
}

/// Verify ownership and remove a scratch directory without following links.
fn cleanup_owned(root: &Path) -> Result<()> {
    cleanup_owned_with_limits(root, DEFAULT_MEASURE_LIMITS)
}

fn cleanup_owned_with_limits(root: &Path, limits: MeasureLimits) -> Result<()> {
    let meta = match fs::symlink_metadata(root) {
        Ok(meta) => meta,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(error) => {
            return Err(anyhow::anyhow!(
                "Cannot inspect temporary verification directory {}: {error}",
                root.display()
            ))
        }
    };
    if crate::workspace::is_link_metadata(&meta) || !meta.is_dir() {
        bail!(
            "Refusing to remove temporary verification path because it is not an owned directory: {}",
            root.display()
        );
    }
    let canonical = fs::canonicalize(root)
        .with_context(|| format!("Cannot resolve temporary directory {}", root.display()))?;
    let expected_parent = fs::canonicalize(std::env::temp_dir()).ok();
    let expected_name = canonical
        .file_name()
        .and_then(|name| name.to_str())
        .is_some_and(|name| name.starts_with(PREFIX));
    let parent_ok = match (&expected_parent, canonical.parent()) {
        (Some(expected), Some(parent)) => canonical_paths_equal(expected, parent),
        _ => false,
    };
    if !expected_name || !parent_ok {
        bail!(
            "Refusing to remove temporary verification path with an unexpected location: {}",
            root.display()
        );
    }
    let marker = canonical.join(OWNER_FILE);
    let marker_meta = fs::symlink_metadata(&marker).ok();
    let owned = marker_meta.is_some_and(|meta| {
        !crate::workspace::is_link_metadata(&meta)
            && meta.is_file()
            && fs::read_to_string(&marker)
                .map(|text| text.trim() == OWNER_CONTENT)
                .unwrap_or(false)
    });
    if !owned {
        bail!(
            "Refusing to remove temporary verification directory without a valid ownership record: {}",
            root.display()
        );
    }
    // Measurement is advisory only: a capped or unreadable tree must never
    // prevent cleanup of a directory whose ownership and path already passed
    // validation above.
    let (bytes, complete) = tree_stats_with_limits(&canonical, limits);
    // Keep the ownership marker until every child is gone so an interrupted
    // removal can still be retried by a later cleanup call.
    if let Err(error) = remove_tree(&canonical, Some(&marker)) {
        bail!(
            "Could not remove temporary verification directory {} ({} bytes{}): {error}",
            canonical.display(),
            bytes,
            if complete {
                ""
            } else {
                ", partial measurement"
            }
        );
    }
    Ok(())
}

fn canonical_paths_equal(left: &Path, right: &Path) -> bool {
    if cfg!(windows) {
        left.to_string_lossy()
            .eq_ignore_ascii_case(&right.to_string_lossy())
    } else {
        left == right
    }
}

/// Best-effort byte measurement of regular files below `root`, skipping links.
///
/// Returns the measured bytes and whether the scan completed within the
/// advisory entry and byte caps. Errors and caps truncate measurement instead
/// of failing, because cleanup must proceed for a validated owned directory.
fn tree_stats_with_limits(root: &Path, limits: MeasureLimits) -> (u64, bool) {
    let mut stack = vec![root.to_path_buf()];
    let mut entries = 0usize;
    let mut bytes = 0u64;
    while let Some(dir) = stack.pop() {
        let Ok(read_dir) = fs::read_dir(&dir) else {
            return (bytes, false);
        };
        for entry in read_dir {
            let Ok(entry) = entry else {
                return (bytes, false);
            };
            entries += 1;
            if entries > limits.entries {
                return (bytes, false);
            }
            let Ok(meta) = fs::symlink_metadata(entry.path()) else {
                return (bytes, false);
            };
            if crate::workspace::is_link_metadata(&meta) {
                continue;
            }
            if meta.is_dir() {
                stack.push(entry.path());
            } else if meta.is_file() {
                bytes = bytes.saturating_add(meta.len());
                if bytes > limits.bytes {
                    return (bytes, false);
                }
            }
        }
    }
    (bytes, true)
}

/// Recursively remove regular files and directories without following links.
///
/// The ownership marker is removed last, after every other child is gone, so a
/// partial failure leaves the directory retryable. Windows read-only attributes
/// are cleared only on temporary files we own that are not hardlinked.
fn remove_tree(path: &Path, marker: Option<&Path>) -> std::io::Result<()> {
    let meta = fs::symlink_metadata(path)?;
    if crate::workspace::is_link_metadata(&meta) {
        return remove_link(path, &meta);
    }
    if meta.is_dir() {
        let mut entries = Vec::new();
        for entry in fs::read_dir(path)? {
            entries.push(entry?);
        }
        let mut marker_path: Option<PathBuf> = None;
        for entry in entries {
            let child = entry.path();
            if marker.is_some_and(|marker| canonical_paths_equal(marker, &child)) {
                marker_path = Some(child);
                continue;
            }
            remove_tree(&child, None)?;
        }
        if let Some(marker_path) = marker_path {
            remove_marker(&marker_path)?;
        }
        #[cfg(windows)]
        clear_readonly(path);
        match fs::remove_dir(path) {
            Ok(()) => Ok(()),
            Err(error) => Err(error),
        }
    } else {
        #[cfg(windows)]
        clear_readonly(path);
        fs::remove_file(path)
    }
}

/// Remove the ownership marker itself without following links.
fn remove_marker(path: &Path) -> std::io::Result<()> {
    let meta = fs::symlink_metadata(path)?;
    if crate::workspace::is_link_metadata(&meta) {
        return remove_link(path, &meta);
    }
    if !meta.is_file() {
        return Err(std::io::Error::other(
            "ownership marker is not a regular file",
        ));
    }
    #[cfg(windows)]
    clear_readonly(path);
    fs::remove_file(path)
}

/// Whether a regular file is confirmed to have exactly one hard link.
///
/// Permission changes on a hardlinked file would affect the same inode through
/// paths outside the scratch tree, so those files are never chmodded. The file
/// is opened with `FILE_FLAG_OPEN_REPARSE_POINT` so the handle cannot resolve to
/// a link target, and any failure or unexpected metadata fails safe by returning
/// `false` (the caller then leaves permissions untouched).
#[cfg(windows)]
fn is_single_link_file(path: &Path, meta: &fs::Metadata) -> bool {
    if !meta.is_file() {
        return false;
    }
    use std::os::windows::fs::OpenOptionsExt;
    use std::os::windows::io::AsRawHandle;
    use windows_sys::Win32::Storage::FileSystem::{
        GetFileInformationByHandle, BY_HANDLE_FILE_INFORMATION, FILE_ATTRIBUTE_REPARSE_POINT,
        FILE_FLAG_OPEN_REPARSE_POINT, FILE_SHARE_DELETE, FILE_SHARE_READ, FILE_SHARE_WRITE,
    };

    let file = match fs::OpenOptions::new()
        .access_mode(0)
        .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE)
        .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
        .open(path)
    {
        Ok(file) => file,
        Err(_) => return false,
    };
    // SAFETY: `BY_HANDLE_FILE_INFORMATION` is a plain old-data struct and the
    // Win32 API initializes the remaining fields on success.
    let mut info: BY_HANDLE_FILE_INFORMATION = unsafe { std::mem::zeroed() };
    // SAFETY: `file` owns a valid handle for the duration of the call and
    // `info` points to a writable, properly sized output struct.
    let success = unsafe { GetFileInformationByHandle(file.as_raw_handle(), &mut info) };
    if success == 0 {
        return false;
    }
    if info.dwFileAttributes & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
        return false;
    }
    info.nNumberOfLinks == 1
}

/// Remove a link itself without traversing its target.
fn remove_link(path: &Path, meta: &fs::Metadata) -> std::io::Result<()> {
    #[cfg(windows)]
    {
        if meta.is_dir() {
            // Directory symlinks and junctions are removed as directories
            // without descending into the target.
            return fs::remove_dir(path).or_else(|_| fs::remove_file(path));
        }
        let _ = meta;
        fs::remove_file(path)
    }
    #[cfg(not(windows))]
    {
        let _ = meta;
        fs::remove_file(path)
    }
}

/// Clear the Windows read-only attribute on files we created.
#[cfg(windows)]
#[expect(
    clippy::permissions_set_readonly_false,
    reason = "Windows cleanup must clear read-only attributes on temporary files"
)]
fn clear_readonly(path: &Path) {
    let Ok(meta) = fs::symlink_metadata(path) else {
        return;
    };
    if crate::workspace::is_link_metadata(&meta) {
        return;
    }
    // Directories cannot be hardlinked, but the path must still be a real
    // directory and not a reparse point (checked above). Files are only
    // chmodded when a handle confirms a single hard link.
    if meta.is_file() && !is_single_link_file(path, &meta) {
        return;
    }
    let mut permissions = meta.permissions();
    if permissions.readonly() {
        permissions.set_readonly(false);
        let _ = fs::set_permissions(path, permissions);
    }
}

/// Convenience used by verification modules that need the shared threshold.
pub(crate) const DEFAULT_MIN_FREE_BYTES: u64 = MIN_FREE_BYTES;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scratch_directory_is_created_owned_and_cleaned_up() {
        let project = tempfile::tempdir().unwrap();
        let scratch = Scratch::create(project.path(), DEFAULT_MIN_FREE_BYTES).unwrap();
        let root = scratch.path().to_path_buf();
        assert!(root.is_dir());
        assert!(root.starts_with(fs::canonicalize(std::env::temp_dir()).unwrap()));
        assert!(root.join(OWNER_FILE).is_file());
        fs::write(root.join("work.txt"), b"temporary").unwrap();
        scratch.cleanup().unwrap();
        assert!(!root.exists());
    }

    #[test]
    fn cleanup_refuses_directory_without_matching_ownership_record() {
        let dir = tempfile::Builder::new()
            .prefix("navo-verify-test-")
            .tempdir_in(std::env::temp_dir())
            .unwrap();
        fs::write(dir.path().join("keep.txt"), b"keep").unwrap();
        let error = cleanup_owned(dir.path()).unwrap_err();
        assert!(error.to_string().contains("ownership"), "{error:#}");
        assert!(dir.path().join("keep.txt").exists());
    }

    #[test]
    fn cleanup_reports_missing_marker_instead_of_deleting_unowned_data() {
        let project = tempfile::tempdir().unwrap();
        let scratch = Scratch::create(project.path(), DEFAULT_MIN_FREE_BYTES).unwrap();
        let root = scratch.path().to_path_buf();
        fs::remove_file(root.join(OWNER_FILE)).unwrap();
        let cleanup_root = root.clone();
        // Cleanup through the public guard must not delete the directory.
        let error = scratch.cleanup().unwrap_err();
        assert!(error.to_string().contains("ownership"), "{error:#}");
        assert!(cleanup_root.is_dir());
        let _ = fs::remove_dir_all(cleanup_root);
    }

    #[test]
    fn cleanup_removes_owned_directory_when_measurement_exceeds_caps() {
        let project = tempfile::tempdir().unwrap();
        let mut scratch = Scratch::create(project.path(), DEFAULT_MIN_FREE_BYTES).unwrap();
        let root = scratch.path().to_path_buf();
        fs::write(root.join("a.bin"), b"12345678").unwrap();
        fs::write(root.join("b.bin"), b"12345678").unwrap();
        // Simulate an over-cap tree using tiny limits and tiny files so the
        // test stays deterministic and allocates no large buffers.
        let limits = MeasureLimits {
            entries: 1,
            bytes: 1,
        };
        // Directory enumeration order is not guaranteed, so the first measured
        // file may be either the ownership marker or one of the 8-byte files.
        let marker_len = fs::metadata(root.join(OWNER_FILE)).unwrap().len();
        let (bytes, complete) = tree_stats_with_limits(&root, limits);
        assert!(!complete);
        assert!(
            bytes == marker_len || bytes == 8,
            "unexpected measured bytes: {bytes} (marker: {marker_len})"
        );
        let result = cleanup_owned_with_limits(&root, limits);
        scratch.active = false;
        result.unwrap();
        assert!(!root.exists());
    }
}
