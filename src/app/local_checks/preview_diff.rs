//! HTTP handler for on-demand text differences between two changed versions.
//!
//! The handler only reads the local snapshot through the safe snapshot module.
//! It never runs checks or models and rejects blocked or excluded paths.

use std::path::PathBuf;

use axum::extract::State;
use axum::Json;
use serde::Deserialize;

use super::{project_identity, resolve_project, ApiError, DesktopState};
use crate::workspace::local_snapshot::{self, PreviewDiff, PreviewDiffError};

#[derive(Debug, Deserialize)]
pub(super) struct PreviewDiffBody {
    #[serde(default)]
    project: Option<PathBuf>,
    preview_id: String,
    path: String,
    category: String,
}

/// Return a bounded line diff for a path listed in the current comparison.
pub(super) async fn preview_diff(
    State(state): State<DesktopState>,
    Json(body): Json<PreviewDiffBody>,
) -> Result<Json<PreviewDiff>, ApiError> {
    let project = resolve_project(&state, body.project.as_deref())?;
    let project_id = project_identity(&project);
    let local = state.sessions.local_checks.clone();
    let cache = super::preview_diff_cache_for(&local, &project_id, &body.preview_id)?;
    let project_for_work = project.clone();
    let path = body.path;
    let category = body.category;
    if path.is_empty() || path.len() > 4096 || path.contains('\0') {
        return Err(ApiError::bad_request("Invalid diff path"));
    }
    let diff = tokio::task::spawn_blocking(move || {
        local_snapshot::cached_preview_diff(&project_for_work, &cache, &path, &category)
    })
    .await
    .map_err(|error| ApiError::internal(error.to_string()))?
    .map_err(|error| {
        let message = error.message();
        match error {
            PreviewDiffError::Stale(_) => ApiError::conflict(format!(
                "The project changed since the preview was created. Refresh the preview before viewing differences: {message}"
            )),
            PreviewDiffError::Unavailable(_) => {
                let temp = std::env::temp_dir();
                let sanitized = super::sanitize_message(
                    message,
                    &[project.as_path(), temp.as_path()],
                    400,
                );
                ApiError::bad_request(format!("Cannot prepare preview diff: {sanitized}"))
            }
        }
    })?;
    Ok(Json(diff))
}
