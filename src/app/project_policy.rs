//! Per-project agent preferences (P0-01).
//!
//! Policies are stored in the Navo data directory, indexed by the stable
//! identity of a registered project. They only record role choices; they never
//! copy provider credentials or start a model call. Projects without a saved
//! policy keep the existing defaults.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use axum::extract::{Query, State};
use axum::http::StatusCode;
use axum::Json;
use serde::{Deserialize, Serialize};

use super::{resolve_project, ApiError, DesktopState};
use crate::registry::Registry;
use crate::workspace::git::same_stable_path;
use crate::workspace::stable_project_identity;

/// Current structure version written to new or updated policies.
const POLICY_VERSION: u64 = 1;

/// Name of the JSON file inside the Navo data directory.
const POLICY_FILE: &str = "project-policy.json";

/// Repair target meaning "return to the agent that made the original attempt".
const ORIGINAL_TARGET: &str = "original";

/// Serialize read-modify-write operations in this process. File writes use
/// an atomic rename so readers never observe a partial document.
static STORE_LOCK: Mutex<()> = Mutex::new(());

fn default_version() -> u64 {
    POLICY_VERSION
}

fn default_repair_target() -> String {
    ORIGINAL_TARGET.to_string()
}

fn default_suggest_on_failure() -> bool {
    true
}

/// Saved role choices for one project.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct Policy {
    /// Local policy document version.
    #[serde(default = "default_version")]
    pub version: u64,
    /// Optimistic concurrency revision. New policies start at zero and the
    /// server increments it on every successful save.
    #[serde(default)]
    pub revision: u64,
    /// Profile id responsible for the initial implementation.
    #[serde(default)]
    pub implementer_id: String,
    /// Profile id offered for read-only diagnosis after a failed check.
    #[serde(default)]
    pub diagnostician_id: String,
    /// `"original"` to return to the first implementer, or a profile id.
    #[serde(default = "default_repair_target")]
    pub repair_target: String,
    /// Whether the UI may suggest a handoff after a failure. This never
    /// authorizes an automatic model call.
    #[serde(default = "default_suggest_on_failure")]
    pub suggest_on_failure: bool,
}

#[derive(Debug, Deserialize)]
pub(super) struct ProjectQuery {
    #[serde(default)]
    project: Option<PathBuf>,
}

fn lock() -> std::sync::MutexGuard<'static, ()> {
    STORE_LOCK.lock().unwrap_or_else(|error| error.into_inner())
}

fn read_store(data_dir: &Path) -> Result<BTreeMap<String, Policy>, ApiError> {
    let path = data_dir.join(POLICY_FILE);
    let bytes = match std::fs::read(&path) {
        Ok(bytes) => bytes,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(BTreeMap::new()),
        Err(error) => {
            eprintln!(
                "navo: cannot read project policy file {}: {error}",
                path.display()
            );
            return Err(ApiError::internal("Cannot read project policy storage"));
        }
    };
    let store: BTreeMap<String, Policy> = serde_json::from_slice(&bytes).map_err(|error| {
        eprintln!(
            "navo: cannot parse project policy file {}: {error}",
            path.display()
        );
        ApiError::internal("Cannot read project policy storage")
    })?;
    if store.values().any(|policy| policy.version > POLICY_VERSION) {
        eprintln!("navo: project policy storage uses a newer version");
        return Err(ApiError::internal(
            "Project policy storage uses an unsupported version",
        ));
    }
    Ok(store)
}

fn find_policy(store: &BTreeMap<String, Policy>, project: &Path) -> Option<Policy> {
    store.iter().find_map(|(key, policy)| {
        same_stable_path(Path::new(key), project).then(|| {
            let mut policy = policy.clone();
            // Older documents without a version field are migrated in
            // memory; the next save writes the current structure version.
            if policy.version == 0 {
                policy.version = POLICY_VERSION;
            }
            policy
        })
    })
}

fn load_identity(data_dir: &Path, project: &Path) -> Result<Option<Policy>, ApiError> {
    let _guard = lock();
    let store = read_store(data_dir)?;
    Ok(find_policy(&store, project))
}

fn write_store(data_dir: &Path, store: &BTreeMap<String, Policy>) -> Result<(), ApiError> {
    std::fs::create_dir_all(data_dir).map_err(|error| {
        eprintln!(
            "navo: cannot create project policy directory {}: {error}",
            data_dir.display()
        );
        ApiError::internal("Cannot save project policy")
    })?;
    let path = data_dir.join(POLICY_FILE);
    let temp = data_dir.join(format!(".project-policy-{}.tmp", uuid::Uuid::new_v4()));
    let bytes = serde_json::to_vec_pretty(store)
        .map_err(|error| ApiError::internal(format!("Cannot serialize project policy: {error}")))?;
    std::fs::write(&temp, bytes)
        .and_then(|_| std::fs::rename(&temp, &path))
        .map_err(|error| {
            let _ = std::fs::remove_file(&temp);
            eprintln!(
                "navo: cannot write project policy file {}: {error}",
                path.display()
            );
            ApiError::internal("Cannot save project policy")
        })
}

fn valid_profile_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 80
        && id
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || b"_-".contains(&byte))
}

fn check_profile(
    state: &DesktopState,
    registry: &Registry,
    id: &str,
    role: &str,
) -> Result<(), ApiError> {
    if !valid_profile_id(id) {
        return Err(ApiError::bad_request(format!("Invalid {role} profile id")));
    }
    match registry.profiles.iter().find(|profile| profile.id == id) {
        Some(profile) if profile.enabled => {
            // API profiles are only usable while their saved connection exists
            // and is enabled. Secrets are validated when a session starts.
            if profile.engine == "api" {
                let connection = crate::connections::get(&state.data_dir, &profile.connection_id)
                    .map_err(|_| {
                    ApiError::bad_request(format!("The selected {role} connection is unavailable."))
                })?;
                if !connection.enabled {
                    return Err(ApiError::bad_request(format!(
                        "The selected {role} connection is disabled."
                    )));
                }
            }
            Ok(())
        }
        Some(_) => Err(ApiError::bad_request(format!(
            "The selected {role} is disabled. Choose an enabled profile."
        ))),
        None => Err(ApiError::bad_request(format!(
            "Unknown {role} profile. Choose a configured profile."
        ))),
    }
}

fn validate_policy(state: &DesktopState, policy: &Policy) -> Result<(), ApiError> {
    if policy.version > POLICY_VERSION {
        return Err(ApiError::bad_request(format!(
            "Project policy version {} is not supported",
            policy.version
        )));
    }
    let guard = state
        .sessions
        .registry
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    let registry = guard
        .as_ref()
        .map_err(|error| ApiError::internal(error.clone()))?;
    check_profile(state, registry, &policy.implementer_id, "implementer")?;
    check_profile(state, registry, &policy.diagnostician_id, "diagnostician")?;
    if policy.repair_target != ORIGINAL_TARGET {
        check_profile(state, registry, &policy.repair_target, "repair agent")?;
    }
    Ok(())
}

/// Load the saved policy for a registered project, if one exists.
///
/// `project` is validated through the same project registry as session
/// creation so arbitrary paths can never be used to enumerate local data.
pub(super) fn load(state: &DesktopState, project: &Path) -> Result<Option<Policy>, ApiError> {
    let project = resolve_project(state, Some(project))?;
    load_identity(&state.data_dir, &project)
}

/// GET /api/project-policy?project=<registered project>
pub(super) async fn get(
    State(state): State<DesktopState>,
    Query(query): Query<ProjectQuery>,
) -> Result<Json<Option<Policy>>, ApiError> {
    let project = query.project.as_deref().unwrap_or(&state.hub.workspace);
    load(&state, project).map(Json)
}

/// PUT /api/project-policy?project=<registered project>
pub(super) async fn put(
    State(state): State<DesktopState>,
    Query(query): Query<ProjectQuery>,
    Json(mut policy): Json<Policy>,
) -> Result<Json<Policy>, ApiError> {
    let project = resolve_project(&state, query.project.as_deref())?;
    let identity = stable_project_identity(&project);
    let _guard = lock();
    let mut store = read_store(&state.data_dir)?;
    let expected = find_policy(&store, &identity).map_or(0, |current| current.revision);
    if policy.revision != expected {
        return Err(ApiError(
            StatusCode::CONFLICT,
            "Project policy changed. Reload before editing.".into(),
        ));
    }
    validate_policy(&state, &policy)?;
    policy.version = POLICY_VERSION;
    policy.revision = expected.saturating_add(1);

    // Drop older aliases of the same project so one project never keeps
    // duplicate policy records after a short/long or separator path change.
    store.retain(|key, _| !same_stable_path(Path::new(key), &identity));
    store.insert(identity.display().to_string(), policy.clone());
    write_store(&state.data_dir, &store)?;
    Ok(Json(policy))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn state_for(root: &Path) -> DesktopState {
        let workspace = root.join("workspace");
        let data_dir = root.join("data");
        std::fs::create_dir_all(&workspace).unwrap();
        std::fs::create_dir_all(&data_dir).unwrap();
        let hub = crate::config::HubConfig::new(&workspace);
        let sessions = crate::app::SessionStore::load(data_dir.clone());
        DesktopState {
            hub,
            data_dir,
            mock: true,
            sessions,
        }
    }

    fn draft() -> Policy {
        Policy {
            version: POLICY_VERSION,
            revision: 0,
            implementer_id: "claude".into(),
            diagnostician_id: "codex".into(),
            repair_target: ORIGINAL_TARGET.into(),
            suggest_on_failure: true,
        }
    }

    #[tokio::test]
    async fn policy_is_isolated_persistent_and_revisioned() {
        let root = tempfile::tempdir().unwrap();
        let state = state_for(root.path());
        let workspace = state.hub.workspace.clone();
        let other = root.path().join("other-project");
        std::fs::create_dir_all(&other).unwrap();
        state
            .sessions
            .projects
            .update(&state.hub.workspace, &other, false)
            .unwrap();

        assert!(load(&state, &workspace).unwrap().is_none());
        assert!(load(&state, &other).unwrap().is_none());

        let saved = put(
            State(state.clone()),
            Query(ProjectQuery { project: None }),
            Json(draft()),
        )
        .await
        .unwrap()
        .0;
        assert_eq!(saved.revision, 1);
        assert_eq!(saved.version, POLICY_VERSION);
        assert_eq!(saved.implementer_id, "claude");
        assert_eq!(saved.diagnostician_id, "codex");
        assert_eq!(saved.repair_target, "original");
        assert!(saved.suggest_on_failure);

        let other_saved = put(
            State(state.clone()),
            Query(ProjectQuery {
                project: Some(other.clone()),
            }),
            Json(Policy {
                implementer_id: "codex".into(),
                diagnostician_id: "claude".into(),
                repair_target: "claude".into(),
                suggest_on_failure: false,
                ..draft()
            }),
        )
        .await
        .unwrap()
        .0;
        assert_eq!(other_saved.revision, 1);

        // Restart with the same data directory.
        let reloaded = state_for(root.path());
        assert_eq!(load(&reloaded, &workspace).unwrap().unwrap(), saved);
        assert_eq!(load(&reloaded, &other).unwrap().unwrap(), other_saved);

        // Stale revisions conflict; the current revision increments on save.
        let stale = put(
            State(state.clone()),
            Query(ProjectQuery { project: None }),
            Json(Policy {
                revision: 0,
                ..saved.clone()
            }),
        )
        .await
        .unwrap_err();
        assert_eq!(stale.0, StatusCode::CONFLICT);

        let updated = put(
            State(state.clone()),
            Query(ProjectQuery { project: None }),
            Json(Policy {
                revision: saved.revision,
                suggest_on_failure: false,
                ..saved.clone()
            }),
        )
        .await
        .unwrap()
        .0;
        assert_eq!(updated.revision, 2);
        assert!(!updated.suggest_on_failure);
        assert_eq!(load(&state, &workspace).unwrap().unwrap(), updated);
    }

    #[test]
    fn legacy_documents_deserialize_with_defaults_and_path_aliases() {
        let root = tempfile::tempdir().unwrap();
        let state = state_for(root.path());
        let workspace = state.hub.workspace.display().to_string();
        let alias = workspace.replace('\\', "/");
        let legacy = BTreeMap::from([(
            alias,
            serde_json::json!({
                "implementer_id": "claude",
                "diagnostician_id": "codex"
            }),
        )]);
        std::fs::write(
            state.data_dir.join(POLICY_FILE),
            serde_json::to_vec_pretty(&legacy).unwrap(),
        )
        .unwrap();
        let policy = load(&state, &state.hub.workspace).unwrap().unwrap();
        assert_eq!(policy.version, POLICY_VERSION);
        assert_eq!(policy.revision, 0);
        assert_eq!(policy.repair_target, "original");
        assert!(policy.suggest_on_failure);
    }

    #[test]
    fn older_versions_and_newer_storage_versions_are_handled() {
        let root = tempfile::tempdir().unwrap();
        let state = state_for(root.path());
        let key = stable_project_identity(&state.hub.workspace)
            .display()
            .to_string();
        let old = BTreeMap::from([(
            key.clone(),
            serde_json::json!({
                "version": 0,
                "implementer_id": "claude",
                "diagnostician_id": "codex"
            }),
        )]);
        std::fs::write(
            state.data_dir.join(POLICY_FILE),
            serde_json::to_vec(&old).unwrap(),
        )
        .unwrap();
        assert_eq!(
            load(&state, &state.hub.workspace).unwrap().unwrap().version,
            POLICY_VERSION
        );

        let newer = BTreeMap::from([(
            key,
            serde_json::json!({
                "version": POLICY_VERSION + 1,
                "implementer_id": "claude",
                "diagnostician_id": "codex"
            }),
        )]);
        std::fs::write(
            state.data_dir.join(POLICY_FILE),
            serde_json::to_vec(&newer).unwrap(),
        )
        .unwrap();
        assert!(load(&state, &state.hub.workspace).is_err());
    }

    #[cfg(windows)]
    #[test]
    fn legacy_windows_path_aliases_match_the_same_project() {
        let root = tempfile::tempdir().unwrap();
        let state = state_for(root.path());
        let verbatim = format!(r"\\?\{}", state.hub.workspace.display());
        let legacy = BTreeMap::from([(
            verbatim,
            serde_json::json!({
                "implementer_id": "claude",
                "diagnostician_id": "codex"
            }),
        )]);
        std::fs::write(
            state.data_dir.join(POLICY_FILE),
            serde_json::to_vec(&legacy).unwrap(),
        )
        .unwrap();
        assert!(load(&state, &state.hub.workspace).unwrap().is_some());
    }

    #[tokio::test]
    async fn put_rejects_unknown_changed_and_disabled_profiles() {
        let root = tempfile::tempdir().unwrap();
        let state = state_for(root.path());

        for policy in [
            Policy {
                implementer_id: "ghost".into(),
                ..draft()
            },
            Policy {
                diagnostician_id: "".into(),
                ..draft()
            },
            Policy {
                repair_target: "missing".into(),
                ..draft()
            },
            Policy {
                version: POLICY_VERSION + 1,
                ..draft()
            },
        ] {
            let error = put(
                State(state.clone()),
                Query(ProjectQuery { project: None }),
                Json(policy),
            )
            .await
            .unwrap_err();
            assert_eq!(error.0, StatusCode::BAD_REQUEST);
        }

        // Disable a profile after it was saved, then require a new choice.
        let saved = put(
            State(state.clone()),
            Query(ProjectQuery { project: None }),
            Json(draft()),
        )
        .await
        .unwrap()
        .0;
        {
            let mut guard = state.sessions.registry.lock().unwrap();
            let registry = guard.as_mut().unwrap();
            registry
                .profiles
                .iter_mut()
                .find(|profile| profile.id == "codex")
                .unwrap()
                .enabled = false;
        }
        let error = put(
            State(state.clone()),
            Query(ProjectQuery { project: None }),
            Json(Policy {
                revision: saved.revision,
                ..draft()
            }),
        )
        .await
        .unwrap_err();
        assert_eq!(error.0, StatusCode::BAD_REQUEST);

        // A stale revision is reported before validation errors.
        let stale = put(
            State(state.clone()),
            Query(ProjectQuery { project: None }),
            Json(Policy {
                revision: saved.revision - 1,
                ..draft()
            }),
        )
        .await
        .unwrap_err();
        assert_eq!(stale.0, StatusCode::CONFLICT);
    }

    #[tokio::test]
    async fn put_rejects_api_profiles_with_unavailable_connections() {
        let root = tempfile::tempdir().unwrap();
        let state = state_for(root.path());
        {
            let mut guard = state.sessions.registry.lock().unwrap();
            let registry = guard.as_mut().unwrap();
            let mut api = registry.profiles[0].clone();
            api.id = "api_agent".into();
            api.name = "API Agent".into();
            api.engine = "api".into();
            api.model = "model-a".into();
            api.connection_id = "missing".into();
            api.allow_edits = true;
            registry.profiles.push(api);
        }
        let error = put(
            State(state.clone()),
            Query(ProjectQuery { project: None }),
            Json(Policy {
                implementer_id: "api_agent".into(),
                ..draft()
            }),
        )
        .await
        .unwrap_err();
        assert_eq!(error.0, StatusCode::BAD_REQUEST);
        assert!(load(&state, &state.hub.workspace).unwrap().is_none());
    }

    #[tokio::test]
    async fn get_returns_null_for_missing_policy() {
        let root = tempfile::tempdir().unwrap();
        let state = state_for(root.path());
        let row = get(State(state), Query(ProjectQuery { project: None }))
            .await
            .unwrap()
            .0;
        assert!(row.is_none());
    }
}
