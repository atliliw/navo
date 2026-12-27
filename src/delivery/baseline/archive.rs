//! Explicitly retained originals for the Windows desktop. The filename is a
//! digest, and the encrypted payload includes both relative names and bytes.
use super::{is_test, linked, Baselines, Snapshot, Suite, MAX_TEST_BYTES, MAX_TEST_FILES};
use anyhow::{ensure, Context, Result};
use std::collections::BTreeMap;
use std::fs;
use std::io::{Read, Write};
use std::path::{Component, Path, PathBuf};
use std::ptr::{null, null_mut};
use windows_sys::Win32::Foundation::LocalFree;
use windows_sys::Win32::Security::Cryptography::{
    CryptProtectData, CryptUnprotectData, CRYPTPROTECT_UI_FORBIDDEN, CRYPT_INTEGER_BLOB,
};

const MAX_SAVED: usize = 8;
const MAX_INDEX: usize = 1024 * 1024;
const MAX_ENVELOPE: usize = MAX_TEST_BYTES + MAX_INDEX + 64 * 1024;
const UNREADABLE: &str =
    "Cannot read the saved originals. Remove the saved copy and restore the original tests.";

pub(super) struct Archive(PathBuf);

impl Baselines {
    pub(crate) async fn saved(&self) -> Result<Vec<String>> {
        let archive = self.archive.clone().context("Storage unavailable")?;
        tokio::task::spawn_blocking(move || archive.keys()).await?
    }

    pub(crate) async fn set_saved(
        &self,
        root: &Path,
        suite: Suite,
        key: &str,
        keep: bool,
    ) -> Result<()> {
        let archive = self.archive.clone().context("Storage unavailable")?;
        let key = key.to_owned();
        if !keep {
            return tokio::task::spawn_blocking(move || archive.remove(&key)).await?;
        }
        let identity = Self::identity(root);
        let snapshot = self.acquire(root, suite, Some(&key)).await?;
        let root = root.to_owned();
        tokio::task::spawn_blocking(move || archive.save(&root, &identity, suite, &snapshot))
            .await?
    }
}

fn valid_key(key: &str) -> bool {
    key.len() == 64
        && key
            .bytes()
            .all(|c| c.is_ascii_hexdigit() && !c.is_ascii_uppercase())
}

impl Archive {
    pub(super) fn new(path: PathBuf) -> Self {
        Self(path)
    }

    fn path(&self, key: &str) -> Result<PathBuf> {
        ensure!(valid_key(key), "Invalid original test fingerprint");
        if self.0.try_exists()? {
            let meta = fs::symlink_metadata(&self.0)?;
            ensure!(
                meta.is_dir() && !linked(&meta),
                "Invalid originals directory"
            );
        }
        Ok(self.0.join(format!("{key}.navo")))
    }

    fn keys(&self) -> Result<Vec<String>> {
        if !self.0.try_exists()? {
            return Ok(Vec::new());
        }
        ensure!(
            !linked(&fs::symlink_metadata(&self.0)?),
            "Invalid originals directory"
        );
        let mut keys = Vec::new();
        for entry in fs::read_dir(&self.0)? {
            let entry = entry?;
            let name = entry.file_name();
            let Some(key) = name.to_str().and_then(|s| s.strip_suffix(".navo")) else {
                continue;
            };
            if valid_key(key) && entry.file_type()?.is_file() {
                keys.push(key.to_owned());
            }
        }
        Ok(keys)
    }

    fn remove(&self, key: &str) -> Result<()> {
        let path = self.path(key)?;
        if path.try_exists()? {
            ensure!(!linked(&fs::symlink_metadata(&path)?), "Invalid saved copy");
            fs::remove_file(path)?;
        }
        Ok(())
    }

    fn save(&self, root: &Path, identity: &Path, suite: Suite, snapshot: &Snapshot) -> Result<()> {
        let path = self.path(&snapshot.digest)?;
        if path.try_exists()? {
            self.load(identity, suite, &snapshot.digest)?;
            return Ok(());
        }
        ensure!(
            self.keys()?.len() < MAX_SAVED,
            "Eight originals already saved. Remove one in Delivery first."
        );
        fs::create_dir_all(&self.0)?;
        ensure!(
            !self.0.canonicalize()?.starts_with(root.canonicalize()?),
            "Cannot keep originals inside the project"
        );
        let mut bytes = encode(snapshot)?;
        let sealed = dpapi(&mut bytes, true)?;
        ensure!(
            sealed.len() <= MAX_ENVELOPE,
            "Saved originals exceed the size limit"
        );
        // Write only ciphertext. An interrupted write cannot replace a good copy.
        let mut file = tempfile::NamedTempFile::new_in(&self.0)?;
        file.write_all(&sealed)?;
        file.as_file().sync_all()?;
        file.persist_noclobber(path)?;
        Ok(())
    }

    pub(super) fn load(
        &self,
        identity: &Path,
        suite: Suite,
        key: &str,
    ) -> Result<Option<Snapshot>> {
        let path = self.path(key)?;
        if !path.try_exists()? {
            return Ok(None);
        }
        let meta = fs::symlink_metadata(&path)?;
        ensure!(
            !linked(&meta) && meta.is_file() && meta.len() <= MAX_ENVELOPE as u64,
            UNREADABLE
        );
        let mut sealed = Vec::new();
        fs::File::open(&path)?
            .take(MAX_ENVELOPE as u64 + 1)
            .read_to_end(&mut sealed)?;
        ensure!(
            !sealed.is_empty() && sealed.len() <= MAX_ENVELOPE,
            UNREADABLE
        );
        let bytes = dpapi(&mut sealed, false).map_err(|_| anyhow::anyhow!(UNREADABLE))?;
        let snapshot = decode(&bytes, identity, suite).map_err(|_| anyhow::anyhow!(UNREADABLE))?;
        ensure!(snapshot.digest == key, UNREADABLE);
        Ok(Some(snapshot))
    }
}

// The JSON index has a bounded length. Append raw bytes to avoid multiplying
// memory and disk usage by representing each byte as a JSON number.
fn encode(snapshot: &Snapshot) -> Result<Vec<u8>> {
    let entries: Vec<_> = snapshot
        .files
        .iter()
        .map(|(path, data)| (path, data.len()))
        .collect();
    let index = serde_json::to_vec(&entries)?;
    ensure!(index.len() <= MAX_INDEX, "Original test index is too large");
    let mut bytes = (index.len() as u32).to_le_bytes().to_vec();
    bytes.extend_from_slice(&index);
    for data in snapshot.files.values() {
        bytes.extend_from_slice(data);
    }
    Ok(bytes)
}

fn decode(mut bytes: &[u8], root: &Path, suite: Suite) -> Result<Snapshot> {
    let mut length = [0; 4];
    bytes.read_exact(&mut length)?;
    let size = u32::from_le_bytes(length) as usize;
    ensure!(size <= MAX_INDEX && size <= bytes.len(), UNREADABLE);
    let (index, mut body) = bytes.split_at(size);
    let entries: Vec<(PathBuf, usize)> = serde_json::from_slice(index)?;
    ensure!(
        !entries.is_empty() && entries.len() <= MAX_TEST_FILES && body.len() <= MAX_TEST_BYTES,
        UNREADABLE
    );
    let mut files = BTreeMap::new();
    for (path, len) in entries {
        ensure!(
            path.components().all(|c| matches!(c, Component::Normal(_)))
                && !path.to_string_lossy().contains(':')
                && is_test(&path, suite)
                && len <= body.len(),
            UNREADABLE
        );
        let (data, rest) = body.split_at(len);
        ensure!(files.insert(path, data.to_vec()).is_none(), UNREADABLE);
        body = rest;
    }
    ensure!(body.is_empty(), UNREADABLE);
    Ok(Snapshot::from_files(root, suite, files))
}

/// Use Windows account protection without machine-wide access or UI prompts.
fn dpapi(bytes: &mut [u8], protect: bool) -> Result<Vec<u8>> {
    let input = CRYPT_INTEGER_BLOB {
        cbData: bytes.len().try_into()?,
        pbData: bytes.as_mut_ptr(),
    };
    let mut output = CRYPT_INTEGER_BLOB::default();
    // SAFETY: input borrows a live contiguous buffer for the synchronous call.
    // Both APIs allocate the output with LocalAlloc and return its exact length.
    unsafe {
        let ok = if protect {
            CryptProtectData(
                &input,
                null(),
                null(),
                null(),
                null(),
                CRYPTPROTECT_UI_FORBIDDEN,
                &mut output,
            )
        } else {
            CryptUnprotectData(
                &input,
                null_mut(),
                null(),
                null(),
                null(),
                CRYPTPROTECT_UI_FORBIDDEN,
                &mut output,
            )
        };
        if ok == 0 {
            return Err(std::io::Error::last_os_error().into());
        }
        ensure!(!output.pbData.is_null(), UNREADABLE);
        let result = std::slice::from_raw_parts(output.pbData, output.cbData as usize).to_vec();
        LocalFree(output.pbData.cast());
        Ok(result)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_broken_copy_never_resets_the_original() {
        let folder = tempfile::tempdir().unwrap();
        let root = folder.path().join("project");
        fs::create_dir(&root).unwrap();
        fs::write(root.join("test_total.py"), "original").unwrap();
        let archive = Archive::new(folder.path().join("kept"));
        let original = Snapshot::capture(&root, &root, Suite::Python).unwrap();
        archive
            .save(&root, &root, Suite::Python, &original)
            .unwrap();
        let key = &original.digest;
        assert!(archive.load(folder.path(), Suite::Python, key).is_err());
        assert!(archive.load(&root, Suite::Node, key).is_err());
        fs::write(archive.path(key).unwrap(), "truncated").unwrap();
        assert!(archive.load(&root, Suite::Python, key).is_err());
        assert!(archive.path("../project/test_total.py").is_err());
    }

    #[test]
    fn saved_originals_reuse_the_stable_project_identity() {
        let folder = tempfile::tempdir().unwrap();
        let project = folder.path().join("project");
        let worktree = folder.path().join("worktree");
        fs::create_dir(&project).unwrap();
        fs::create_dir(&worktree).unwrap();
        fs::write(project.join("test_total.py"), "original").unwrap();
        fs::write(worktree.join("test_total.py"), "original").unwrap();
        let original = Snapshot::capture(&project, &project, Suite::Python).unwrap();
        let archive = Archive::new(folder.path().join("kept"));
        archive
            .save(&project, &project, Suite::Python, &original)
            .unwrap();
        let restored = archive
            .load(&project, Suite::Python, &original.digest)
            .unwrap()
            .unwrap();
        assert_eq!(restored.digest, original.digest);
        assert_eq!(restored.len(), 1);
        // Loading with the worktree path as identity cannot claim the same key.
        assert!(archive
            .load(&worktree, Suite::Python, &original.digest)
            .is_err());
    }

    #[test]
    fn rejects_non_project_paths_and_malformed_lengths() {
        let root = Path::new("workspace");
        for name in [
            "../test_bad.py",
            r"C:\test_bad.py",
            "test_bad.py:more.py",
            "not-a-test",
        ] {
            let files = BTreeMap::from([(PathBuf::from(name), vec![42])]);
            let bytes = encode(&Snapshot::from_files(root, Suite::Python, files)).unwrap();
            assert!(decode(&bytes, root, Suite::Python).is_err());
        }
        assert!(decode(&[255; 6], root, Suite::Python).is_err());
    }

    #[test]
    fn full_storage_does_not_evict_a_retained_copy() {
        let folder = tempfile::tempdir().unwrap();
        let root = folder.path().join("project");
        fs::create_dir(&root).unwrap();
        let archive = Archive::new(folder.path().join("kept"));
        for n in 0..=MAX_SAVED {
            fs::write(root.join("one.test.js"), n.to_string()).unwrap();
            let snapshot = Snapshot::capture(&root, &root, Suite::Node).unwrap();
            assert_eq!(
                archive.save(&root, &root, Suite::Node, &snapshot).is_ok(),
                n < MAX_SAVED
            );
        }
        assert_eq!(archive.keys().unwrap().len(), MAX_SAVED);
    }
}
