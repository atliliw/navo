//! The UI may keep or forget a server-recorded original. It cannot upload
//! test contents, provide a path or request decrypted source bytes.
use super::{resolve_project, ApiError, CollaborationEvent, DesktopState, SessionRecord};
use crate::delivery::Suite;
use axum::{extract::State, http::StatusCode, Json};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::path::Path;

#[derive(Serialize)]
pub(super) struct Saved {
    id: String,
    digest: String,
    workspace: String,
    suite: Suite,
    created_at_ms: u64,
    files: usize,
}

fn original(row: &SessionRecord) -> Option<Saved> {
    let suite = row.delivery?.suite;
    row.events.iter().find_map(|event| match event {
        CollaborationEvent::TestBaseline { digest, files } if *files > 0 => Some(Saved {
            id: row.id.clone(),
            digest: digest.clone(),
            workspace: row.workspace.clone(),
            suite,
            created_at_ms: row.created_at_ms,
            files: *files,
        }),
        _ => None,
    })
}

pub(super) async fn list(State(state): State<DesktopState>) -> Result<Json<Vec<Saved>>, ApiError> {
    let keys = state
        .sessions
        .baselines
        .saved()
        .await
        .map_err(|_| ApiError::internal("Cannot list saved originals."))?;
    let mut saved = BTreeMap::<String, Saved>::new();
    // One snapshot may be referenced by many turns. Display its earliest use.
    if !keys.is_empty() {
        for snapshot in state.sessions.lock().values().filter_map(original) {
            if keys.contains(&snapshot.digest)
                && saved
                    .get(&snapshot.digest)
                    .is_none_or(|old| snapshot.created_at_ms < old.created_at_ms)
            {
                saved.insert(snapshot.digest.clone(), snapshot);
            }
        }
    }
    Ok(Json(saved.into_values().collect()))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Update {
    id: String,
    keep: bool,
}

pub(super) async fn update(
    State(state): State<DesktopState>,
    Json(request): Json<Update>,
) -> Result<Json<Vec<Saved>>, ApiError> {
    // Serialize retention changes with captures and replays, without taking
    // a history lock across disk operations or DPAPI calls.
    let permit = state.sessions.lane.try_acquire().map_err(|_| {
        ApiError(
            StatusCode::CONFLICT,
            "Wait for the current run to finish.".into(),
        )
    })?;
    let item = state
        .sessions
        .lock()
        .get(&request.id)
        .and_then(original)
        .ok_or_else(|| ApiError::not_found("No original tests for this check."))?;
    let root = Path::new(&item.workspace);
    if request.keep {
        resolve_project(&state, Some(root))?;
    }
    state
        .sessions
        .baselines
        .set_saved(root, item.suite, &item.digest, request.keep)
        .await
        .map_err(|e| ApiError::bad_request(e.to_string()))?;
    drop(permit);
    list(State(state)).await
}
