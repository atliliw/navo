//! Stable local service instance identifier (P0-03).
//!
//! The identifier is generated once with a random UUID and persisted in the
//! application data directory so browser-local drafts can be scoped to this
//! exact service instance rather than guessing ownership from the port.

use std::io::Write;
use std::path::Path;

const INSTANCE_FILE: &str = "instance_id";

/// Read the persisted instance id or create and persist a new random one.
///
/// A missing or corrupted file is replaced atomically. Write failures are
/// reported and the generated id is still returned so the server can start.
pub(crate) fn load_or_create(data_dir: &Path) -> String {
    let path = data_dir.join(INSTANCE_FILE);
    if let Ok(text) = std::fs::read_to_string(&path) {
        let trimmed = text.trim();
        if let Ok(parsed) = uuid::Uuid::parse_str(trimmed) {
            return parsed.to_string();
        }
    }
    let generated = uuid::Uuid::new_v4().to_string();
    if let Err(error) = persist(data_dir, &generated) {
        eprintln!("navo: cannot persist instance id: {error}");
    }
    generated
}

fn persist(data_dir: &Path, id: &str) -> std::io::Result<()> {
    std::fs::create_dir_all(data_dir)?;
    let target = data_dir.join(INSTANCE_FILE);
    if let Ok(meta) = std::fs::symlink_metadata(&target) {
        if crate::workspace::is_link_metadata(&meta) {
            return Err(std::io::Error::new(
                std::io::ErrorKind::Other,
                "instance id path is a symlink",
            ));
        }
    }
    let temp = data_dir.join(format!(".{INSTANCE_FILE}.{}.tmp", uuid::Uuid::new_v4()));
    let mut file = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&temp)?;
    if let Err(error) = file.write_all(id.as_bytes()) {
        let _ = std::fs::remove_file(&temp);
        return Err(error);
    }
    drop(file);
    if let Err(error) = std::fs::rename(&temp, &target) {
        let _ = std::fs::remove_file(&temp);
        return Err(error);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn instance_id_is_stable_across_loads_and_survives_corruption() {
        let dir = tempfile::tempdir().unwrap();
        let first = load_or_create(dir.path());
        assert!(uuid::Uuid::parse_str(&first).is_ok());
        assert_eq!(load_or_create(dir.path()), first);

        std::fs::write(dir.path().join(INSTANCE_FILE), "not-a-uuid").unwrap();
        let regenerated = load_or_create(dir.path());
        assert!(uuid::Uuid::parse_str(&regenerated).is_ok());
        assert_ne!(regenerated, first);
        assert_eq!(load_or_create(dir.path()), regenerated);
    }
}
