//! Searchable catalog of safe tracked project files for autonomous exploration
//! (P1-08).
//!
//! The catalog contains every normalized, policy-safe tracked source path,
//! including paths outside the bounded initial manifest. Searches and reads
//! never invoke a shell and never read arbitrary paths: each file is approved
//! in-process through `delivery::api_patch::approve`, which rejects links,
//! binaries, oversized files, paths outside the workspace and likely
//! credentials. Filtered paths and their contents are silently omitted from
//! results and never included in errors.

use std::collections::HashSet;
use std::path::Path;
use std::sync::Arc;

use anyhow::{anyhow, bail, Result};

use super::super::changes::is_safe_source_path;
use crate::delivery::api_patch::{self, ApprovedFile};

/// Maximum number of hits returned by one search page.
const MAX_SEARCH_HITS: usize = 20;
/// Maximum accepted literal query length in bytes.
const MAX_QUERY_BYTES: usize = 256;
/// Maximum accepted optional path prefix length in bytes.
const MAX_PREFIX_BYTES: usize = 512;
/// Maximum excerpt length in characters for one matched code line.
const MAX_EXCERPT_CHARS: usize = 200;
/// Number of characters kept before the match in a clipped long line.
const EXCERPT_CONTEXT_CHARS: usize = 80;
/// Default number of lines returned when `end` is zero.
const DEFAULT_READ_LINES: usize = 80;
/// Maximum number of lines returned by one read request.
const MAX_READ_LINES: usize = 200;
/// Maximum characters shown for one line returned by a read request.
const MAX_READ_LINE_CHARS: usize = 1_000;
/// Maximum bytes of line text returned by one read request.
const MAX_READ_OUTPUT_BYTES: usize = 64 * 1024;

/// Sorted, searchable paths approved for exploration.
///
/// The immutable path data is shared behind an `Arc`, so cloning a catalog is
/// cheap and does not duplicate the path list or membership set.
#[derive(Debug, Clone)]
pub(super) struct Catalog {
    inner: Arc<CatalogData>,
}

/// Immutable catalog contents shared by all clones of a [`Catalog`].
///
/// Only paths are stored. File contents are approved from the candidate
/// workspace on demand so stale or filtered content is never retained.
#[derive(Debug)]
struct CatalogData {
    paths: Vec<String>,
    by_path: HashSet<String>,
}

impl Catalog {
    /// Build a deterministic catalog from candidate tracked source paths.
    ///
    /// Paths are defensively filtered to normalized safe source paths and
    /// deduplicated case-insensitively on Windows. Content-based checks
    /// (credentials, binaries, links and size bounds) happen during search and
    /// read through `api_patch::approve`.
    pub(super) fn new(paths: Vec<String>) -> Self {
        let mut paths: Vec<String> = paths
            .into_iter()
            .filter(|path| api_patch::validate_path(path).ok().as_deref() == Some(path.as_str()))
            .filter(|path| is_safe_source_path(path))
            .collect();
        paths.sort();
        let mut seen = HashSet::new();
        paths.retain(|path| seen.insert(path_key(path)));
        let by_path = paths.iter().cloned().collect();
        Self {
            inner: Arc::new(CatalogData { paths, by_path }),
        }
    }

    /// True when `path` is present in the searchable catalog.
    pub(super) fn contains(&self, path: &str) -> bool {
        self.inner.by_path.contains(path)
    }

    /// Search catalog paths and approved code text using a literal,
    /// case-insensitive query.
    ///
    /// Path matches are returned before code matches, each in sorted catalog
    /// order, so pages are deterministic and can be resumed with `offset`.
    /// Filtered files are skipped without revealing why they were omitted.
    ///
    /// Returns the rendered page together with the exact number of hits on
    /// that page so callers never have to infer a count from the rendered text.
    pub(super) fn search_page(
        &self,
        root: &Path,
        query: &str,
        prefix: &str,
        offset: usize,
    ) -> Result<(String, usize)> {
        let query = validate_query(query)?;
        let lower_query = query.to_lowercase();
        let prefix = validate_prefix(prefix)?;
        let lower_prefix = prefix.to_lowercase();
        ensure_workspace(root)?;

        let mut hits: Vec<Hit> = Vec::new();
        let mut path_count = 0usize;
        let mut stopped_in_paths = false;
        for path in &self.inner.paths {
            let lower_path = path.to_lowercase();
            if !lower_path_matches_prefix(&lower_path, &lower_prefix) {
                continue;
            }
            if !lower_path.contains(&lower_query) {
                continue;
            }
            // Path hits still require approval so credential, binary, link or
            // otherwise filtered files never leak their paths.
            if approved_file(root, path).is_none() {
                continue;
            }
            let hit_index = path_count;
            path_count = path_count.saturating_add(1);
            if hit_index < offset {
                continue;
            }
            hits.push(Hit::Path(path.clone()));
            if hits.len() > MAX_SEARCH_HITS {
                stopped_in_paths = true;
                break;
            }
        }

        if !stopped_in_paths {
            let mut code_index = 0usize;
            'files: for path in &self.inner.paths {
                if !lower_prefix.is_empty() {
                    let lower_path = path.to_lowercase();
                    if !lower_path_matches_prefix(&lower_path, &lower_prefix) {
                        continue;
                    }
                }
                let Some(file) = approved_file(root, path) else {
                    continue;
                };
                for (line_index, line) in file.content.lines().enumerate() {
                    let lower_line = line.to_lowercase();
                    if !lower_line.contains(&lower_query) {
                        continue;
                    }
                    let combined = path_count.saturating_add(code_index);
                    code_index = code_index.saturating_add(1);
                    if combined < offset {
                        continue;
                    }
                    let text = clip_line(line, &lower_line, &lower_query);
                    hits.push(Hit::Code {
                        path: path.clone(),
                        line: line_index + 1,
                        text,
                    });
                    if hits.len() > MAX_SEARCH_HITS {
                        break 'files;
                    }
                }
            }
        }

        Ok(format_search(&hits, offset))
    }

    /// Test-only wrapper returning only the rendered search page.
    #[cfg(test)]
    pub(super) fn search(
        &self,
        root: &Path,
        query: &str,
        prefix: &str,
        offset: usize,
    ) -> Result<String> {
        self.search_page(root, query, prefix, offset)
            .map(|(page, _)| page)
    }

    /// Read one approved catalog file within a bounded one-based line range.
    ///
    /// `start` is one-based and inclusive. An `end` of zero selects a small
    /// default window. Filtered or unknown paths return the same generic error
    /// so unavailable files cannot be probed.
    pub(super) fn read(&self, root: &Path, path: &str, start: usize, end: usize) -> Result<String> {
        if start == 0 {
            bail!("Line ranges are one-based; start must be at least 1");
        }
        if end != 0 && end < start {
            bail!("Line range end must not be before start");
        }
        if !self.contains(path) {
            bail!("Requested file is not available");
        }
        ensure_workspace(root)?;
        let Some(file) = approved_file(root, path) else {
            bail!("Requested file is not available");
        };

        let requested_end = if end == 0 {
            start.saturating_add(DEFAULT_READ_LINES - 1)
        } else {
            end
        };
        let window_end = requested_end.min(start.saturating_add(MAX_READ_LINES - 1));
        let total = file.content.lines().count();
        let in_file_end = window_end.min(total);

        let mut body = String::new();
        let mut first_emitted: Option<usize> = None;
        let mut last_emitted: Option<usize> = None;
        let mut truncated_output = false;
        if start <= total {
            for (index, line) in file.content.lines().enumerate() {
                let number = index + 1;
                if number < start {
                    continue;
                }
                if number > in_file_end {
                    break;
                }
                let clipped = clip_read_line(line);
                let entry = format!("{number}: {clipped}\n");
                if body.len().saturating_add(entry.len()) > MAX_READ_OUTPUT_BYTES {
                    truncated_output = true;
                    break;
                }
                if first_emitted.is_none() {
                    first_emitted = Some(number);
                }
                last_emitted = Some(number);
                body.push_str(&entry);
            }
        }

        let Some(first) = first_emitted else {
            return Ok(format!(
                "File: {path} (no lines in requested range {start}-{window_end}; file has {total} lines)\n"
            ));
        };
        let last = last_emitted.unwrap_or(first);

        let mut out = String::new();
        out.push_str(&format!("File: {path} (lines {first}-{last} of {total})\n"));
        if window_end < requested_end && window_end < total {
            out.push_str(&format!(
                "Note: range limited to {MAX_READ_LINES} lines per request.\n"
            ));
        }
        if truncated_output {
            out.push_str(&format!(
                "Note: output limited to {MAX_READ_OUTPUT_BYTES} bytes; request a smaller range.\n"
            ));
        }
        out.push_str(&body);
        Ok(out)
    }
}

/// One ordered search hit. Path hits always precede code hits.
enum Hit {
    Path(String),
    Code {
        path: String,
        line: usize,
        text: String,
    },
}

/// Validate a literal search query without echoing it in errors.
fn validate_query(raw: &str) -> Result<&str> {
    if raw.trim().is_empty() {
        bail!("Search query must not be empty");
    }
    if raw.len() > MAX_QUERY_BYTES {
        bail!("Search query is too long");
    }
    if raw.chars().any(char::is_control) {
        bail!("Search query must be a single line of text");
    }
    Ok(raw)
}

/// Normalize an optional relative directory prefix without accepting traversal.
fn validate_prefix(raw: &str) -> Result<String> {
    let mut trimmed = raw.trim();
    if trimmed.is_empty() || trimmed == "." || trimmed == "./" {
        return Ok(String::new());
    }
    if trimmed.len() > MAX_PREFIX_BYTES {
        bail!("Search prefix is too long");
    }
    if trimmed.starts_with('/') || trimmed.contains('\\') || trimmed.chars().any(char::is_control) {
        bail!("Search prefix must be a relative project directory");
    }
    while let Some(rest) = trimmed.strip_prefix("./") {
        trimmed = rest;
    }
    let trimmed = trimmed.trim_end_matches('/');
    if trimmed.is_empty()
        || trimmed
            .split('/')
            .any(|part| part.is_empty() || part == "." || part == "..")
    {
        bail!("Search prefix must be a relative project directory");
    }
    Ok(trimmed.to_owned())
}

/// Match a lowercased path against a lowercased directory prefix on component
/// boundaries, or against the exact file path.
fn lower_path_matches_prefix(lower_path: &str, lower_prefix: &str) -> bool {
    if lower_prefix.is_empty() {
        return true;
    }
    if lower_path == lower_prefix {
        return true;
    }
    match lower_path.strip_prefix(lower_prefix) {
        Some(rest) => rest.starts_with('/'),
        None => false,
    }
}

/// Approve one catalog path in-process, discarding all failure details so
/// filtered paths and contents do not leak to the caller.
fn approved_file(root: &Path, path: &str) -> Option<ApprovedFile> {
    let selected = [path.to_owned()];
    api_patch::approve(root, &selected).ok()?.into_iter().next()
}

/// Verify that the candidate workspace exists without exposing its path.
fn ensure_workspace(root: &Path) -> Result<()> {
    let canonical =
        std::fs::canonicalize(root).map_err(|_| anyhow!("Project workspace is unavailable"))?;
    if !canonical.is_dir() {
        bail!("Project workspace is unavailable");
    }
    Ok(())
}

/// Render one deterministic page and an optional next offset.
///
/// The output contains only hit lines and the optional pagination footer. The
/// returned page length is the exact number of rendered hit lines.
fn format_search(hits: &[Hit], offset: usize) -> (String, usize) {
    let page_len = hits.len().min(MAX_SEARCH_HITS);
    if page_len == 0 {
        return (format!("No matches (offset {offset}).\n"), 0);
    }
    let next_offset = if hits.len() > MAX_SEARCH_HITS {
        Some(offset.saturating_add(MAX_SEARCH_HITS))
    } else {
        None
    };

    let mut out = String::new();
    for hit in &hits[..page_len] {
        match hit {
            Hit::Path(path) => {
                out.push_str(path);
                out.push('\n');
            }
            Hit::Code { path, line, text } => {
                out.push_str(path);
                out.push(':');
                out.push_str(&line.to_string());
                out.push_str(": ");
                out.push_str(text);
                out.push('\n');
            }
        }
    }
    if let Some(next) = next_offset {
        out.push_str(&format!("Next offset: {next}\n"));
    }
    (out, page_len)
}

/// Clip a matched code line to a bounded excerpt centered on the match.
fn clip_line(original: &str, lowered: &str, query_lower: &str) -> String {
    let total_chars = original.chars().count();
    if total_chars <= MAX_EXCERPT_CHARS {
        return original.to_owned();
    }
    let match_char = find_match_char(original, lowered, query_lower).unwrap_or(0);
    let start = match_char.saturating_sub(EXCERPT_CONTEXT_CHARS);
    let end = start.saturating_add(MAX_EXCERPT_CHARS).min(total_chars);
    let mut out = String::new();
    if start > 0 {
        out.push_str("...");
    }
    out.extend(original.chars().skip(start).take(end.saturating_sub(start)));
    if end < total_chars {
        out.push_str("...");
    }
    out
}

/// Map a byte offset in the lowercased line back to an original character
/// index. ASCII takes a fast path; other text walks the lowercase mappings.
fn find_match_char(original: &str, lowered: &str, query_lower: &str) -> Option<usize> {
    let lower_byte = lowered.find(query_lower)?;
    if original.is_ascii() && lowered.is_ascii() {
        return Some(original[..lower_byte].chars().count());
    }
    let mut accumulated = 0usize;
    for (original_char, ch) in original.chars().enumerate() {
        for lower_ch in ch.to_lowercase() {
            let next = accumulated.saturating_add(lower_ch.len_utf8());
            if lower_byte < next {
                return Some(original_char);
            }
            accumulated = next;
        }
    }
    None
}

/// Bound one line returned by a read request.
fn clip_read_line(line: &str) -> String {
    if line.chars().count() <= MAX_READ_LINE_CHARS {
        return line.to_owned();
    }
    let mut clipped: String = line.chars().take(MAX_READ_LINE_CHARS).collect();
    clipped.push_str("...");
    clipped
}

/// Case-folded duplicate key on case-insensitive Windows filesystems.
fn path_key(path: &str) -> String {
    if cfg!(windows) {
        path.to_lowercase()
    } else {
        path.to_owned()
    }
}

#[cfg(test)]
mod tests;
