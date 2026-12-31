//! Structured `node:test` event collection and interpretation.
//!
//! Regression proof never decides an outcome by scanning TAP or console text.
//! A tiny custom reporter serializes `node:test` events as JSON lines, and the
//! parser below accepts only a single unambiguous named test result with a
//! structured assertion error. Missing events, duplicate names, skipped
//! tests, suites, runtime exceptions and inconsistent exit statuses all turn
//! into `unknown` with a concrete reason.

use std::fs;
use std::path::Path;

use serde::Deserialize;
use serde_json::Value;

const MAX_EVENTS_BYTES: u64 = 8 * 1024 * 1024;

/// Structured `node:test` driver written into the scratch directory.
///
/// It uses the programmatic `run()` API so no reporter path resolution or
/// console output parsing is involved. Every event is serialized to JSON lines
/// at `NAVO_NODE_EVENTS_PATH`; assertion, runtime and skipped metadata stay
/// machine-readable.
pub(super) const REPORTER_SOURCE: &str = r#"import fs from 'node:fs';
import { run } from 'node:test';

const target = process.env.NAVO_NODE_EVENTS_PATH;
const testFile = process.argv[2];

const limitValue = (value, depth = 0) => {
  if (value === null || value === undefined) return null;
  if (typeof value === 'string') {
    return value.length > 1500 ? value.slice(0, 1500) : value;
  }
  if (typeof value === 'number' || typeof value === 'boolean') return value;
  if (depth >= 2) return String(value).slice(0, 300);
  if (Array.isArray(value)) {
    return value.slice(0, 16).map((item) => limitValue(item, depth + 1));
  }
  const out = {};
  for (const key of Object.keys(value).slice(0, 16)) {
    try {
      out[key] = limitValue(value[key], depth + 1);
    } catch {}
  }
  return out;
};

const ERROR_FIELDS = ['name', 'message', 'code', 'failureType', 'operator', 'actual', 'expected'];
const MAX_CAUSE_DEPTH = 3;

// Serialize only allowlisted structured error fields. Node 22 wraps test
// assertions in an ERR_TEST_FAILURE error whose real cause is nested, so the
// cause chain is kept as bounded structured data. Stacks and arbitrary
// diagnostic properties are intentionally excluded.
const errorInfo = (error, depth = 0) => {
  if (!error || typeof error !== 'object') return null;
  const out = {};
  for (const key of ERROR_FIELDS) {
    try {
      const value = error[key];
      if (value !== undefined) out[key] = limitValue(value);
    } catch {}
  }
  if (depth < MAX_CAUSE_DEPTH) {
    try {
      const cause = error.cause;
      if (cause && typeof cause === 'object') {
        const nested = errorInfo(cause, depth + 1);
        if (nested && Object.keys(nested).length > 0) out.cause = nested;
      }
    } catch {}
  }
  return Object.keys(out).length > 0 ? out : null;
};

const write = (record) => {
  if (!target) return;
  try {
    fs.appendFileSync(target, JSON.stringify(record) + '\n');
  } catch {}
};

let failed = false;
try {
  const stream = run({ files: [testFile] });
  for await (const event of stream) {
    if (event && event.type === 'test:fail') failed = true;
    const data = event && event.data && typeof event.data === 'object' ? event.data : {};
    const details = data.details && typeof data.details === 'object' ? data.details : {};
    write({
      type: typeof event.type === 'string' ? event.type : '',
      data: {
        name: typeof data.name === 'string' ? data.name.slice(0, 500) : '',
        file: typeof data.file === 'string' ? data.file.slice(0, 2000) : null,
        skip: data.skip !== undefined && data.skip !== false,
        todo: data.todo !== undefined && data.todo !== false,
        details: {
          type: typeof details.type === 'string' ? details.type : null,
          passed: typeof details.passed === 'boolean' ? details.passed : null,
          skipped: details.skipped !== undefined && details.skipped !== false,
          todo: details.todo !== undefined && details.todo !== false,
          error: errorInfo(details.error || data.error),
        },
      },
    });
  }
} catch (error) {
  process.exitCode = 2;
  write({
    type: 'navo:error',
    data: {
      name: '',
      file: testFile || null,
      skip: false,
      todo: false,
      details: {
        type: null,
        passed: false,
        skipped: false,
        todo: false,
        error: { name: 'Error', message: String(error && error.message ? error.message : error).slice(0, 1000) },
      },
    },
  });
}
if (failed) process.exitCode = 1;
"#;

/// Process-level facts for one Node run.
pub(super) struct NodeRunStatus {
    pub timed_out: bool,
    pub exit_code: Option<i32>,
    pub success: bool,
    pub output_tail: String,
}

/// Normalized result of one named test case on one revision.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum CaseStatus {
    Passed,
    AssertionFailed,
    Unknown,
}

impl CaseStatus {
    /// Stable report string for the `before` and `after` fields.
    pub(super) fn as_str(self) -> &'static str {
        match self {
            Self::Passed => "passed",
            Self::AssertionFailed => "assertion_failed",
            Self::Unknown => "unknown",
        }
    }
}

/// Outcome plus a bounded human-readable explanation.
#[derive(Clone, Debug)]
pub(super) struct Evaluation {
    pub status: CaseStatus,
    pub detail: String,
}

impl Evaluation {
    fn unknown(detail: impl Into<String>) -> Self {
        Self {
            status: CaseStatus::Unknown,
            detail: detail.into(),
        }
    }
}

#[derive(Deserialize, Default)]
struct RawEvent {
    #[serde(rename = "type", default)]
    kind: String,
    #[serde(default)]
    data: RawData,
}

#[derive(Deserialize, Default)]
struct RawData {
    #[serde(default)]
    name: String,
    #[serde(default)]
    file: Option<String>,
    #[serde(default)]
    skip: Option<Value>,
    #[serde(default)]
    todo: Option<Value>,
    #[serde(default)]
    details: RawDetails,
}

#[derive(Deserialize, Default)]
struct RawDetails {
    #[serde(rename = "type", default)]
    kind: Option<String>,
    #[serde(default)]
    passed: Option<bool>,
    #[serde(default)]
    skipped: Option<Value>,
    #[serde(default)]
    todo: Option<Value>,
    #[serde(default)]
    error: Option<RawError>,
}

#[derive(Deserialize, Default, Clone)]
struct RawError {
    #[serde(default)]
    name: Option<String>,
    #[serde(default)]
    message: Option<String>,
    #[serde(default)]
    code: Option<Value>,
    #[serde(default, rename = "failureType", alias = "failure_type")]
    failure_type: Option<String>,
    #[serde(default)]
    operator: Option<String>,
    /// Structured nested cause emitted by the reporter (for example, Node's
    /// `ERR_TEST_FAILURE` wrapper around a real `ERR_ASSERTION`).
    #[serde(default)]
    cause: Option<Box<RawError>>,
}

/// Read the structured events file produced by a Node run and evaluate one
/// exact named test in the target test file.
pub(super) fn analyze(
    events_path: &Path,
    view_root: &Path,
    target_rel: &str,
    expected_name: &str,
    run: &NodeRunStatus,
) -> Evaluation {
    if run.timed_out {
        return Evaluation::unknown("The Node test runner timed out before completing.");
    }
    let bytes = match fs::read(events_path) {
        Ok(bytes) => bytes,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Vec::new(),
        Err(error) => {
            return Evaluation::unknown(format!("Cannot read structured Node test events: {error}"))
        }
    };
    if bytes.len() as u64 > MAX_EVENTS_BYTES {
        return Evaluation::unknown("Structured Node test events exceed the size limit.");
    }
    let text = match String::from_utf8(bytes) {
        Ok(text) => text,
        Err(_) => return Evaluation::unknown("Structured Node test events are not UTF-8."),
    };
    parse_events(&text, view_root, target_rel, expected_name, run)
}

/// Pure event parser used directly by unit tests.
pub(super) fn parse_events(
    text: &str,
    view_root: &Path,
    target_rel: &str,
    expected_name: &str,
    run: &NodeRunStatus,
) -> Evaluation {
    if run.timed_out {
        return Evaluation::unknown("The Node test runner timed out before completing.");
    }
    let mut events = Vec::new();
    // Track line positions for duplicate detection and other failures.
    let mut result_indices = Vec::new();
    for (line_number, line) in text.lines().enumerate() {
        let line = line.trim();
        if line.is_empty() {
            continue;
        }
        let event: RawEvent = match serde_json::from_str(line) {
            Ok(event) => event,
            Err(_) => {
                return Evaluation::unknown(format!(
                    "Unsupported Node test event format on line {}.",
                    line_number + 1
                ))
            }
        };
        if event.kind == "test:pass" || event.kind == "test:fail" {
            result_indices.push(events.len());
        }
        events.push(event);
    }
    if events.is_empty() {
        return Evaluation::unknown(
            "Node generated no structured test events; only exit status is available.",
        );
    }

    let mut target_indices = Vec::new();
    for index in &result_indices {
        let event = &events[*index];
        if event.data.name != expected_name {
            continue;
        }
        if !file_matches(event.data.file.as_deref(), view_root, target_rel) {
            continue;
        }
        target_indices.push(*index);
    }
    if target_indices.is_empty() {
        // Surface a file-level or earlier failure instead of claiming the
        // requested case passed or failed.
        if let Some(index) = result_indices
            .iter()
            .find(|index| {
                events[**index].kind == "test:fail"
                    && error_is_assertion(events[**index].data.details.error.as_ref())
                        == Some(false)
            })
            .or_else(|| {
                result_indices
                    .iter()
                    .find(|index| events[**index].kind == "test:fail")
            })
        {
            let event = &events[*index];
            let summary = error_summary(event.data.details.error.as_ref())
                .unwrap_or_else(|| "failure without structured error".to_string());
            return Evaluation::unknown(format!(
                "The named test case was not reported; another test or file failed: {} ({summary})",
                clean_name(&event.data.name)
            ));
        }
        return Evaluation::unknown(format!(
            "The named test case \"{}\" was not reported for {}.",
            expected_name, target_rel
        ));
    }
    if target_indices.len() > 1 {
        return Evaluation::unknown(format!(
            "The test case name \"{expected_name}\" matched {} results in {target_rel}; duplicate names are not accepted.",
            target_indices.len()
        ));
    }
    let target_index = target_indices[0];
    let target = &events[target_index];

    // Any other failing test makes the single-case evidence ambiguous, even
    // when the requested case itself passed. Enclosing file-level suites also
    // report `test:fail` when a child fails, so those wrappers are ignored.
    if let Some(other_index) = result_indices.iter().find(|index| {
        **index != target_index
            && events[**index].kind == "test:fail"
            && events[**index].data.details.kind.as_deref() != Some("suite")
            && !file_level_name(&events[**index].data.name, view_root, target_rel)
    }) {
        let other = &events[*other_index];
        let summary = error_summary(other.data.details.error.as_ref())
            .unwrap_or_else(|| "failure without structured error".to_string());
        return Evaluation::unknown(format!(
            "Another test failed alongside \"{expected_name}\": {} ({summary})",
            clean_name(&other.data.name)
        ));
    }

    if skipped(target) {
        return Evaluation::unknown(format!(
            "The test case \"{expected_name}\" was skipped or marked todo."
        ));
    }
    if target.data.details.kind.as_deref() == Some("suite") {
        return Evaluation::unknown(format!(
            "The name \"{expected_name}\" refers to a test suite, not a single test case."
        ));
    }

    if target.kind == "test:pass" {
        if target.data.details.passed == Some(false) {
            return Evaluation::unknown(
                "The Node runner reported an inconsistent pass event with failed details.",
            );
        }
        if run.timed_out {
            return Evaluation::unknown("The Node test runner timed out before completing.");
        }
        if !run.success {
            let suffix = match run.exit_code {
                Some(code) => format!("exit code {code}"),
                None => "termination without an exit code".to_string(),
            };
            return Evaluation::unknown(format!(
                "The test case was reported as passed but the runner ended with {suffix}."
            ));
        }
        return Evaluation {
            status: CaseStatus::Passed,
            detail: format!("The test case \"{expected_name}\" passed."),
        };
    }

    // target.kind == "test:fail"
    if target.data.details.passed == Some(true) {
        return Evaluation::unknown(
            "The Node runner reported an inconsistent failure event with passed details.",
        );
    }
    let Some(error) = target.data.details.error.as_ref() else {
        return Evaluation::unknown(format!(
            "The test case \"{expected_name}\" failed without a structured error object."
        ));
    };
    let Some(assertion) = error_is_assertion(Some(error)) else {
        let summary = error_summary(Some(error)).unwrap_or_else(|| "unknown error".to_string());
        let suffix = match run.output_tail.trim() {
            "" => String::new(),
            tail => format!(" Runner output: {}", clip(&sanitize_diagnostic(tail), 300)),
        };
        return Evaluation::unknown(format!(
            "The test case failed with a runtime error rather than an assertion: {summary}.{suffix}"
        ));
    };
    if !assertion {
        let summary = error_summary(Some(error)).unwrap_or_else(|| "unknown error".to_string());
        return Evaluation::unknown(format!(
            "The test case failed with a runtime error rather than an assertion: {summary}"
        ));
    }
    if run.success {
        return Evaluation::unknown(
            "The runner reported an assertion failure but exited successfully.",
        );
    }
    if run.exit_code.is_none() {
        return Evaluation::unknown(
            "The runner was terminated without an exit code while reporting an assertion failure.",
        );
    }
    Evaluation {
        status: CaseStatus::AssertionFailed,
        detail: format!(
            "The test case \"{expected_name}\" failed an assertion: {}",
            error_summary(Some(error)).unwrap_or_else(|| "assertion failed".to_string())
        ),
    }
}

/// Maximum number of nested `cause` links inspected. Real Node wraps one
/// assertion in a single `ERR_TEST_FAILURE`; the bound keeps malformed or
/// cyclic payloads from being walked indefinitely.
const MAX_CAUSE_DEPTH: usize = 4;

fn error_code(error: &RawError) -> Option<&str> {
    match error.code.as_ref() {
        Some(Value::String(text)) => Some(text.as_str()),
        _ => None,
    }
}

/// A direct structured assertion error, never inferred from message text.
fn is_direct_assertion(error: &RawError) -> bool {
    error_code(error) == Some("ERR_ASSERTION") || error.name.as_deref() == Some("AssertionError")
}

/// Node's test runner wraps test-body failures in `ERR_TEST_FAILURE`. Only
/// this structured wrapper may be unwrapped; an arbitrary runtime error that
/// happens to carry an assertion in its cause chain is not an assertion.
fn is_test_failure_wrapper(error: &RawError) -> bool {
    error_code(error) == Some("ERR_TEST_FAILURE")
}

fn find_assertion(error: &RawError, depth: usize) -> Option<&RawError> {
    if is_direct_assertion(error) {
        return Some(error);
    }
    if depth >= MAX_CAUSE_DEPTH || !is_test_failure_wrapper(error) {
        return None;
    }
    find_assertion(error.cause.as_deref()?, depth + 1)
}

/// Follow structured causes only to find a diagnostic source for summaries.
fn diagnostic_source(error: &RawError) -> &RawError {
    if let Some(assertion) = find_assertion(error, 0) {
        return assertion;
    }
    let mut current = error;
    for _ in 0..MAX_CAUSE_DEPTH {
        if !is_test_failure_wrapper(current) {
            break;
        }
        let Some(cause) = current.cause.as_deref() else {
            break;
        };
        if !has_structured_fields(cause) {
            break;
        }
        current = cause;
    }
    current
}

fn has_structured_fields(error: &RawError) -> bool {
    error.name.is_some()
        || error.code.is_some()
        || error.message.is_some()
        || error.failure_type.is_some()
}

/// `Some(true)` for assertion errors, `Some(false)` for runtime errors and
/// `None` when no structured error is available.
fn error_is_assertion(error: Option<&RawError>) -> Option<bool> {
    let error = error?;
    if find_assertion(error, 0).is_some() {
        Some(true)
    } else if has_structured_fields(error) {
        Some(false)
    } else {
        None
    }
}

/// Collapse raw diagnostic text (newlines, tabs, control characters and
/// repeated whitespace) into one bounded single-line string.
fn sanitize_diagnostic(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut pending_space = false;
    for ch in text.chars() {
        if ch.is_control() || ch.is_whitespace() {
            pending_space = !out.is_empty();
        } else {
            if pending_space {
                out.push(' ');
                pending_space = false;
            }
            out.push(ch);
        }
    }
    out
}

fn error_summary(error: Option<&RawError>) -> Option<String> {
    let error = diagnostic_source(error?);
    let mut parts = Vec::new();
    if let Some(name) = error.name.as_deref().filter(|value| !value.is_empty()) {
        parts.push(sanitize_diagnostic(name));
    }
    if let Some(message) = error.message.as_deref().filter(|value| !value.is_empty()) {
        parts.push(sanitize_diagnostic(message));
    }
    if let Some(code) = error_code(error).filter(|value| !value.is_empty()) {
        if !parts.iter().any(|part| part.contains(code)) {
            parts.push(format!("[{code}]"));
        }
    }
    if parts.is_empty() {
        if let Some(failure_type) = error.failure_type.as_deref() {
            parts.push(sanitize_diagnostic(failure_type));
        }
    }
    if parts.is_empty() {
        return None;
    }
    let mut summary = parts.join(": ");
    if let Some(operator) = error.operator.as_deref() {
        summary.push_str(&format!(" (operator: {})", sanitize_diagnostic(operator)));
    }
    Some(clip(&summary, 400))
}

fn skipped(event: &RawEvent) -> bool {
    truthy(event.data.skip.as_ref())
        || truthy(event.data.todo.as_ref())
        || truthy(event.data.details.skipped.as_ref())
        || truthy(event.data.details.todo.as_ref())
}

fn truthy(value: Option<&Value>) -> bool {
    match value {
        Some(Value::Bool(flag)) => *flag,
        Some(Value::Null) | None => false,
        Some(Value::String(text)) => !text.is_empty(),
        Some(Value::Number(number)) => number.as_f64().is_some_and(|value| value != 0.0),
        Some(_) => true,
    }
}

fn clean_name(name: &str) -> String {
    let sanitized = sanitize_diagnostic(name);
    if sanitized.is_empty() {
        "<unnamed>".to_string()
    } else {
        clip(&sanitized, 120)
    }
}

/// Whether an event name looks like the test file wrapper rather than a case.
fn file_level_name(name: &str, view_root: &Path, target_rel: &str) -> bool {
    let name = name.trim();
    if name.is_empty() {
        return true;
    }
    let name = name.replace('\\', "/");
    let target = target_rel.replace('\\', "/");
    let expected = view_root
        .join(target_rel)
        .to_string_lossy()
        .replace('\\', "/");
    let basename = target.rsplit('/').next().unwrap_or(&target);
    let same = |left: &str, right: &str| {
        if cfg!(windows) {
            left.eq_ignore_ascii_case(right)
        } else {
            left == right
        }
    };
    same(&name, &target)
        || same(&name, &expected)
        || same(&name, basename)
        || name.ends_with(&format!("/{target}"))
}

fn file_matches(event_file: Option<&str>, view_root: &Path, target_rel: &str) -> bool {
    let Some(event_file) = event_file else {
        return false;
    };
    let decoded = decode_event_file(event_file);
    let event_path = if decoded.is_absolute() {
        decoded
    } else {
        view_root.join(decoded)
    };
    let expected = view_root.join(target_rel);
    let normalize = |path: &Path| {
        fs::canonicalize(path)
            .map(|resolved| normalize_path(&resolved))
            .unwrap_or_else(|_| normalize_path(path))
    };
    normalize(&event_path) == normalize(&expected)
}

fn decode_event_file(file: &str) -> std::path::PathBuf {
    if let Some(rest) = file.strip_prefix("file://") {
        let mut decoded = rest
            .replace("%20", " ")
            .replace("%23", "#")
            .replace("%25", "%");
        #[cfg(windows)]
        {
            if decoded.starts_with('/') && decoded.len() > 3 && decoded.as_bytes()[2] == b':' {
                decoded.remove(0);
            }
        }
        return std::path::PathBuf::from(decoded);
    }
    std::path::PathBuf::from(file)
}

fn normalize_path(path: &Path) -> String {
    let raw = path.to_string_lossy().replace('\\', "/");
    let trimmed = if let Some(rest) = raw.strip_prefix("//?/") {
        rest
    } else {
        raw.as_str()
    };
    let trimmed = trimmed.trim_end_matches('/');
    if cfg!(windows) {
        trimmed.to_lowercase()
    } else {
        trimmed.to_owned()
    }
}

fn clip(text: &str, max_chars: usize) -> String {
    if text.chars().count() <= max_chars {
        return text.to_string();
    }
    let mut clipped: String = text.chars().take(max_chars).collect();
    clipped.push_str("...");
    clipped
}

#[cfg(test)]
mod tests {
    use super::*;

    fn run(success: bool, exit_code: Option<i32>) -> NodeRunStatus {
        NodeRunStatus {
            timed_out: false,
            exit_code,
            success,
            output_tail: String::new(),
        }
    }

    fn event(kind: &str, name: &str, file: &str, error: Option<&str>, extra: &str) -> String {
        let error_json = error.unwrap_or("null");
        format!(
            "{{\"type\":\"{kind}\",\"data\":{{\"name\":\"{name}\",\"file\":\"{file}\",\"details\":{{\"type\":\"test\",\"passed\":{passed},\"error\":{error_json}{extra}}}}}}}",
            passed = kind == "test:pass"
        )
    }

    #[test]
    fn accepts_one_structured_pass_and_one_assertion_failure() {
        let root = Path::new("view");
        let file = "test/shipping.test.cjs";
        let pass = event("test:pass", "free shipping", file, None, "");
        let result = parse_events(
            &pass,
            root,
            "test/shipping.test.cjs",
            "free shipping",
            &run(true, Some(0)),
        );
        assert_eq!(result.status, CaseStatus::Passed, "{}", result.detail);

        let fail = event(
            "test:fail",
            "free shipping",
            file,
            Some(
                "{\"name\":\"AssertionError\",\"code\":\"ERR_ASSERTION\",\"message\":\"5 !== 0\"}",
            ),
            "",
        );
        let result = parse_events(
            &fail,
            root,
            "test/shipping.test.cjs",
            "free shipping",
            &run(false, Some(1)),
        );
        assert_eq!(
            result.status,
            CaseStatus::AssertionFailed,
            "{}",
            result.detail
        );
        assert!(
            result.detail.contains("AssertionError"),
            "{}",
            result.detail
        );
    }

    #[test]
    fn runtime_errors_do_not_count_as_assertion_failures() {
        let root = Path::new("view");
        let file = "test/shipping.test.cjs";
        let fail = event(
            "test:fail",
            "free shipping",
            file,
            Some("{\"name\":\"Error\",\"code\":\"ERR_MODULE_NOT_FOUND\",\"message\":\"Cannot find module\"}"),
            "",
        );
        let result = parse_events(
            &fail,
            root,
            "test/shipping.test.cjs",
            "free shipping",
            &run(false, Some(1)),
        );
        assert_eq!(result.status, CaseStatus::Unknown, "{}", result.detail);
        assert!(result.detail.contains("runtime error"), "{}", result.detail);
    }

    #[test]
    fn duplicate_names_skips_other_failures_and_missing_events_are_unknown() {
        let root = Path::new("view");
        let file = "test/shipping.test.cjs";
        let name = "free shipping";
        let pass = event("test:pass", name, file, None, "");
        let duplicate = format!("{pass}\n{pass}\n");
        assert_eq!(
            parse_events(
                &duplicate,
                root,
                "test/shipping.test.cjs",
                name,
                &run(true, Some(0))
            )
            .status,
            CaseStatus::Unknown
        );
        let skipped = event("test:pass", name, file, None, ",\"skipped\":true");
        assert_eq!(
            parse_events(
                &skipped,
                root,
                "test/shipping.test.cjs",
                name,
                &run(true, Some(0))
            )
            .status,
            CaseStatus::Unknown
        );
        let other_fail = event(
            "test:fail",
            "other test",
            file,
            Some("{\"name\":\"AssertionError\",\"code\":\"ERR_ASSERTION\",\"message\":\"bad\"}"),
            "",
        );
        let combined = format!("{pass}\n{other_fail}\n");
        assert_eq!(
            parse_events(
                &combined,
                root,
                "test/shipping.test.cjs",
                name,
                &run(false, Some(1))
            )
            .status,
            CaseStatus::Unknown
        );
        assert_eq!(
            parse_events(
                "",
                root,
                "test/shipping.test.cjs",
                name,
                &run(false, Some(1))
            )
            .status,
            CaseStatus::Unknown
        );
        assert_eq!(
            parse_events(
                "not json\n",
                root,
                "test/shipping.test.cjs",
                name,
                &run(false, Some(1))
            )
            .status,
            CaseStatus::Unknown
        );
    }

    #[test]
    fn exit_status_timeouts_and_wrong_files_cannot_be_reinterpreted() {
        let root = Path::new("view");
        let file = "test/shipping.test.cjs";
        let name = "free shipping";
        let pass = event("test:pass", name, file, None, "");
        let fail = event(
            "test:fail",
            name,
            file,
            Some("{\"name\":\"AssertionError\",\"code\":\"ERR_ASSERTION\",\"message\":\"bad\"}"),
            "",
        );
        assert_eq!(
            parse_events(
                &pass,
                root,
                "test/shipping.test.cjs",
                name,
                &run(false, Some(1))
            )
            .status,
            CaseStatus::Unknown
        );
        assert_eq!(
            parse_events(
                &fail,
                root,
                "test/shipping.test.cjs",
                name,
                &run(true, Some(0))
            )
            .status,
            CaseStatus::Unknown
        );
        let timed_out = NodeRunStatus {
            timed_out: true,
            exit_code: None,
            success: false,
            output_tail: "timed out".into(),
        };
        assert_eq!(
            parse_events(&pass, root, "test/shipping.test.cjs", name, &timed_out).status,
            CaseStatus::Unknown
        );
        assert_eq!(
            parse_events(
                &pass,
                root,
                "test/other.test.cjs",
                name,
                &run(true, Some(0))
            )
            .status,
            CaseStatus::Unknown
        );
        let suite = event("test:pass", name, file, None, "").replace(
            "\"details\":{\"type\":\"test\"",
            "\"details\":{\"type\":\"suite\"",
        );
        assert_eq!(
            parse_events(
                &suite,
                root,
                "test/shipping.test.cjs",
                name,
                &run(true, Some(0))
            )
            .status,
            CaseStatus::Unknown
        );
    }

    #[test]
    fn node_wrapped_assertion_failure_is_structured_and_sanitized() {
        let root = Path::new("view");
        let file = "test/shipping.test.cjs";
        let name = "orders of 100 ship free";
        let fail = event(
            "test:fail",
            name,
            file,
            Some(
                "{\"name\":\"Error\",\"code\":\"ERR_TEST_FAILURE\",\"failureType\":\"testCodeFailure\",\"message\":\"Expected values to be strictly equal:\\n\\n5 !== 0\\n\",\"stack\":\"Error: raw stack at /tmp/secret\",\"cause\":{\"name\":\"AssertionError\",\"code\":\"ERR_ASSERTION\",\"message\":\"Expected values to be strictly equal:\\n\\n5 !== 0\\n\",\"operator\":\"strictEqual\"}}",
            ),
            "",
        );
        let result = parse_events(
            &fail,
            root,
            "test/shipping.test.cjs",
            name,
            &run(false, Some(1)),
        );
        assert_eq!(
            result.status,
            CaseStatus::AssertionFailed,
            "{}",
            result.detail
        );
        assert!(
            result.detail.contains("AssertionError"),
            "{}",
            result.detail
        );
        assert!(result.detail.contains("5 !== 0"), "{}", result.detail);
        assert!(!result.detail.contains('\n'), "{}", result.detail);
        assert!(!result.detail.contains("raw stack"), "{}", result.detail);
        assert!(
            !result.detail.contains("ERR_TEST_FAILURE"),
            "{}",
            result.detail
        );
    }

    #[test]
    fn broad_test_failure_wrappers_and_runtime_causes_stay_unknown() {
        let root = Path::new("view");
        let file = "test/shipping.test.cjs";
        let name = "free shipping";
        let cases = [
            // Broad ERR_TEST_FAILURE with assertion words only in the message.
            "{\"name\":\"Error\",\"code\":\"ERR_TEST_FAILURE\",\"message\":\"ERR_ASSERTION AssertionError in message only\"}",
            // Wrapper around an ordinary runtime error.
            "{\"name\":\"Error\",\"code\":\"ERR_TEST_FAILURE\",\"cause\":{\"name\":\"TypeError\",\"code\":\"ERR_INVALID_ARG_TYPE\",\"message\":\"bad argument\"}}",
            // Runtime errors may not borrow an assertion from a nested cause.
            "{\"name\":\"Error\",\"code\":\"ERR_RUNTIME\",\"message\":\"boom\",\"cause\":{\"name\":\"AssertionError\",\"code\":\"ERR_ASSERTION\",\"message\":\"bad\"}}",
            // Assertion-looking text without structured codes is not enough.
            "{\"name\":\"Error\",\"message\":\"AssertionError [ERR_ASSERTION]: 5 !== 0\"}",
        ];
        for error in cases {
            let fail = event("test:fail", name, file, Some(error), "");
            let result = parse_events(
                &fail,
                root,
                "test/shipping.test.cjs",
                name,
                &run(false, Some(1)),
            );
            assert_eq!(
                result.status,
                CaseStatus::Unknown,
                "{error}: {}",
                result.detail
            );
            assert!(
                result.detail.contains("runtime error"),
                "{error}: {}",
                result.detail
            );
        }
    }

    #[test]
    fn wrapped_assertions_respect_skip_duplicates_and_target_file() {
        let root = Path::new("view");
        let file = "test/shipping.test.cjs";
        let name = "free shipping";
        let error = "{\"name\":\"Error\",\"code\":\"ERR_TEST_FAILURE\",\"cause\":{\"name\":\"AssertionError\",\"code\":\"ERR_ASSERTION\",\"message\":\"5 !== 0\"}}";
        let fail = event("test:fail", name, file, Some(error), "");
        let duplicate = format!("{fail}\n{fail}\n");
        assert_eq!(
            parse_events(
                &duplicate,
                root,
                "test/shipping.test.cjs",
                name,
                &run(false, Some(1)),
            )
            .status,
            CaseStatus::Unknown
        );
        let skipped = event("test:fail", name, file, Some(error), ",\"skipped\":true");
        assert_eq!(
            parse_events(
                &skipped,
                root,
                "test/shipping.test.cjs",
                name,
                &run(false, Some(1)),
            )
            .status,
            CaseStatus::Unknown
        );
        assert_eq!(
            parse_events(
                &fail,
                root,
                "test/other.test.cjs",
                name,
                &run(false, Some(1)),
            )
            .status,
            CaseStatus::Unknown
        );
        let other = event("test:fail", "other test", file, Some(error), "");
        let combined = format!("{fail}\n{other}\n");
        assert_eq!(
            parse_events(
                &combined,
                root,
                "test/shipping.test.cjs",
                name,
                &run(false, Some(1)),
            )
            .status,
            CaseStatus::Unknown
        );
    }
}
