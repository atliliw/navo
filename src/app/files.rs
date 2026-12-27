//! Workspace file listing, bounded previews and historical transcripts.

use super::{resolve_project, ApiError, DesktopState};
use axum::extract::{Path as AxumPath, Query, State};
use axum::http::header;
use axum::response::{IntoResponse, Response};
use axum::Json;
use serde::Serialize;
use serde_json::json;
use std::collections::HashMap;
use std::path::{Component, Path, PathBuf};
use std::time::UNIX_EPOCH;

const MAX_FILE_PREVIEW_BYTES: u64 = 256 * 1024;
const MAX_WORKSPACE_FILES: usize = 400;

/// File entry for the workspace panel.
#[derive(Debug, Serialize)]
pub struct FileEntry {
    /// Workspace-relative path using `/`.
    pub path: String,
    /// Byte size.
    pub size: u64,
    /// Last modified time (Unix ms).
    pub modified_ms: u64,
}

/// A past session identifies a project, but does not grant permanent access
/// to its working tree. Recheck registration after releasing the history lock.
fn preview_root(
    state: &DesktopState,
    id: &str,
    requested: Option<&Path>,
) -> Result<PathBuf, ApiError> {
    if id == "current" {
        return resolve_project(state, requested);
    }
    let workspace = state
        .sessions
        .lock()
        .get(id)
        .map(|record| PathBuf::from(&record.workspace))
        .ok_or_else(|| ApiError::not_found("session not found"))?;
    resolve_project(state, Some(&workspace))
}

pub(super) async fn list_files(
    State(state): State<DesktopState>,
    AxumPath(id): AxumPath<String>,
    Query(query): Query<HashMap<String, String>>,
) -> Result<Json<Vec<FileEntry>>, ApiError> {
    let workspace = preview_root(&state, &id, query.get("project").map(Path::new))?;
    let mut files = Vec::new();
    collect_files(&workspace, &workspace, &mut files, 0);
    files.sort_by(|a, b| a.path.cmp(&b.path));
    Ok(Json(files))
}

fn collect_files(root: &Path, dir: &Path, out: &mut Vec<FileEntry>, depth: usize) {
    if out.len() >= MAX_WORKSPACE_FILES || depth > 4 {
        return;
    }
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    let mut entries: Vec<_> = entries.flatten().collect();
    entries.sort_by_key(|e| e.file_name());
    for entry in entries {
        if out.len() >= MAX_WORKSPACE_FILES {
            return;
        }
        let path = entry.path();
        let name = entry.file_name().to_string_lossy().to_string();
        if matches!(
            name.as_str(),
            ".agent-hub" | ".git" | "node_modules" | "target" | ".venv" | "__pycache__"
        ) {
            continue;
        }
        let Ok(metadata) = entry.metadata() else {
            continue;
        };
        if metadata.is_dir() {
            collect_files(root, &path, out, depth + 1);
        } else if metadata.is_file() {
            if let Ok(relative) = path.strip_prefix(root) {
                let relative = relative
                    .components()
                    .map(|c| c.as_os_str().to_string_lossy().into_owned())
                    .collect::<Vec<_>>()
                    .join("/");
                let modified_ms = metadata
                    .modified()
                    .ok()
                    .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
                    .map(|d| d.as_millis() as u64)
                    .unwrap_or(0);
                out.push(FileEntry {
                    path: relative,
                    size: metadata.len(),
                    modified_ms,
                });
            }
        }
    }
}

pub(super) async fn read_file(
    State(state): State<DesktopState>,
    AxumPath(id): AxumPath<String>,
    Query(query): Query<HashMap<String, String>>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let workspace = preview_root(&state, &id, query.get("project").map(Path::new))?;
    let relative = query
        .get("path")
        .map(String::as_str)
        .ok_or_else(|| ApiError::bad_request("missing path query parameter"))?;
    let safe_relative = Path::new(relative);
    if relative.is_empty()
        || safe_relative.is_absolute()
        || safe_relative
            .components()
            .any(|c| !matches!(c, Component::Normal(_)))
    {
        return Err(ApiError::bad_request("invalid workspace path"));
    }

    let workspace_canonical = std::fs::canonicalize(&workspace)
        .map_err(|err| ApiError::internal(format!("workspace unavailable: {err}")))?;
    let target = workspace.join(safe_relative);
    let target_canonical =
        std::fs::canonicalize(&target).map_err(|_| ApiError::not_found("file not found"))?;
    if !target_canonical.starts_with(&workspace_canonical) {
        return Err(ApiError::bad_request("path escapes workspace"));
    }
    let metadata = std::fs::metadata(&target_canonical)
        .map_err(|err| ApiError::internal(format!("file metadata failed: {err}")))?;
    if !metadata.is_file() {
        return Err(ApiError::bad_request("not a file"));
    }
    use std::io::Read;
    let mut bytes = Vec::new();
    std::fs::File::open(&target_canonical)
        .and_then(|file| {
            file.take(MAX_FILE_PREVIEW_BYTES + 1)
                .read_to_end(&mut bytes)
        })
        .map_err(|err| ApiError::internal(format!("read failed: {err}")))?;
    let truncated = bytes.len() as u64 > MAX_FILE_PREVIEW_BYTES;
    let slice = if truncated {
        &bytes[..MAX_FILE_PREVIEW_BYTES as usize]
    } else {
        &bytes[..]
    };
    let content = String::from_utf8_lossy(slice).to_string();
    Ok(Json(json!({
        "path": relative,
        "size": metadata.len(),
        "truncated": truncated,
        "content": content,
    })))
}

pub(super) async fn read_transcript(
    State(state): State<DesktopState>,
    AxumPath(id): AxumPath<String>,
) -> Result<Response, ApiError> {
    let path = state
        .sessions
        .lock()
        .get(&id)
        .ok_or_else(|| ApiError::not_found("session not found"))?
        .transcript_path
        .clone();
    let Some(path) = path else {
        return Err(ApiError::not_found("transcript not available yet"));
    };
    let content = std::fs::read_to_string(&path)
        .map_err(|_| ApiError::not_found("transcript not available yet"))?;
    Ok((
        [(header::CONTENT_TYPE, "text/plain; charset=utf-8")],
        content,
    )
        .into_response())
}
