//! Strict structured JSON patch validation for lead conflict resolution.
//!
//! The lead resolves a conflict by returning the same JSON replacement patch
//! shape used for approved files. Edits are validated against the current
//! merged (`ours`) content before anything is accepted. A resolution that
//! still contains conflict markers or simply returns BASE, OURS or THEIRS
//! unchanged is rejected so conflicts cannot be papered over.

use anyhow::{anyhow, bail, Result};
use serde::Deserialize;

/// Maximum accepted model answer size in bytes.
const MAX_ANSWER_BYTES: usize = 1024 * 1024;
/// Maximum number of edits accepted in one resolution patch.
const MAX_EDITS: usize = 200;
/// Maximum accepted plain summary length in bytes.
const MAX_SUMMARY_BYTES: usize = 16 * 1024;
/// Maximum accepted `before` context size in bytes.
const MAX_BEFORE_BYTES: usize = 256 * 1024;
/// Maximum accepted resolved file size in bytes.
const MAX_FILE_BYTES: usize = 1024 * 1024;

/// Leading tokens of conflict marker lines that must never survive resolution.
const CONFLICT_MARKER_TOKENS: [&str; 4] = ["<<<<<<<", "=======", ">>>>>>>", "|||||||"];

#[derive(Debug, Deserialize)]
struct PatchAnswer {
    summary: String,
    edits: Vec<Edit>,
}

#[derive(Debug, Deserialize)]
struct Edit {
    path: String,
    before: String,
    after: String,
}

/// Apply one lead JSON patch to `ours` and validate the resolved content.
///
/// `base` is the original approved content, `ours` the accumulated merged
/// content before the conflicting worker, and `theirs` the worker's content.
/// Returns the resolved content after all edits are applied in order.
pub(super) fn resolve(
    base: &str,
    ours: &str,
    theirs: &str,
    path: &str,
    answer: &str,
) -> Result<String> {
    if answer.len() > MAX_ANSWER_BYTES {
        bail!("Conflict resolution patch exceeds the size limit of {MAX_ANSWER_BYTES} bytes");
    }
    let trimmed = answer.trim();
    if trimmed.is_empty() {
        bail!("Conflict resolution patch is empty");
    }
    let json_text = strip_fence(trimmed)?;
    let parsed: PatchAnswer = serde_json::from_str(json_text).map_err(|error| {
        anyhow!("Conflict resolution must be one JSON object with summary and edits: {error}")
    })?;
    if parsed.summary.len() > MAX_SUMMARY_BYTES {
        bail!("Conflict resolution summary exceeds the size limit of {MAX_SUMMARY_BYTES} bytes");
    }
    if parsed.edits.is_empty() {
        bail!("Conflict resolution patch contains no edits");
    }
    if parsed.edits.len() > MAX_EDITS {
        bail!("Conflict resolution patch contains more than {MAX_EDITS} edits");
    }

    let mut working = ours.to_string();
    for edit in &parsed.edits {
        if edit.path != path {
            bail!(
                "Conflict resolution edit targets unexpected file '{}' (expected '{path}')",
                clip(&edit.path)
            );
        }
        if edit.before.is_empty() {
            bail!("Conflict resolution edit for {path} has an empty context");
        }
        if edit.before.len() > MAX_BEFORE_BYTES {
            bail!("Conflict resolution edit context for {path} exceeds the size limit");
        }
        if edit.after.len() > MAX_FILE_BYTES {
            bail!("Conflict resolution replacement for {path} exceeds the size limit");
        }
        let matches = count_overlapping(&working, &edit.before);
        if matches == 0 {
            bail!("Conflict resolution edit context was not found in {path}");
        }
        if matches > 1 {
            bail!("Conflict resolution edit context is not unique in {path}");
        }
        let position = working
            .find(&edit.before)
            .ok_or_else(|| anyhow!("Conflict resolution edit context disappeared in {path}"))?;
        let next = {
            let mut next = String::with_capacity(
                working
                    .len()
                    .saturating_sub(edit.before.len())
                    .saturating_add(edit.after.len()),
            );
            next.push_str(&working[..position]);
            next.push_str(&edit.after);
            next.push_str(&working[position + edit.before.len()..]);
            next
        };
        if next.len() > MAX_FILE_BYTES {
            bail!(
                "Conflict resolution for {path} exceeds the file size limit of {MAX_FILE_BYTES} bytes"
            );
        }
        working = next;
    }

    validate_resolution(base, ours, theirs, &working, path)?;
    Ok(working)
}

/// Reject conflict markers and resolutions that leave any side unchanged.
fn validate_resolution(
    base: &str,
    ours: &str,
    theirs: &str,
    resolved: &str,
    path: &str,
) -> Result<()> {
    if has_conflict_marker_line(resolved) {
        bail!("Conflict resolution for {path} still contains conflict markers");
    }
    if resolved == base || resolved == ours || resolved == theirs {
        bail!(
            "Conflict resolution for {path} must integrate both sides instead of leaving a side unchanged"
        );
    }
    Ok(())
}

/// Detect a real conflict marker line, ignoring unrelated decorations such as
/// comment dividers (`// ========`) or inline strings.
fn has_conflict_marker_line(content: &str) -> bool {
    content.lines().any(|line| {
        let trimmed = line.trim_start();
        CONFLICT_MARKER_TOKENS.iter().any(|marker| {
            trimmed.strip_prefix(marker).is_some_and(|rest| {
                rest.is_empty() || rest.chars().next().is_some_and(char::is_whitespace)
            })
        })
    })
}

/// Parse one optional outer code fence, mirroring approved-file patches.
fn strip_fence(text: &str) -> Result<&str> {
    if !text.starts_with("```") {
        return Ok(text);
    }
    if text.len() < 6 || !text.ends_with("```") {
        bail!("Conflict resolution patch has an unclosed code fence");
    }
    let inner = text[3..text.len() - 3].trim();
    let inner = match inner.split_once('\n') {
        Some((first, rest))
            if !first.trim().is_empty()
                && first.trim().chars().all(|ch| ch.is_ascii_alphanumeric()) =>
        {
            rest.trim()
        }
        _ => inner,
    };
    Ok(inner)
}

/// Count overlapping occurrences so ambiguous replacement contexts fail closed.
fn count_overlapping(haystack: &str, needle: &str) -> usize {
    if needle.is_empty() {
        return 0;
    }
    let step = needle
        .chars()
        .next()
        .map(char::len_utf8)
        .unwrap_or(1)
        .max(1);
    let mut count = 0usize;
    let mut start = 0usize;
    while start < haystack.len() {
        let Some(offset) = haystack[start..].find(needle) else {
            break;
        };
        count += 1;
        if count > 1 {
            break;
        }
        start += offset + step;
    }
    count
}

/// Bound paths echoed in error messages.
fn clip(text: &str) -> String {
    const MAX_ERROR_PATH_CHARS: usize = 120;
    if text.chars().count() <= MAX_ERROR_PATH_CHARS {
        return text.to_owned();
    }
    let clipped: String = text.chars().take(MAX_ERROR_PATH_CHARS).collect();
    format!("{clipped}...")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn applies_sequential_edits_to_ours_and_returns_integrated_result() {
        let base = "left = 1;\nright = 1;\n";
        let ours = "left = 2;\nright = 1;\n";
        let theirs = "left = 1;\nright = 2;\n";
        let answer = r#"{"summary":"merged both sides","edits":[
            {"path":"src/a.js","before":"right = 1;","after":"right = 2;"},
            {"path":"src/a.js","before":"left = 2;","after":"left = 2; // kept"}
        ]}"#;
        let resolved = resolve(base, ours, theirs, "src/a.js", answer).unwrap();
        assert_eq!(resolved, "left = 2; // kept\nright = 2;\n");

        let fenced = format!("```json\n{answer}\n```");
        assert_eq!(
            resolve(base, ours, theirs, "src/a.js", &fenced).unwrap(),
            resolved
        );
    }

    #[test]
    fn rejects_markers_unchanged_sides_and_invalid_patches() {
        let base = "left = 1;\nright = 1;\n";
        let ours = "left = 2;\nright = 1;\n";
        let theirs = "left = 1;\nright = 2;\n";

        let unchanged_ours = r#"{"summary":"x","edits":[{"path":"src/a.js","before":"left = 2;","after":"left = 2;"}]}"#;
        assert!(resolve(base, ours, theirs, "src/a.js", unchanged_ours).is_err());

        let unchanged_theirs = r#"{"summary":"x","edits":[{"path":"src/a.js","before":"left = 2;\nright = 1;","after":"left = 1;\nright = 2;"}]}"#;
        assert!(resolve(base, ours, theirs, "src/a.js", unchanged_theirs).is_err());

        let unchanged_base = r#"{"summary":"x","edits":[{"path":"src/a.js","before":"left = 2;\nright = 1;","after":"left = 1;\nright = 1;"}]}"#;
        assert!(resolve(base, ours, theirs, "src/a.js", unchanged_base).is_err());

        let markers = r#"{"summary":"x","edits":[{"path":"src/a.js","before":"right = 1;","after":"<<<<<<< ours\nright = 1;\n=======\nright = 2;\n>>>>>>> theirs"}]}"#;
        let err = resolve(base, ours, theirs, "src/a.js", markers)
            .unwrap_err()
            .to_string();
        assert!(err.contains("conflict markers"), "{err}");

        for bad in [
            "",
            "plain prose",
            r#"{"summary":"x","edits":[]}"#,
            r#"{"edits":[{"path":"src/a.js","before":"left = 2;","after":"x"}]}"#,
            r#"{"summary":"x","edits":[{"path":"src/other.js","before":"left = 2;","after":"x"}]}"#,
            r#"{"summary":"x","edits":[{"path":"src/a.js","before":"","after":"x"}]}"#,
            r#"{"summary":"x","edits":[{"path":"src/a.js","before":"missing","after":"x"}]}"#,
            r#"{"summary":"x","edits":[{"path":"src/a.js","before":" = ","after":"x"}]}"#,
        ] {
            assert!(
                resolve(base, ours, theirs, "src/a.js", bad).is_err(),
                "patch should be rejected: {bad}"
            );
        }
        // Unrelated decorations that merely contain marker tokens are allowed.
        let decorated = r#"{"summary":"x","edits":[{"path":"src/a.js","before":"right = 1;","after":"// ========\nright = 2;"}]}"#;
        assert_eq!(
            resolve(base, ours, theirs, "src/a.js", decorated).unwrap(),
            "left = 2;\n// ========\nright = 2;\n"
        );

        // Real conflict marker lines remain rejected, including the base marker.
        for marker in ["||||||| base\nright = 1;", "  <<<<<<< ours\nright = 1;"] {
            let answer = format!(
                r#"{{"summary":"x","edits":[{{"path":"src/a.js","before":"right = 1;","after":{}}}]}}"#,
                serde_json::to_string(marker).unwrap()
            );
            let err = resolve(base, ours, theirs, "src/a.js", &answer)
                .unwrap_err()
                .to_string();
            assert!(err.contains("conflict markers"), "{err}");
        }

        // A context repeated after the first edit is not unique.
        let duplicate =
            r#"{"summary":"x","edits":[{"path":"src/a.js","before":"x = 1;","after":"x = 2;"}]}"#;
        let err = resolve(
            "x = 1;\nx = 1;\nb = 1;\n",
            "x = 1;\nx = 1;\nb = 2;\n",
            "x = 1;\nb = 1;\nc = 1;\n",
            "src/a.js",
            duplicate,
        )
        .unwrap_err()
        .to_string();
        assert!(err.contains("not unique"), "{err}");
    }
}
