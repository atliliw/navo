//! Revisioned, atomically saved connection metadata and credential orchestration.

use std::fs;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, MutexGuard};

use serde::{Deserialize, Serialize};

use super::address::{normalize_address, validate_model};
use super::secret::{self, StagedSecret};
use super::{
    validate_connection_id, Connection, ConnectionError, SaveConnection, TestCall, TestConnection,
};

const STORE_FILE: &str = "connections.json";
const STORE_VERSION: u64 = 1;
const MAX_STORE_BYTES: usize = 2 * 1024 * 1024;
const MAX_CONNECTIONS: usize = 512;
const MAX_NAME_CHARS: usize = 80;
const MAX_KEY_CHARS: usize = 4096;
const STORE_CHANGED: &str = "Connection changed. Reload before editing.";

/// Serialize read-modify-write operations in this process. Store writes use a
/// temp file and atomic rename so readers never observe partial JSON.
static STORE_LOCK: Mutex<()> = Mutex::new(());

#[derive(Clone, Debug, Serialize, Deserialize)]
struct StoredConnection {
    id: String,
    name: String,
    base_url: String,
    endpoint: String,
    protocol: String,
    auth_mode: String,
    #[serde(default = "default_enabled")]
    enabled: bool,
    #[serde(default)]
    stream: bool,
    revision: u64,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
struct Store {
    #[serde(default = "default_version")]
    version: u64,
    #[serde(default)]
    connections: Vec<StoredConnection>,
}

impl Default for Store {
    fn default() -> Self {
        Self {
            version: STORE_VERSION,
            connections: Vec::new(),
        }
    }
}

fn default_version() -> u64 {
    STORE_VERSION
}

fn default_enabled() -> bool {
    true
}

enum KeyChange {
    Keep,
    Remove,
    Set(String),
}

fn lock() -> MutexGuard<'static, ()> {
    STORE_LOCK.lock().unwrap_or_else(|error| error.into_inner())
}

fn store_path(data_dir: &Path) -> PathBuf {
    data_dir.join(STORE_FILE)
}

fn read_store(data_dir: &Path) -> Result<Store, ConnectionError> {
    let path = store_path(data_dir);
    let meta = match fs::symlink_metadata(&path) {
        Ok(meta) => meta,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(Store::default()),
        Err(_) => {
            return Err(ConnectionError::Internal(
                "Cannot read connection storage".into(),
            ));
        }
    };
    if meta.file_type().is_symlink() || !meta.is_file() {
        return Err(ConnectionError::Internal(
            "Invalid connection storage file".into(),
        ));
    }
    let mut bytes = Vec::new();
    fs::File::open(&path)
        .and_then(|file| {
            file.take(MAX_STORE_BYTES as u64 + 1)
                .read_to_end(&mut bytes)
        })
        .map_err(|_| ConnectionError::Internal("Cannot read connection storage".into()))?;
    if bytes.len() > MAX_STORE_BYTES {
        return Err(ConnectionError::Internal(
            "Connection storage is too large".into(),
        ));
    }
    let mut store: Store = serde_json::from_slice(&bytes).map_err(|error| {
        eprintln!("navo: cannot parse connection storage: {error}");
        ConnectionError::Internal("Cannot read connection storage".into())
    })?;
    if store.version > STORE_VERSION {
        return Err(ConnectionError::Internal(
            "Connection storage uses an unsupported version".into(),
        ));
    }
    store.version = STORE_VERSION;
    if store.connections.len() > MAX_CONNECTIONS {
        return Err(ConnectionError::Internal(
            "Too many saved connections".into(),
        ));
    }
    let mut ids = std::collections::HashSet::new();
    for connection in &store.connections {
        if !validate_connection_id(&connection.id) || !ids.insert(connection.id.as_str()) {
            return Err(ConnectionError::Internal(
                "Connection storage contains an invalid entry".into(),
            ));
        }
    }
    Ok(store)
}

fn write_store(data_dir: &Path, store: &Store) -> Result<(), ConnectionError> {
    fs::create_dir_all(data_dir).map_err(|error| {
        eprintln!(
            "navo: cannot create connection storage directory {}: {error}",
            data_dir.display()
        );
        ConnectionError::Internal("Cannot save connection storage".into())
    })?;
    let path = store_path(data_dir);
    let bytes = serde_json::to_vec_pretty(store)
        .map_err(|_| ConnectionError::Internal("Cannot save connection storage".into()))?;
    let temp = data_dir.join(format!(".connections-{}.tmp", uuid::Uuid::new_v4()));
    let write = || -> std::io::Result<()> {
        let mut file = fs::File::create(&temp)?;
        file.write_all(&bytes)?;
        file.sync_all()
    };
    if write().is_err() {
        let _ = fs::remove_file(&temp);
        return Err(ConnectionError::Internal(
            "Cannot save connection storage".into(),
        ));
    }
    if fs::rename(&temp, &path).is_err() {
        let _ = fs::remove_file(&temp);
        return Err(ConnectionError::Internal(
            "Cannot save connection storage".into(),
        ));
    }
    Ok(())
}

fn to_connection(
    data_dir: &Path,
    stored: &StoredConnection,
) -> Result<Connection, ConnectionError> {
    let has_key = stored.auth_mode != "none" && secret::exists(data_dir, &stored.id)?;
    Ok(preview_connection(stored).with_has_key(has_key))
}

fn preview_connection(stored: &StoredConnection) -> Connection {
    Connection {
        id: stored.id.clone(),
        name: stored.name.clone(),
        base_url: stored.base_url.clone(),
        endpoint: stored.endpoint.clone(),
        protocol: stored.protocol.clone(),
        auth_mode: stored.auth_mode.clone(),
        enabled: stored.enabled,
        stream: stored.stream,
        has_key: false,
        revision: stored.revision,
    }
}

impl Connection {
    fn with_has_key(mut self, has_key: bool) -> Self {
        self.has_key = has_key;
        self
    }
}

fn validate_name(raw: &str) -> Result<String, ConnectionError> {
    let name = raw.trim();
    if name.is_empty()
        || name.chars().count() > MAX_NAME_CHARS
        || name.chars().any(|c| c.is_control())
    {
        return Err(ConnectionError::Invalid(format!(
            "Connection name is required and must be at most {MAX_NAME_CHARS} characters"
        )));
    }
    Ok(name.to_owned())
}

fn key_change(raw: Option<String>) -> Result<KeyChange, ConnectionError> {
    let Some(raw) = raw else {
        return Ok(KeyChange::Keep);
    };
    if raw.chars().any(|c| c.is_control()) {
        return Err(ConnectionError::Invalid(
            "API key contains invalid characters".into(),
        ));
    }
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Ok(KeyChange::Remove);
    }
    if trimmed.chars().count() > MAX_KEY_CHARS {
        return Err(ConnectionError::Invalid("API key is too long".into()));
    }
    if trimmed.chars().any(|c| c.is_whitespace()) {
        return Err(ConnectionError::Invalid(
            "API key must not contain whitespace".into(),
        ));
    }
    Ok(KeyChange::Set(trimmed.to_owned()))
}

fn lookup(data_dir: &Path, id: &str) -> Result<Option<Connection>, ConnectionError> {
    let _guard = lock();
    if !validate_connection_id(id) {
        return Ok(None);
    }
    let store = read_store(data_dir)?;
    store
        .connections
        .iter()
        .find(|stored| stored.id == id)
        .map(|stored| to_connection(data_dir, stored))
        .transpose()
}

pub(crate) fn get(data_dir: &Path, id: &str) -> Result<Connection, ConnectionError> {
    lookup(data_dir, id)?.ok_or_else(|| ConnectionError::NotFound("Connection not found".into()))
}

pub(crate) fn list(data_dir: &Path) -> Result<Vec<Connection>, ConnectionError> {
    let _guard = lock();
    let store = read_store(data_dir)?;
    store
        .connections
        .iter()
        .map(|stored| to_connection(data_dir, stored))
        .collect()
}

pub(crate) fn secret(
    data_dir: &Path,
    connection: &Connection,
) -> Result<Option<String>, ConnectionError> {
    let _guard = lock();
    if !validate_connection_id(&connection.id) {
        return Err(ConnectionError::NotFound("Connection not found".into()));
    }
    let store = read_store(data_dir)?;
    let stored = store
        .connections
        .iter()
        .find(|stored| stored.id == connection.id)
        .ok_or_else(|| ConnectionError::NotFound("Connection not found".into()))?;
    if stored.revision != connection.revision {
        return Err(ConnectionError::Conflict(
            "Connection changed. Refresh before using its API key.".into(),
        ));
    }
    if stored.protocol != connection.protocol || stored.endpoint != connection.endpoint {
        return Err(ConnectionError::Credential(
            "The saved API key does not match this connection address. Enter the key again.".into(),
        ));
    }
    // Explicit no-auth connections never receive a stored key, even if an
    // orphaned credential file exists.
    if stored.auth_mode == "none" || connection.auth_mode == "none" {
        return Ok(None);
    }
    if stored.auth_mode != connection.auth_mode {
        return Err(ConnectionError::Credential(
            "The saved API key does not match this connection configuration. Enter the key again."
                .into(),
        ));
    }
    secret::load(data_dir, connection)
}

pub(crate) fn save(data_dir: &Path, input: SaveConnection) -> Result<Connection, ConnectionError> {
    let _guard = lock();
    let mut store = read_store(data_dir)?;
    let old_store = store.clone();

    let id = match input.id {
        Some(raw) => {
            if !validate_connection_id(&raw) {
                return Err(ConnectionError::Invalid("Invalid connection id".into()));
            }
            raw
        }
        None => format!("conn-{}", uuid::Uuid::new_v4()),
    };
    let existing_index = store
        .connections
        .iter()
        .position(|connection| connection.id == id);
    match existing_index {
        Some(index) => {
            let current = store.connections[index].revision;
            match input.revision {
                Some(revision) if revision == current => {}
                _ => return Err(ConnectionError::Conflict(STORE_CHANGED.into())),
            }
        }
        None => {
            if input.revision.unwrap_or(0) != 0 {
                return Err(ConnectionError::NotFound("Connection not found".into()));
            }
        }
    }

    let name = validate_name(&input.name)?;
    let protocol = input.protocol.trim().to_owned();
    let auth_mode = input.auth_mode.trim().to_owned();
    let address = normalize_address(&input.base_url, &protocol, &auth_mode)?;
    let change = key_change(input.api_key)?;
    let destination_changed = match existing_index {
        Some(index) => {
            let old = &store.connections[index];
            old.protocol != protocol || old.endpoint != address.endpoint
        }
        None => true,
    };
    let key_action = match (auth_mode == "none", existing_index.is_some(), change) {
        (true, _, _) => KeyChange::Remove,
        // Never carry a credential to a new address or protocol.
        (false, true, KeyChange::Keep) if destination_changed => KeyChange::Remove,
        // A fresh connection must not pick up an orphaned secret file.
        (false, false, KeyChange::Keep) => KeyChange::Remove,
        (false, _, change) => change,
    };
    let revision = match existing_index {
        Some(index) => store.connections[index]
            .revision
            .checked_add(1)
            .ok_or_else(|| ConnectionError::Internal("Connection revision overflow".into()))?,
        None => 1,
    };
    let stored = StoredConnection {
        id: id.clone(),
        name,
        base_url: address.base_url,
        endpoint: address.endpoint,
        protocol,
        auth_mode,
        enabled: input.enabled,
        stream: input.stream,
        revision,
    };
    let preview = preview_connection(&stored);
    let mut staged: Option<StagedSecret> = match &key_action {
        KeyChange::Set(key) => Some(secret::stage(data_dir, &preview, key)?),
        KeyChange::Keep | KeyChange::Remove => None,
    };

    match existing_index {
        Some(index) => store.connections[index] = stored.clone(),
        None => store.connections.push(stored.clone()),
    }
    if let Err(error) = write_store(data_dir, &store) {
        if let Some(staged) = staged.take() {
            staged.discard();
        }
        return Err(error);
    }

    let secret_result = match key_action {
        KeyChange::Set(_) => staged
            .take()
            .expect("staged secret exists for Set")
            .commit(),
        KeyChange::Remove => secret::remove(data_dir, &id),
        KeyChange::Keep => Ok(()),
    };
    if let Err(error) = secret_result {
        if let Err(rollback) = write_store(data_dir, &old_store) {
            eprintln!(
                "navo: failed to roll back connection store after credential error: {rollback}"
            );
        }
        return Err(error);
    }
    to_connection(data_dir, &stored)
}

fn connection_references(data_dir: &Path, id: &str) -> Result<Vec<String>, ConnectionError> {
    let path = data_dir.join("registry.json");
    let bytes = match fs::read(&path) {
        Ok(bytes) => bytes,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(_) => {
            return Err(ConnectionError::Internal(
                "Cannot verify whether the connection is in use".into(),
            ));
        }
    };
    let value: serde_json::Value = serde_json::from_slice(&bytes).map_err(|error| {
        eprintln!("navo: cannot parse registry while deleting connection: {error}");
        ConnectionError::Internal("Cannot verify whether the connection is in use".into())
    })?;
    let mut names = Vec::new();
    let mut bound_profiles = Vec::new();
    if let Some(profiles) = value
        .get("profiles")
        .and_then(|profiles| profiles.as_array())
    {
        for profile in profiles {
            if profile
                .get("connection_id")
                .and_then(|value| value.as_str())
                != Some(id)
            {
                continue;
            }
            if let Some(profile_id) = profile.get("id").and_then(|value| value.as_str()) {
                bound_profiles.push(profile_id.to_owned());
            }
            let name = profile
                .get("name")
                .and_then(|value| value.as_str())
                .filter(|name| !name.trim().is_empty())
                .or_else(|| profile.get("id").and_then(|value| value.as_str()))
                .unwrap_or("Unnamed agent");
            if !names.iter().any(|existing| existing == name) {
                names.push(name.to_owned());
            }
        }
    }
    if bound_profiles.is_empty() {
        return Ok(names);
    }
    // Project policies only reference profiles. Report projects whose saved
    // role choices still point at an agent bound to this connection.
    let policy_path = data_dir.join("project-policy.json");
    let policy_bytes = match fs::read(&policy_path) {
        Ok(bytes) => bytes,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(names),
        Err(_) => return Ok(names),
    };
    let Ok(policies) = serde_json::from_slice::<serde_json::Value>(&policy_bytes) else {
        return Ok(names);
    };
    let Some(policies) = policies.as_object() else {
        return Ok(names);
    };
    let references_profile = |value: Option<&serde_json::Value>| {
        value
            .and_then(|entry| entry.as_str())
            .is_some_and(|entry| bound_profiles.iter().any(|profile| profile == entry))
    };
    for (project, policy) in policies {
        if references_profile(policy.get("implementer_id"))
            || references_profile(policy.get("diagnostician_id"))
            || references_profile(policy.get("repair_target"))
        {
            let label = format!("project {project}");
            if !names.iter().any(|existing| existing == &label) {
                names.push(label);
            }
        }
    }
    Ok(names)
}

pub(crate) fn delete(data_dir: &Path, id: &str, revision: u64) -> Result<(), ConnectionError> {
    let _guard = lock();
    if !validate_connection_id(id) {
        return Err(ConnectionError::NotFound("Connection not found".into()));
    }
    let mut store = read_store(data_dir)?;
    let old_store = store.clone();
    let index = store
        .connections
        .iter()
        .position(|connection| connection.id == id)
        .ok_or_else(|| ConnectionError::NotFound("Connection not found".into()))?;
    if store.connections[index].revision != revision {
        return Err(ConnectionError::Conflict(
            "Connection changed. Reload before deleting.".into(),
        ));
    }
    let references = connection_references(data_dir, id)?;
    if !references.is_empty() {
        return Err(ConnectionError::Conflict(format!(
            "Connection is used by: {}. Remove those references before deleting.",
            references.join(", ")
        )));
    }
    store.connections.remove(index);
    write_store(data_dir, &store)?;
    if let Err(error) = secret::remove(data_dir, id) {
        if let Err(rollback) = write_store(data_dir, &old_store) {
            eprintln!(
                "navo: failed to roll back connection deletion after credential error: {rollback}"
            );
        }
        return Err(error);
    }
    Ok(())
}

pub(crate) fn prepare_test(
    data_dir: &Path,
    input: TestConnection,
) -> Result<TestCall, ConnectionError> {
    let fields = input.fields;
    let model = validate_model(&input.model)?;
    if let Some(id) = &fields.id {
        if !validate_connection_id(id) {
            return Err(ConnectionError::Invalid("Invalid connection id".into()));
        }
    }
    let protocol = fields.protocol.trim().to_owned();
    let auth_mode = fields.auth_mode.trim().to_owned();
    let address = normalize_address(&fields.base_url, &protocol, &auth_mode)?;
    let change = key_change(fields.api_key)?;
    let stored = match &fields.id {
        Some(id) => lookup(data_dir, id)?,
        None => None,
    };
    let destination_same = stored.as_ref().is_some_and(|current| {
        current.protocol == protocol && current.endpoint == address.endpoint
    });
    let resolved_key = if auth_mode == "none" {
        None
    } else {
        match change {
            KeyChange::Set(key) => Some(key),
            KeyChange::Remove => None,
            KeyChange::Keep => match &stored {
                Some(current) if destination_same => secret(data_dir, current)?,
                Some(_) => {
                    return Err(ConnectionError::Invalid(
                        "Changing the address or protocol requires a new API key to test.".into(),
                    ));
                }
                None => None,
            },
        }
    };
    if auth_mode != "none" && resolved_key.is_none() {
        return Err(ConnectionError::Invalid(
            "An API key is required to test this connection. Enter the key first.".into(),
        ));
    }
    let id = fields.id.unwrap_or_else(|| "draft".to_owned());
    let revision = stored.as_ref().map_or(0, |current| current.revision);
    let connection = Connection {
        id,
        name: fields.name.trim().to_owned(),
        base_url: address.base_url,
        endpoint: address.endpoint,
        protocol,
        auth_mode,
        enabled: fields.enabled,
        stream: fields.stream,
        has_key: resolved_key.is_some(),
        revision,
    };
    Ok(TestCall {
        connection,
        key: resolved_key,
        model,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn form(base_url: &str) -> SaveConnection {
        SaveConnection {
            id: None,
            revision: None,
            name: "Local gateway".into(),
            base_url: base_url.into(),
            protocol: "openai_chat".into(),
            auth_mode: "bearer".into(),
            api_key: None,
            enabled: true,
            stream: true,
        }
    }

    #[test]
    fn creates_lists_updates_and_requires_current_revision() {
        let folder = tempfile::tempdir().unwrap();
        let created = save(folder.path(), form("http://127.0.0.1:8080")).unwrap();
        assert_eq!(created.revision, 1);
        assert!(!created.has_key);
        assert_eq!(
            created.endpoint,
            "http://127.0.0.1:8080/v1/chat/completions"
        );
        assert_eq!(list(folder.path()).unwrap().len(), 1);

        let mut update = form("http://127.0.0.1:8080/v1");
        update.id = Some(created.id.clone());
        update.revision = Some(1);
        update.name = "Renamed".into();
        let updated = save(folder.path(), update.clone()).unwrap();
        assert_eq!(updated.revision, 2);
        assert_eq!(updated.name, "Renamed");

        let stale = save(folder.path(), update).unwrap_err();
        assert!(matches!(stale, ConnectionError::Conflict(_)), "{stale}");
    }

    #[test]
    fn rejects_invalid_names_urls_and_credentials_in_urls() {
        let folder = tempfile::tempdir().unwrap();
        let mut bad = form("https://user:pass@gateway.example/v1");
        assert!(save(folder.path(), bad.clone()).is_err());
        bad = form("https://gateway.example/v1?key=abc");
        assert!(save(folder.path(), bad.clone()).is_err());
        bad = form("http://gateway.example/v1");
        assert!(save(folder.path(), bad.clone()).is_err());
        let mut remote_none = form("https://gateway.example/v1");
        remote_none.auth_mode = "none".into();
        assert!(save(folder.path(), remote_none).is_err());
        let mut unnamed = form("https://gateway.example/v1");
        unnamed.name = "   ".into();
        assert!(save(folder.path(), unnamed).is_err());
    }

    #[test]
    fn blocks_deleting_a_connection_referenced_by_an_agent() {
        let folder = tempfile::tempdir().unwrap();
        let created = save(folder.path(), form("http://127.0.0.1:8080")).unwrap();
        let registry = serde_json::json!({
            "revision": 1,
            "profiles": [
                {"id": "claude", "name": "Claude Code", "connection_id": ""},
                {"id": "helper", "name": "Helper", "connection_id": created.id}
            ],
            "workflows": []
        });
        fs::write(
            folder.path().join("registry.json"),
            serde_json::to_vec(&registry).unwrap(),
        )
        .unwrap();
        let error = delete(folder.path(), &created.id, created.revision).unwrap_err();
        assert!(matches!(error, ConnectionError::Conflict(_)), "{error}");
        assert!(error.message().contains("Helper"), "{error}");
        // Unlink the profile before deleting.
        fs::write(
            folder.path().join("registry.json"),
            serde_json::to_vec(&serde_json::json!({
                "revision": 1,
                "profiles": [{"id": "helper", "name": "Helper", "connection_id": ""}],
                "workflows": []
            }))
            .unwrap(),
        )
        .unwrap();
        delete(folder.path(), &created.id, created.revision).unwrap();
        assert!(matches!(
            get(folder.path(), &created.id),
            Err(ConnectionError::NotFound(_))
        ));
    }

    #[test]
    fn concurrent_updates_cannot_both_win_same_revision() {
        let folder = tempfile::tempdir().unwrap();
        let created = save(folder.path(), form("http://127.0.0.1:8080")).unwrap();
        let path = folder.path().to_path_buf();
        let id = created.id.clone();
        let mut inputs = Vec::new();
        for name in ["First", "Second"] {
            let mut input = form("http://127.0.0.1:8080");
            input.id = Some(id.clone());
            input.revision = Some(created.revision);
            input.name = name.into();
            inputs.push(input);
        }
        let handles: Vec<_> = inputs
            .into_iter()
            .map(|input| {
                let path = path.clone();
                std::thread::spawn(move || save(&path, input).is_ok())
            })
            .collect();
        let results: Vec<bool> = handles
            .into_iter()
            .map(|handle| handle.join().unwrap())
            .collect();
        assert_eq!(results.iter().filter(|ok| **ok).count(), 1, "{results:?}");
        assert_eq!(get(folder.path(), &created.id).unwrap().revision, 2);
    }

    #[cfg(windows)]
    mod windows_secrets {
        use super::*;

        const SENTINEL: &str = "navo-test-sentinel-value";

        fn with_key(base_url: &str, key: &str) -> SaveConnection {
            let mut input = form(base_url);
            input.api_key = Some(key.into());
            input
        }

        fn secret_bytes(dir: &Path) -> Vec<u8> {
            let entries: Vec<_> = fs::read_dir(dir).unwrap().flatten().collect();
            let mut bytes = Vec::new();
            for entry in entries {
                let path = entry.path();
                if path.is_dir() {
                    for child in fs::read_dir(path).unwrap().flatten() {
                        bytes.extend(fs::read(child.path()).unwrap());
                    }
                } else {
                    bytes.extend(fs::read(path).unwrap());
                }
            }
            bytes
        }

        fn contains(haystack: &[u8], needle: &[u8]) -> bool {
            !needle.is_empty()
                && haystack
                    .windows(needle.len())
                    .any(|window| window == needle)
        }

        #[test]
        fn stores_encrypted_keys_rotates_and_never_inherits_across_addresses() {
            let folder = tempfile::tempdir().unwrap();
            let created = save(folder.path(), with_key("http://127.0.0.1:8080", SENTINEL)).unwrap();
            assert!(created.has_key);
            let stored = get(folder.path(), &created.id).unwrap();
            assert!(stored.has_key);
            assert_eq!(
                secret(folder.path(), &stored).unwrap().as_deref(),
                Some(SENTINEL)
            );
            // Neither metadata nor the encrypted file may contain the key.
            let on_disk = secret_bytes(folder.path());
            assert!(!contains(&on_disk, SENTINEL.as_bytes()));

            // Saving without a key keeps it for the same destination.
            let mut keep = form("http://127.0.0.1:8080");
            keep.id = Some(created.id.clone());
            keep.revision = Some(created.revision);
            let kept = save(folder.path(), keep).unwrap();
            assert!(kept.has_key);
            assert_eq!(
                secret(folder.path(), &kept).unwrap().as_deref(),
                Some(SENTINEL)
            );
            // The stale connection revision cannot read the key.
            assert!(secret(folder.path(), &stored).is_err());

            // Rotating replaces the key.
            let mut rotate = with_key("http://127.0.0.1:8080", "navo-test-rotated-value");
            rotate.id = Some(kept.id.clone());
            rotate.revision = Some(kept.revision);
            let rotated = save(folder.path(), rotate).unwrap();
            assert!(rotated.has_key);
            assert_eq!(
                secret(folder.path(), &rotated).unwrap().as_deref(),
                Some("navo-test-rotated-value")
            );

            // Changing the destination drops the old key instead of reusing it.
            let mut moved = form("http://localhost:9090");
            moved.id = Some(rotated.id.clone());
            moved.revision = Some(rotated.revision);
            let changed = save(folder.path(), moved).unwrap();
            assert!(!changed.has_key);
            assert_eq!(secret(folder.path(), &changed).unwrap(), None);

            // Reusing the deleted destination cannot resurrect the old key.
            let mut back = form("http://127.0.0.1:8080");
            back.id = Some(changed.id.clone());
            back.revision = Some(changed.revision);
            let back_saved = save(folder.path(), back).unwrap();
            assert!(!back_saved.has_key);
            assert_eq!(secret(folder.path(), &back_saved).unwrap(), None);
        }

        #[test]
        fn explicit_empty_key_removes_and_corrupt_secret_reports_error() {
            let folder = tempfile::tempdir().unwrap();
            let created = save(folder.path(), with_key("http://127.0.0.1:8080", SENTINEL)).unwrap();
            let mut clear = form("http://127.0.0.1:8080");
            clear.id = Some(created.id.clone());
            clear.revision = Some(created.revision);
            clear.api_key = Some(String::new());
            let cleared = save(folder.path(), clear).unwrap();
            assert!(!cleared.has_key);
            assert_eq!(secret(folder.path(), &cleared).unwrap(), None);

            let mut add = with_key("http://127.0.0.1:8080", SENTINEL);
            add.id = Some(cleared.id.clone());
            add.revision = Some(cleared.revision);
            let added = save(folder.path(), add).unwrap();
            assert!(added.has_key);
            let secret_path = folder
                .path()
                .join("connection-secrets")
                .join(format!("{}.navo", added.id));
            fs::write(&secret_path, b"broken-ciphertext").unwrap();
            let error = secret(folder.path(), &added).unwrap_err();
            assert!(matches!(error, ConnectionError::Credential(_)), "{error}");
        }

        #[test]
        fn none_auth_clears_stored_key_and_delete_removes_credentials() {
            let folder = tempfile::tempdir().unwrap();
            let created = save(folder.path(), with_key("http://127.0.0.1:8080", SENTINEL)).unwrap();
            let mut none = form("http://127.0.0.1:8080");
            none.id = Some(created.id.clone());
            none.revision = Some(created.revision);
            none.auth_mode = "none".into();
            let saved = save(folder.path(), none).unwrap();
            assert!(!saved.has_key);
            assert_eq!(secret(folder.path(), &saved).unwrap(), None);
            assert!(!folder
                .path()
                .join("connection-secrets")
                .join(format!("{}.navo", saved.id))
                .exists());

            let mut add = with_key("http://127.0.0.1:8080", SENTINEL);
            add.id = Some(saved.id.clone());
            add.revision = Some(saved.revision);
            let added = save(folder.path(), add).unwrap();
            assert!(added.has_key);
            delete(folder.path(), &added.id, added.revision).unwrap();
            assert!(!folder
                .path()
                .join("connection-secrets")
                .join(format!("{}.navo", added.id))
                .exists());
        }

        #[test]
        fn probe_reuses_a_stored_key_only_for_the_same_destination() {
            let folder = tempfile::tempdir().unwrap();
            let created = save(folder.path(), with_key("http://127.0.0.1:8080", SENTINEL)).unwrap();
            let draft = |base: &str, key: Option<&str>| TestConnection {
                fields: {
                    let mut input = form(base);
                    input.id = Some(created.id.clone());
                    input.api_key = key.map(str::to_owned);
                    input
                },
                model: "local-model".into(),
            };
            let call = prepare_test(folder.path(), draft("http://127.0.0.1:8080", None)).unwrap();
            assert_eq!(call.key.as_deref(), Some(SENTINEL));
            assert_eq!(call.connection.endpoint, created.endpoint);

            // A changed destination must not reuse the saved key.
            let moved = prepare_test(folder.path(), draft("http://localhost:9090", None))
                .err()
                .expect("probe should reject a changed destination");
            assert!(matches!(moved, ConnectionError::Invalid(_)), "{moved}");
            // An explicitly supplied key may be used for the probe without saving.
            let moved_key = prepare_test(
                folder.path(),
                draft("http://localhost:9090", Some("navo-test-draft-value")),
            )
            .unwrap();
            assert_eq!(moved_key.key.as_deref(), Some("navo-test-draft-value"));

            let mut plain = form("http://127.0.0.1:8080");
            plain.id = None;
            plain.api_key = None;
            let missing = prepare_test(
                folder.path(),
                TestConnection {
                    fields: plain.clone(),
                    model: "local-model".into(),
                },
            )
            .err()
            .expect("probe should reject a missing key");
            assert!(matches!(missing, ConnectionError::Invalid(_)), "{missing}");

            plain.auth_mode = "none".into();
            let local_none = prepare_test(
                folder.path(),
                TestConnection {
                    fields: plain,
                    model: "local-model".into(),
                },
            )
            .unwrap();
            assert!(local_none.key.is_none());
            assert!(prepare_test(
                folder.path(),
                TestConnection {
                    fields: form("https://gateway.example/v1"),
                    model: "local-model".into(),
                },
            )
            .is_err());
        }
    }
}
