//! Preserve the first discovered test files for a conversation and runner.
//! Source bytes stay in memory unless a user explicitly keeps an encrypted
//! copy. History, exports and prompts never include a copy of the snapshot.

#[cfg(windows)]
mod archive;

use super::Suite;
use anyhow::{bail, ensure, Context, Result};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, VecDeque};
use std::fs;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use tempfile::TempDir;

const MAX_TEST_BYTES: usize = 8 * 1024 * 1024;
const MAX_COPY_BYTES: u64 = 128 * 1024 * 1024;
const MAX_ENTRIES: usize = 40_000;
const MAX_TEST_FILES: usize = 2_000;
const MAX_CACHED: usize = 8;

tokio::task_local! {
    /// Stable project path used for snapshot digests while files are read
    /// from an isolated execution directory.
    static PROJECT_IDENTITY: PathBuf;
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct Comparison {
    pub files: usize,
    pub changed: usize,
    pub removed: usize,
    /// Only a few relative names are needed in a report or a follow-up.
    pub paths: Vec<String>,
    pub replay: bool,
}

pub(crate) struct Snapshot {
    pub digest: String,
    /// Original test contents keyed by project-relative path. Visible to the
    /// parent delivery module so it can build snapshots from Git commits.
    pub(super) files: BTreeMap<PathBuf, Vec<u8>>,
}

#[derive(Default)]
pub(crate) struct Baselines {
    cache: Mutex<VecDeque<Arc<Snapshot>>>,
    #[cfg(windows)]
    archive: Option<Arc<archive::Archive>>,
}

impl Baselines {
    pub(crate) fn desktop(_data_dir: &Path) -> Self {
        Self {
            #[cfg(windows)]
            archive: Some(Arc::new(archive::Archive::new(
                _data_dir.join("original-tests"),
            ))),
            ..Self::default()
        }
    }

    /// Run isolated delivery with a stable project identity for snapshot
    /// digests. Files are still captured from `root`, while digests are
    /// calculated from `identity` so a worktree reuses project baselines.
    /// When both paths are equal the previous fingerprints are unchanged.
    pub(crate) async fn scope<F: std::future::Future>(identity: PathBuf, future: F) -> F::Output {
        PROJECT_IDENTITY.scope(identity, future).await
    }

    /// Stable identity for snapshot hashing, defaulting to the read root.
    fn identity(root: &Path) -> PathBuf {
        PROJECT_IDENTITY
            .try_with(|identity| identity.clone())
            .unwrap_or_else(|_| root.to_owned())
    }

    pub async fn acquire(
        &self,
        root: &Path,
        suite: Suite,
        expected: Option<&str>,
    ) -> Result<Arc<Snapshot>> {
        if let Some(key) = expected {
            let mut cache = self.cache.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(i) = cache.iter().position(|s| s.digest == key) {
                let snapshot = cache.remove(i).unwrap();
                cache.push_front(snapshot.clone());
                return Ok(snapshot);
            }
        }

        let identity = Self::identity(root);
        let root = root.to_owned();
        let expected_key = expected.map(str::to_owned);
        #[cfg(windows)]
        let saved = self.archive.clone().zip(expected_key.clone());
        let snapshot = Arc::new(
            tokio::task::spawn_blocking(move || -> Result<Snapshot> {
                #[cfg(windows)]
                if let Some((archive, key)) = saved {
                    if let Some(original) = archive.load(&identity, suite, &key)? {
                        return Ok(original);
                    }
                }
                let current = Snapshot::capture(&root, &identity, suite)?;
                // Keep the current execution root when it already matches the
                // expected digest. Otherwise isolated delivery may recover the
                // untouched original tests from the stable project folder after
                // a restart, but only when that folder matches the expected
                // digest exactly.
                if expected_key
                    .as_deref()
                    .is_none_or(|key| current.digest == key)
                {
                    return Ok(current);
                }
                if root != identity {
                    if let Ok(original) = Snapshot::capture(&identity, &identity, suite) {
                        if expected_key.as_deref() == Some(original.digest.as_str()) {
                            return Ok(original);
                        }
                    }
                }
                Ok(current)
            })
            .await??,
        );
        // Without a kept copy we can recover only from identical files.
        // A changed checkout must never silently become the new baseline.
        ensure!(expected.is_none_or(|key| snapshot.digest == key), "Original tests unavailable. Restore the original tests or start a new task to use the current tests.");
        if !snapshot.files.is_empty() {
            let mut cache = self.cache.lock().unwrap_or_else(|e| e.into_inner());
            cache.retain(|s| s.digest != snapshot.digest);
            cache.push_front(snapshot.clone());
            cache.truncate(MAX_CACHED);
        }
        Ok(snapshot)
    }
}

fn is_test(path: &Path, suite: Suite) -> bool {
    let Some(name) = path.file_name().and_then(|s| s.to_str()) else {
        return false;
    };
    let in_dir = |dir: &str| path.parent().is_some_and(|p| p.iter().any(|s| s == dir));
    match suite {
        Suite::Node => {
            let Some((stem, ext)) = name.rsplit_once('.') else {
                return false;
            };
            matches!(ext, "js" | "mjs" | "cjs" | "ts" | "mts" | "cts")
                && (in_dir("test")
                    || stem == "test"
                    || stem.starts_with("test-")
                    || stem.ends_with(".test")
                    || stem.ends_with("-test")
                    || stem.ends_with("_test"))
        }
        Suite::Python => name.starts_with("test") && name.ends_with(".py"),
        // Replacing a Rust source module containing inline tests would also
        // undo the implementation. Protect dedicated integration tests only.
        Suite::Cargo => in_dir("tests") && name.ends_with(".rs"),
    }
}

fn linked(meta: &fs::Metadata) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        // Junctions and other reparse points can redirect traversal too.
        meta.file_attributes() & 0x400 != 0
    }
    #[cfg(not(windows))]
    meta.is_symlink()
}

fn ignored(name: &std::ffi::OsStr) -> bool {
    matches!(
        name.to_str(),
        Some(
            ".git"
                | ".agent-hub"
                | ".hg"
                | ".svn"
                | ".venv"
                | "venv"
                | "node_modules"
                | "target"
                | "__pycache__"
                | ".pytest_cache"
                | ".mypy_cache"
                | ".tox"
                | ".next"
                | ".cache"
                | ".turbo"
        )
    )
}

/// Walk real directories only. All paths used to populate the temporary tree
/// originate from read_dir or a validated snapshot, never a client path.
fn walk(root: &Path, mut visit: impl FnMut(&Path, &fs::Metadata) -> Result<()>) -> Result<()> {
    let mut dirs = vec![PathBuf::new()];
    let mut count = 0;
    while let Some(dir) = dirs.pop() {
        for entry in fs::read_dir(root.join(&dir))? {
            let entry = entry?;
            count += 1;
            ensure!(
                count <= MAX_ENTRIES,
                "Too many files to check original tests"
            );
            if ignored(&entry.file_name()) {
                continue;
            }
            let relative = dir.join(entry.file_name());
            let meta = fs::symlink_metadata(entry.path())?;
            if linked(&meta) {
                continue;
            }
            if meta.is_dir() {
                dirs.push(relative);
            } else if meta.is_file() {
                visit(&relative, &meta)?;
            }
        }
    }
    Ok(())
}

impl Snapshot {
    pub fn len(&self) -> usize {
        self.files.len()
    }

    fn capture(root: &Path, identity: &Path, suite: Suite) -> Result<Self> {
        let mut files = BTreeMap::new();
        let mut left = MAX_TEST_BYTES;
        walk(root, |relative, meta| {
            if !is_test(relative, suite) {
                return Ok(());
            }
            ensure!(
                files.len() < MAX_TEST_FILES && meta.len() <= left as u64,
                "Original tests exceed the snapshot limit"
            );
            let mut bytes = Vec::new();
            fs::File::open(root.join(relative))?
                .take(left as u64 + 1)
                .read_to_end(&mut bytes)?;
            left = left
                .checked_sub(bytes.len())
                .context("Original tests exceed the snapshot limit")?;
            files.insert(relative.to_owned(), bytes);
            Ok(())
        })?;
        Ok(Self::from_files(identity, suite, files))
    }

    /// Build a snapshot and digest from an explicit map of original test
    /// files. Shared with delivery snapshot reconstruction from a base commit.
    pub(super) fn from_files(
        identity: &Path,
        suite: Suite,
        files: BTreeMap<PathBuf, Vec<u8>>,
    ) -> Self {
        let mut hash = Sha256::new();
        let mut field = |data: &[u8]| {
            hash.update((data.len() as u64).to_le_bytes());
            hash.update(data);
        };
        field(identity.as_os_str().as_encoded_bytes());
        field(suite.label().as_bytes());
        for (path, data) in &files {
            field(path.as_os_str().as_encoded_bytes());
            field(data);
        }
        Self {
            digest: format!("{:x}", hash.finalize()),
            files,
        }
    }

    pub async fn compare(self: &Arc<Self>, root: &Path, suite: Suite) -> Result<Comparison> {
        let original = self.clone();
        let identity = Baselines::identity(root);
        let root = root.to_owned();
        tokio::task::spawn_blocking(move || {
            let current = Self::capture(&root, &identity, suite)?;
            let mut result = Comparison {
                files: original.len(),
                changed: 0,
                removed: 0,
                paths: vec![],
                replay: false,
            };
            for (path, bytes) in &original.files {
                let now = current.files.get(path);
                if now != Some(bytes) {
                    result.changed += 1;
                    result.removed += usize::from(now.is_none());
                    if result.paths.len() < 6 {
                        result.paths.push(path.to_string_lossy().replace('\\', "/"));
                    }
                }
            }
            Ok(result)
        })
        .await?
    }

    /// Copy candidate code into a disposable tree and overlay original tests.
    /// Never swap files in the user's working tree, even during cancellation.
    pub async fn prepare(self: &Arc<Self>, root: &Path) -> Result<TempDir> {
        let root = root.to_owned();
        let snapshot = self.clone();
        tokio::task::spawn_blocking(move || {
            let temp = tempfile::Builder::new().prefix("navo-replay-").tempdir()?;
            if temp
                .path()
                .canonicalize()?
                .starts_with(root.canonicalize()?)
            {
                bail!("The replay directory must be outside the project");
            }
            let mut left = MAX_COPY_BYTES;
            walk(&root, |relative, meta| {
                let name = relative.file_name().unwrap().to_string_lossy();
                if snapshot.files.contains_key(relative)
                    || name == ".env"
                    || name.starts_with(".env.")
                    || matches!(name.as_ref(), ".npmrc" | ".netrc" | ".pypirc")
                {
                    return Ok(());
                }
                ensure!(meta.len() <= left, "Project exceeds the replay size limit");
                let target = temp.path().join(relative);
                fs::create_dir_all(target.parent().unwrap())?;
                let mut file = fs::File::create_new(&target)?;
                let mut source = fs::File::open(root.join(relative))?.take(left + 1);
                let n = std::io::copy(&mut source, &mut file)?;
                left = left
                    .checked_sub(n)
                    .context("Project exceeds the replay size limit")?;
                #[cfg(unix)]
                fs::set_permissions(target, meta.permissions())?;
                Ok(())
            })?;
            for (path, bytes) in &snapshot.files {
                let target = temp.path().join(path);
                fs::create_dir_all(target.parent().unwrap())?;
                fs::File::create_new(target)?.write_all(bytes)?;
            }
            Ok(temp)
        })
        .await?
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn discovers_dedicated_test_sources() {
        for path in ["test/a.js", "lib/test-sum.mjs", "a.test.cjs", "a_test.js"] {
            assert!(is_test(Path::new(path), Suite::Node));
        }
        assert!(!is_test(Path::new("src/testing.js"), Suite::Node));
        assert!(is_test(Path::new("pkg/test_api.py"), Suite::Python));
        assert!(is_test(Path::new("crate/tests/api.rs"), Suite::Cargo));
        assert!(!is_test(Path::new("crate/src/lib.rs"), Suite::Cargo));
    }

    #[tokio::test]
    async fn replay_uses_candidate_sources_and_cleans_the_copy() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        fs::write(root.join("test_api.py"), "original").unwrap();
        fs::create_dir(root.join("node_modules")).unwrap();
        fs::write(root.join("node_modules/test_pkg.py"), "external").unwrap();
        fs::write(root.join(".env"), "local").unwrap();
        let cache = Baselines::default();
        let baseline = cache.acquire(root, Suite::Python, None).await.unwrap();
        assert_eq!(baseline.len(), 1);
        fs::write(root.join("test_api.py"), "modified").unwrap();
        fs::write(root.join("api.py"), "fixed").unwrap();
        let copy = baseline.prepare(root).await.unwrap();
        let path = copy.path().to_owned();
        assert_eq!(
            fs::read_to_string(path.join("test_api.py")).unwrap(),
            "original"
        );
        assert_eq!(fs::read_to_string(path.join("api.py")).unwrap(), "fixed");
        assert!(!path.join(".env").exists() && !path.join("node_modules").exists());
        drop(copy);
        assert!(!path.exists());
        assert_eq!(
            fs::read_to_string(root.join("test_api.py")).unwrap(),
            "modified"
        );
    }

    #[test]
    fn refuses_partial_baselines() {
        let dir = tempfile::tempdir().unwrap();
        let file = fs::File::create(dir.path().join("oversized.test.js")).unwrap();
        file.set_len(MAX_TEST_BYTES as u64 + 1).unwrap();
        assert!(Snapshot::capture(dir.path(), dir.path(), Suite::Node).is_err());
    }

    #[tokio::test]
    async fn scoped_identity_reuses_project_fingerprints_from_another_root() {
        let project = tempfile::tempdir().unwrap();
        let execution = tempfile::tempdir().unwrap();
        fs::write(project.path().join("test_api.py"), "original").unwrap();
        fs::write(execution.path().join("test_api.py"), "original").unwrap();
        let project_snapshot =
            Snapshot::capture(project.path(), project.path(), Suite::Python).unwrap();
        let cache = Baselines::default();
        // Without a scope the execution path is the identity.
        let unscoped = cache
            .acquire(execution.path(), Suite::Python, None)
            .await
            .unwrap();
        assert_ne!(unscoped.digest, project_snapshot.digest);
        let scoped = Baselines::scope(project.path().to_owned(), async {
            let snapshot = cache
                .acquire(
                    execution.path(),
                    Suite::Python,
                    Some(&project_snapshot.digest),
                )
                .await
                .unwrap();
            // Compare also hashes with the stable identity while reading the worktree.
            let comparison = snapshot
                .compare(execution.path(), Suite::Python)
                .await
                .unwrap();
            (snapshot, comparison)
        })
        .await;
        assert_eq!(scoped.0.digest, project_snapshot.digest);
        assert_eq!(scoped.1.changed, 0);
        assert_eq!(scoped.1.files, 1);
    }

    #[tokio::test]
    async fn restart_recovers_original_tests_from_project_when_candidate_is_tampered() {
        let project = tempfile::tempdir().unwrap();
        let execution = tempfile::tempdir().unwrap();
        fs::write(project.path().join("test_api.py"), "original").unwrap();
        fs::write(execution.path().join("test_api.py"), "original").unwrap();
        let identity = crate::workspace::stable_project_identity(project.path());
        let expected = Snapshot::capture(project.path(), &identity, Suite::Python).unwrap();
        // A restarted process has an empty cache and no kept disk copy.
        fs::write(execution.path().join("test_api.py"), "tampered").unwrap();
        let cache = Baselines::default();
        let recovered = Baselines::scope(identity, async {
            cache
                .acquire(execution.path(), Suite::Python, Some(&expected.digest))
                .await
                .unwrap()
        })
        .await;
        assert_eq!(recovered.digest, expected.digest);
        assert_eq!(
            recovered
                .files
                .get(Path::new("test_api.py"))
                .map(Vec::as_slice),
            Some(&b"original"[..])
        );
        // Recovery reads the project only and never modifies the candidate.
        assert_eq!(
            fs::read_to_string(execution.path().join("test_api.py")).unwrap(),
            "tampered"
        );
    }

    #[tokio::test]
    async fn restart_rejects_when_neither_candidate_nor_project_matches_expected() {
        let project = tempfile::tempdir().unwrap();
        let execution = tempfile::tempdir().unwrap();
        fs::write(project.path().join("test_api.py"), "original").unwrap();
        fs::write(execution.path().join("test_api.py"), "original").unwrap();
        let identity = crate::workspace::stable_project_identity(project.path());
        let expected = Snapshot::capture(project.path(), &identity, Suite::Python).unwrap();
        fs::write(project.path().join("test_api.py"), "changed project").unwrap();
        fs::write(execution.path().join("test_api.py"), "changed candidate").unwrap();
        let cache = Baselines::default();
        let error = Baselines::scope(identity, async {
            cache
                .acquire(execution.path(), Suite::Python, Some(&expected.digest))
                .await
                .err()
                .expect("acquire must fail when neither candidate nor project matches expected")
        })
        .await;
        assert!(error.to_string().contains("Original tests unavailable"));
    }

    #[tokio::test]
    async fn stable_identity_keeps_digest_when_new_run_uses_an_alias_path() {
        let dir = tempfile::tempdir().unwrap();
        let root = crate::workspace::stable_project_identity(dir.path());
        let project = root.join("project");
        fs::create_dir_all(&project).unwrap();
        fs::write(project.join("test_api.py"), "original").unwrap();
        let identity = crate::workspace::stable_project_identity(&project);
        let expected = Snapshot::capture(&project, &identity, Suite::Python).unwrap();
        #[cfg(windows)]
        let alias = PathBuf::from(project.display().to_string().replace('\\', "/"));
        #[cfg(not(windows))]
        let alias = project.clone();
        assert_eq!(crate::workspace::stable_project_identity(&alias), identity);
        let cache = Baselines::default();
        let scoped = Baselines::scope(crate::workspace::stable_project_identity(&alias), async {
            cache
                .acquire(&alias, Suite::Python, Some(&expected.digest))
                .await
                .unwrap()
        })
        .await;
        assert_eq!(scoped.digest, expected.digest);
    }
}
