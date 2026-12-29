//! Preview and approve selected project files for an API patch task.
//!
//! The response contains the exact text and digest that will later be sent to
//! the API agent. Nothing is stored in session or registry files; the final
//! selection is re-approved from the candidate worktree before execution.

use std::path::PathBuf;

use axum::extract::State;
use axum::Json;
use serde::{Deserialize, Serialize};

use super::{resolve_project, ApiError, DesktopState};
use crate::delivery::api_patch::ApprovedFile;

/// Body of `POST /api/api-files`.
#[derive(Debug, Deserialize)]
pub(super) struct ApiFilesRequest {
    #[serde(default)]
    project: Option<PathBuf>,
    #[serde(default)]
    paths: Vec<String>,
}

/// Response of `POST /api/api-files`.
#[derive(Debug, Serialize)]
pub(super) struct ApiFilesResponse {
    files: Vec<ApprovedFile>,
}

/// `POST /api/api-files`: approve explicit selected text files for preview.
pub(super) async fn approve(
    State(state): State<DesktopState>,
    Json(request): Json<ApiFilesRequest>,
) -> Result<Json<ApiFilesResponse>, ApiError> {
    let project = resolve_project(&state, request.project.as_deref())?;
    let paths = request.paths;
    let files =
        tokio::task::spawn_blocking(move || crate::delivery::api_patch::approve(&project, &paths))
            .await
            .map_err(|error| ApiError::internal(error.to_string()))?
            .map_err(|error| ApiError::bad_request(format!("{error:#}")))?;
    Ok(Json(ApiFilesResponse { files }))
}
