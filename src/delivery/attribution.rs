//! Bounded per-session file attribution for parallel coding (P1-01).
//!
//! Only validated project-relative file paths mapped to contributor profile
//! ids are persisted under `<data_dir>/attributions/<session_id>.json`. Raw
//! diffs, file contents, diagnostics and credentials are never stored. Records
//! are filtered to the final changed paths, written atomically, and ignored or
//! sanitized when invalid so they cannot escape the session or inflate credit.

use std::collections::{BTreeMap, BTreeSet};
use std::io::Write;
use std::path::Path;

use anyhow::{bail, Context, Result};
use serde::{Deserialize, Serialize};

use super::api_patch::validate_path;

/// Directory under the application data directory holding attribution records.
const ATTRIBUTION_DIR: &str = "attributions";
/// Current persisted attribution record schema version.
const ATTRIBUTION_VERSION: u32 = 1;
/// Maximum session id length accepted as a record file name.
const MAX_SESSION_ID_LEN: usize = 80;
/// Maximum number of attributed file paths stored for one session.
const MAX_ATTRIBUTED_FILES: usize = 512;
/// Maximum number of contributor ids recorded for one file path.
const MAX_CONTRIBUTORS_PER_PATH: usize = 16;
/// Maximum contributor profile id length accepted.
const MAX_CONTRIBUTOR_ID_LEN: usize = 80;
/// Maximum persisted record size accepted on load.
const MAX_RECORD_BYTES: u64 = 256 * 1024;

/// Persisted attribution payload. It intentionally excludes diffs and content.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
struct AttributionRecord {
    version: u32,
    #[serde(default)]
    contributors: BTreeMap<String, Vec<String>>,
}

/// Validate a session id used as an attribution file name.
fn safe_session_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= MAX_SESSION_ID_LEN
        && id
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'_' || byte == b'-')
}

/// Validate a contributor profile id before persisting or exposing it.
fn safe_contributor_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= MAX_CONTRIBUTOR_ID_LEN
        && id
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'_' || byte == b'-')
}

/// Normalize a set of paths, dropping paths rejected by the safe-path rules.
fn validated_path_set(paths: &[String]) -> BTreeSet<String> {
    paths
        .iter()
        .filter_map(|path| validate_path(path).ok())
        .collect()
}

/// Sanitize one contributor list, deduplicating and bounding its entries.
fn clean_contributors(ids: &[String]) -> Vec<String> {
    let mut clean = Vec::new();
    for id in ids {
        if clean.len() >= MAX_CONTRIBUTORS_PER_PATH {
            break;
        }
        if !safe_contributor_id(id) || clean.iter().any(|existing| existing == id) {
            continue;
        }
        clean.push(id.clone());
    }
    clean
}

/// Persist contributor attribution for `session_id`, keeping only paths that
/// belong to `final_paths` and only safe, bounded contributor ids.
pub(crate) fn persist(
    data_dir: &Path,
    session_id: &str,
    final_paths: &[String],
    contributors: &BTreeMap<String, Vec<String>>,
) -> Result<()> {
    if !safe_session_id(session_id) {
        bail!("Invalid attribution session id");
    }
    let allowed = validated_path_set(final_paths);
    let mut bounded: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for (path, ids) in contributors {
        if bounded.len() >= MAX_ATTRIBUTED_FILES {
            break;
        }
        let Ok(normalized) = validate_path(path) else {
            continue;
        };
        if !allowed.contains(&normalized) {
            continue;
        }
        let clean = clean_contributors(ids);
        if clean.is_empty() {
            continue;
        }
        let entry = bounded.entry(normalized).or_default();
        for id in clean {
            if entry.len() >= MAX_CONTRIBUTORS_PER_PATH {
                break;
            }
            if !entry.iter().any(|existing| existing == &id) {
                entry.push(id);
            }
        }
    }
    write_record(data_dir, session_id, &bounded)
}

/// Load attribution for `session_id`, keeping only entries whose normalized
/// path is one of `final_paths`. Missing records yield an empty map.
pub(crate) fn load(
    data_dir: &Path,
    session_id: &str,
    final_paths: &[String],
) -> Result<BTreeMap<String, Vec<String>>> {
    if !safe_session_id(session_id) {
        bail!("Invalid attribution session id");
    }
    let target = data_dir
        .join(ATTRIBUTION_DIR)
        .join(format!("{session_id}.json"));
    let meta = match std::fs::symlink_metadata(&target) {
        Ok(meta) => meta,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(BTreeMap::new()),
        Err(error) => return Err(error).context("Cannot inspect attribution record"),
    };
    if crate::workspace::is_link_metadata(&meta) || !meta.is_file() {
        bail!("Attribution record must be a regular file");
    }
    if meta.len() > MAX_RECORD_BYTES {
        bail!("Attribution record exceeds the size limit");
    }
    let bytes = std::fs::read(&target).context("Cannot read attribution record")?;
    if bytes.len() as u64 > MAX_RECORD_BYTES {
        bail!("Attribution record exceeds the size limit");
    }
    let record: AttributionRecord =
        serde_json::from_slice(&bytes).context("Invalid attribution record")?;
    if record.version != ATTRIBUTION_VERSION {
        bail!("Unsupported attribution record version");
    }
    let allowed = validated_path_set(final_paths);
    let mut filtered: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for (path, ids) in record.contributors {
        if filtered.len() >= MAX_ATTRIBUTED_FILES {
            break;
        }
        let Ok(normalized) = validate_path(&path) else {
            continue;
        };
        if !allowed.contains(&normalized) {
            continue;
        }
        let clean = clean_contributors(&ids);
        if clean.is_empty() {
            continue;
        }
        let entry = filtered.entry(normalized).or_default();
        for id in clean {
            if entry.len() >= MAX_CONTRIBUTORS_PER_PATH {
                break;
            }
            if !entry.iter().any(|existing| existing == &id) {
                entry.push(id);
            }
        }
    }
    Ok(filtered)
}

/// Atomically replace one session's attribution record.
fn write_record(
    data_dir: &Path,
    session_id: &str,
    contributors: &BTreeMap<String, Vec<String>>,
) -> Result<()> {
    let dir = data_dir.join(ATTRIBUTION_DIR);
    std::fs::create_dir_all(&dir).context("Cannot create attribution directory")?;
    if let Ok(meta) = std::fs::symlink_metadata(&dir) {
        if crate::workspace::is_link_metadata(&meta) || !meta.is_dir() {
            bail!("Attribution directory must be a regular directory");
        }
    }
    let target = dir.join(format!("{session_id}.json"));
    if let Ok(meta) = std::fs::symlink_metadata(&target) {
        if crate::workspace::is_link_metadata(&meta) {
            bail!("Refusing to replace a symlinked attribution record");
        }
    }
    let temp = dir.join(format!(".{session_id}.{}.tmp", uuid::Uuid::new_v4()));
    let record = AttributionRecord {
        version: ATTRIBUTION_VERSION,
        contributors: contributors.clone(),
    };
    let bytes = serde_json::to_vec_pretty(&record)?;
    if let Err(error) = write_private(&temp, &bytes) {
        let _ = std::fs::remove_file(&temp);
        return Err(error).context("Cannot write attribution record");
    }
    if let Err(error) = std::fs::rename(&temp, &target) {
        let _ = std::fs::remove_file(&temp);
        return Err(error).context("Cannot replace attribution record");
    }
    Ok(())
}

/// Create a new private file and flush its contents to disk.
fn write_private(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        let mut file = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(path)?;
        file.write_all(bytes)?;
        file.sync_all()?;
        Ok(())
    }
    #[cfg(not(unix))]
    {
        let mut file = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(path)?;
        file.write_all(bytes)?;
        file.sync_all()?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn contributors(entries: &[(&str, &[&str])]) -> BTreeMap<String, Vec<String>> {
        entries
            .iter()
            .map(|(path, ids)| {
                (
                    (*path).to_owned(),
                    ids.iter().map(|id| (*id).to_owned()).collect(),
                )
            })
            .collect()
    }

    fn strings(values: &[&str]) -> Vec<String> {
        values.iter().map(|value| (*value).to_owned()).collect()
    }

    #[test]
    fn persists_only_final_valid_paths_and_safe_contributors() {
        let dir = tempfile::tempdir().unwrap();
        let final_paths = strings(&["shipping.js", "cart.js", "../escape.js"]);
        let map = contributors(&[
            ("shipping.js", &["w1", "w1", "bad id"]),
            ("cart.js", &["w2"]),
            ("extra.js", &["w2"]),
            ("../escape.js", &["w1"]),
            ("/absolute.js", &["w1"]),
            (".git/config", &["w1"]),
        ]);
        persist(dir.path(), "session-1", &final_paths, &map).unwrap();

        let raw = std::fs::read_to_string(dir.path().join(ATTRIBUTION_DIR).join("session-1.json"))
            .unwrap();
        assert!(!raw.contains("extra.js"), "{raw}");
        assert!(!raw.contains("escape.js"), "{raw}");
        assert!(!raw.contains("absolute.js"), "{raw}");
        assert!(!raw.contains("bad id"), "{raw}");

        let loaded = load(
            dir.path(),
            "session-1",
            &strings(&["shipping.js", "cart.js", "extra.js"]),
        )
        .unwrap();
        assert_eq!(loaded.len(), 2, "{loaded:?}");
        assert_eq!(loaded.get("shipping.js"), Some(&strings(&["w1"])));
        assert_eq!(loaded.get("cart.js"), Some(&strings(&["w2"])));
        assert!(!loaded.contains_key("extra.js"));
        assert!(!loaded.contains_key("../escape.js"));
    }

    #[test]
    fn load_filters_to_final_actual_paths_and_ignores_unsafe_entries() {
        let dir = tempfile::tempdir().unwrap();
        let records = dir.path().join(ATTRIBUTION_DIR);
        std::fs::create_dir_all(&records).unwrap();
        let raw = serde_json::json!({
            "version": ATTRIBUTION_VERSION,
            "contributors": {
                "shipping.js": ["w1"],
                "cart.js": ["w2", "w2", "bad id"],
                "../escape.js": ["w1"],
                "/absolute.js": ["w1"],
                "a\\b.js": ["w1"],
                ".git/config": ["w1"],
                "dropped.js": ["w2"]
            }
        });
        std::fs::write(
            records.join("session-raw.json"),
            serde_json::to_vec(&raw).unwrap(),
        )
        .unwrap();

        let loaded = load(
            dir.path(),
            "session-raw",
            &strings(&["shipping.js", "cart.js", "extra.js"]),
        )
        .unwrap();
        assert_eq!(loaded.len(), 2, "{loaded:?}");
        assert_eq!(loaded.get("shipping.js"), Some(&strings(&["w1"])));
        assert_eq!(loaded.get("cart.js"), Some(&strings(&["w2"])));
        assert!(!loaded.contains_key("dropped.js"));
        assert!(!loaded.contains_key("extra.js"));
    }

    #[test]
    fn rejects_unsafe_session_ids_and_bounds_records() {
        let dir = tempfile::tempdir().unwrap();
        let map = contributors(&[("shipping.js", &["w1"])]);
        assert!(persist(dir.path(), "../session", &strings(&["shipping.js"]), &map).is_err());
        assert!(persist(dir.path(), "", &strings(&["shipping.js"]), &map).is_err());
        assert!(persist(
            dir.path(),
            &"a".repeat(MAX_SESSION_ID_LEN + 1),
            &strings(&["shipping.js"]),
            &map
        )
        .is_err());
        assert!(load(dir.path(), "../session", &strings(&["shipping.js"])).is_err());

        let many_ids: Vec<String> = (0..=MAX_CONTRIBUTORS_PER_PATH)
            .map(|index| format!("w{index}"))
            .collect();
        let mut bounded = BTreeMap::new();
        bounded.insert("shipping.js".to_owned(), many_ids);
        persist(
            dir.path(),
            "session-ids",
            &strings(&["shipping.js"]),
            &bounded,
        )
        .unwrap();
        let loaded = load(dir.path(), "session-ids", &strings(&["shipping.js"])).unwrap();
        assert_eq!(
            loaded.get("shipping.js").map(Vec::len),
            Some(MAX_CONTRIBUTORS_PER_PATH)
        );

        let mut many_paths = BTreeMap::new();
        let mut paths = Vec::new();
        for index in 0..=MAX_ATTRIBUTED_FILES {
            let path = format!("files/{index}.js");
            paths.push(path.clone());
            many_paths.insert(path, strings(&["w1"]));
        }
        persist(dir.path(), "session-paths", &paths, &many_paths).unwrap();
        let loaded = load(dir.path(), "session-paths", &paths).unwrap();
        assert_eq!(loaded.len(), MAX_ATTRIBUTED_FILES);
    }

    #[test]
    fn overwrites_atomically_and_rejects_invalid_records() {
        let dir = tempfile::tempdir().unwrap();
        let paths = strings(&["shipping.js"]);
        let first = contributors(&[("shipping.js", &["w1"])]);
        persist(dir.path(), "session-overwrite", &paths, &first).unwrap();
        let updated = contributors(&[("shipping.js", &["w1", "w2"])]);
        persist(dir.path(), "session-overwrite", &paths, &updated).unwrap();
        let loaded = load(dir.path(), "session-overwrite", &paths).unwrap();
        assert_eq!(loaded.get("shipping.js"), Some(&strings(&["w1", "w2"])));
        let entries: Vec<String> = std::fs::read_dir(dir.path().join(ATTRIBUTION_DIR))
            .unwrap()
            .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        assert!(
            entries.iter().all(|name| !name.ends_with(".tmp")),
            "temporary files must be cleaned up: {entries:?}"
        );

        std::fs::write(
            dir.path().join(ATTRIBUTION_DIR).join("session-broken.json"),
            b"{not json",
        )
        .unwrap();
        assert!(load(dir.path(), "session-broken", &paths).is_err());

        let wrong_version = serde_json::json!({
            "version": ATTRIBUTION_VERSION + 1,
            "contributors": {"shipping.js": ["w1"]}
        });
        std::fs::write(
            dir.path()
                .join(ATTRIBUTION_DIR)
                .join("session-version.json"),
            serde_json::to_vec(&wrong_version).unwrap(),
        )
        .unwrap();
        assert!(load(dir.path(), "session-version", &paths).is_err());
        assert!(load(dir.path(), "session-missing", &paths)
            .unwrap()
            .is_empty());
    }
}
