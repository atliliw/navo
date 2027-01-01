//! Fixed Node harness for one local input sample.
//!
//! The sample path only accepts a synchronous CommonJS function that is
//! already present as a `.cjs` file on both sides of the comparison. The
//! harness is generated from a fixed template; the module path, export name,
//! arguments and expected value are embedded as serialized JSON data and are
//! never concatenated into executable source. Errors thrown by the module,
//! internal assertion errors, thenables, non-JSON values and loading problems
//! are converted to plain runtime errors so that only the harness's own
//! comparison produces an assertion failure.

use anyhow::{bail, Context, Result};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use uuid::Uuid;

use super::Suite;

/// Fixed test case name reported by the sample harness.
pub(crate) const CASE_NAME: &str = "navo local sample";

const MAX_SAMPLE_JSON_BYTES: usize = 64 * 1024;
const MAX_SAMPLE_DEPTH: usize = 12;
const MAX_SAMPLE_ITEMS: usize = 256;
const MAX_SAMPLE_STRING_BYTES: usize = 16 * 1024;
const MAX_SAMPLE_KEY_BYTES: usize = 256;
const MAX_EXPORT_BYTES: usize = 128;

/// User-confirmed local sample: one named CommonJS export and JSON data.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct Sample {
    pub module: String,
    pub export: String,
    pub args: Value,
    pub expected: Value,
}

/// Validate a sample using syntax and snapshot-independent limits only.
pub(crate) fn validate(sample: &Sample) -> Result<()> {
    let normalized = crate::delivery::api_patch::validate_path(&sample.module)
        .with_context(|| format!("Unsafe sample module path: {}", sample.module))?;
    if normalized != sample.module {
        bail!("Sample module path must be normalized: {}", sample.module);
    }
    if !normalized.ends_with(".cjs") {
        bail!("Sample module must be a CommonJS .cjs file: {normalized}");
    }
    if normalized.split('/').any(|part| part.starts_with('.')) {
        bail!("Sample module must not use hidden path components: {normalized}");
    }
    if crate::workspace::patch::is_protected_test_path(&normalized, Suite::Node) {
        bail!("Sample module must be a source module, not a test file: {normalized}");
    }
    validate_export(&sample.export)?;
    if !sample.args.is_array() {
        bail!("Sample arguments must be a JSON array");
    }
    check_json(&sample.args, "arguments")?;
    check_json(&sample.expected, "expected value")?;
    Ok(())
}

/// Validate a named export without allowing prototype or accessor tricks.
fn validate_export(name: &str) -> Result<()> {
    if name.is_empty() || name.len() > MAX_EXPORT_BYTES {
        bail!("Sample export name is missing or too long");
    }
    let mut chars = name.chars();
    let Some(first) = chars.next() else {
        bail!("Sample export name is missing");
    };
    if !(first.is_ascii_alphabetic() || first == '_' || first == '$') {
        bail!("Sample export must be a plain JavaScript identifier");
    }
    if !chars.all(|ch| ch.is_ascii_alphanumeric() || ch == '_' || ch == '$') {
        bail!("Sample export must be a plain JavaScript identifier");
    }
    if matches!(name, "__proto__" | "prototype" | "constructor") {
        bail!("Sample export name is not allowed");
    }
    Ok(())
}

/// Check bounded JSON size, item count, key length and nesting depth.
fn check_json(value: &Value, label: &str) -> Result<()> {
    let mut stack = vec![(value, 0usize)];
    while let Some((current, depth)) = stack.pop() {
        if depth > MAX_SAMPLE_DEPTH {
            bail!("Sample {label} exceed the supported nesting depth");
        }
        match current {
            Value::Null | Value::Bool(_) | Value::Number(_) => {}
            Value::String(text) => {
                if text.len() > MAX_SAMPLE_STRING_BYTES {
                    bail!("Sample {label} contain an overly long string");
                }
            }
            Value::Array(items) => {
                if items.len() > MAX_SAMPLE_ITEMS {
                    bail!("Sample {label} contain too many array items");
                }
                for item in items {
                    stack.push((item, depth + 1));
                }
            }
            Value::Object(map) => {
                if map.len() > MAX_SAMPLE_ITEMS {
                    bail!("Sample {label} contain too many object keys");
                }
                for (key, item) in map {
                    if key.len() > MAX_SAMPLE_KEY_BYTES {
                        bail!("Sample {label} contain an overly long object key");
                    }
                    stack.push((item, depth + 1));
                }
            }
        }
    }
    let bytes = serde_json::to_vec(value).context("Cannot serialize sample JSON data")?;
    if bytes.len() > MAX_SAMPLE_JSON_BYTES {
        bail!("Sample {label} exceed the size limit");
    }
    Ok(())
}

/// Reserved file name for the temporary sample harness.
///
/// The random name makes collisions with repository files practically
/// impossible; callers still verify absence on both sides before writing.
pub(crate) fn temporary_file_name() -> String {
    format!("navo-local-sample-{}.test.cjs", Uuid::new_v4())
}

/// Generate the fixed harness source with sample data embedded as JSON.
///
/// The payload is encoded as a JSON string literal containing JSON text and
/// parsed with `JSON.parse`, so quotes, newlines or code-like input remain data.
pub(crate) fn harness_source(sample: &Sample) -> Result<String> {
    validate(sample)?;
    let config = serde_json::json!({
        "caseName": CASE_NAME,
        "module": sample.module,
        "exportName": sample.export,
        "args": sample.args,
        "expected": sample.expected,
    });
    let config_json = serde_json::to_string(&config).context("Cannot serialize sample config")?;
    let mut literal =
        serde_json::to_string(&config_json).context("Cannot encode sample config literal")?;
    // JavaScript string literals may not contain raw line separators.
    literal = literal
        .replace('\u{2028}', "\\u2028")
        .replace('\u{2029}', "\\u2029");
    Ok(TEMPLATE.replace("__NAVO_SAMPLE_CONFIG__", &literal))
}

const TEMPLATE: &str = r#"'use strict';
const test = require('node:test');
const assert = require('node:assert/strict');
const path = require('node:path');

const raw = __NAVO_SAMPLE_CONFIG__;
const config = JSON.parse(raw);

const canonical = (value, depth, seen) => {
  if (depth > 64) throw new Error('Result exceeds the supported nesting depth');
  if (value === null) return 'null';
  const kind = typeof value;
  if (kind === 'boolean') return value ? 'true' : 'false';
  if (kind === 'number') {
    if (!Number.isFinite(value)) throw new Error('Result is not a finite JSON number');
    return JSON.stringify(value);
  }
  if (kind === 'string') return JSON.stringify(value);
  if (kind !== 'object') throw new Error('Result is not a JSON value');
  let then;
  try {
    then = value.then;
  } catch (_) {
    throw new Error('Result could not be inspected');
  }
  if (typeof then === 'function') throw new Error('Asynchronous results are not supported');
  if (seen.has(value)) throw new Error('Result contains a cycle');
  seen.add(value);
  try {
    if (Array.isArray(value)) {
      const items = [];
      for (let index = 0; index < value.length; index += 1) {
        if (!Object.prototype.hasOwnProperty.call(value, index)) {
          throw new Error('Result contains an array hole');
        }
        items.push(canonical(value[index], depth + 1, seen));
      }
      return '[' + items.join(',') + ']';
    }
    const proto = Object.getPrototypeOf(value);
    if (proto !== Object.prototype && proto !== null) {
      throw new Error('Result is not a plain JSON object');
    }
    if (Object.getOwnPropertySymbols(value).length > 0) {
      throw new Error('Result contains symbol keys');
    }
    const entries = [];
    for (const key of Object.keys(value).sort()) {
      entries.push(JSON.stringify(key) + ':' + canonical(value[key], depth + 1, seen));
    }
    return '{' + entries.join(',') + '}';
  } finally {
    seen.delete(value);
  }
};

test(config.caseName, () => {
  const root = __dirname;
  const modulePath = path.resolve(root, ...config.module.split('/'));
  if (modulePath !== root && !modulePath.startsWith(root + path.sep)) {
    throw new Error('The sample module path is outside the project');
  }
  let mod;
  try {
    mod = require(modulePath);
  } catch (_) {
    throw new Error('The sample module could not be loaded');
  }
  let exported;
  try {
    if (mod === null || (typeof mod !== 'object' && typeof mod !== 'function')) {
      throw new Error('missing export');
    }
    if (!Object.prototype.hasOwnProperty.call(mod, config.exportName)) {
      throw new Error('missing export');
    }
    exported = mod[config.exportName];
  } catch (_) {
    throw new Error('The sample export is unavailable');
  }
  if (typeof exported !== 'function') {
    throw new Error('The sample export is not a function');
  }
  let result;
  try {
    result = exported(...config.args);
  } catch (_) {
    throw new Error('The sample function threw an error');
  }
  let actual;
  try {
    actual = canonical(result, 0, new Set());
  } catch (_) {
    throw new Error('Result is not a supported JSON value');
  }
  let expected;
  try {
    expected = canonical(config.expected, 0, new Set());
  } catch (_) {
    throw new Error('Expected value is not a supported JSON value');
  }
  assert.ok(actual === expected, 'The sample result did not match the expected value');
});
"#;

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn sample(args: Value, expected: Value) -> Sample {
        Sample {
            module: "shipping.cjs".into(),
            export: "shipping".into(),
            args,
            expected,
        }
    }

    #[test]
    fn validates_only_sync_cjs_samples_with_json_array_arguments() {
        assert!(validate(&sample(json!([100]), json!(0))).is_ok());
        assert!(validate(&sample(json!(100), json!(0))).is_err());
        for module in [
            "",
            "../shipping.cjs",
            "/abs/shipping.cjs",
            "shipping.js",
            "test/shipping.test.cjs",
            "node_modules/a.cjs",
            ".env.cjs",
            "src\\shipping.cjs",
        ] {
            let mut value = sample(json!([1]), json!(1));
            value.module = module.into();
            assert!(validate(&value).is_err(), "module should fail: {module}");
        }
        for export in [
            "",
            "1bad",
            "bad name",
            "a-b",
            "__proto__",
            "constructor",
            "a\nb",
        ] {
            let mut value = sample(json!([1]), json!(1));
            value.export = export.into();
            assert!(validate(&value).is_err(), "export should fail: {export:?}");
        }
    }

    #[test]
    fn rejects_oversized_or_deep_json_data() {
        let mut nested = json!(null);
        for _ in 0..(MAX_SAMPLE_DEPTH + 2) {
            nested = json!([nested]);
        }
        assert!(validate(&sample(json!([100]), nested)).is_err());
        let large = "x".repeat(MAX_SAMPLE_JSON_BYTES);
        assert!(validate(&sample(json!([100]), json!(large))).is_err());
        let many = (0..=MAX_SAMPLE_ITEMS).collect::<Vec<_>>();
        assert!(validate(&sample(json!([many]), json!(0))).is_err());
    }

    #[test]
    fn harness_embeds_data_as_a_json_literal_and_has_no_eval() {
        let tricky = "\"; throw new Error('injected'); //\n\u{2028}";
        let harness = harness_source(&sample(json!([tricky]), json!({ "value": tricky }))).unwrap();
        assert!(harness.contains("const raw = \"{"));
        assert!(harness.contains("JSON.parse(raw)"));
        assert!(!harness.contains("eval("));
        assert!(!harness.contains("new Function"));
        assert!(!harness.contains('\u{2028}'));
        assert!(harness.contains("assert.ok(actual === expected"));
        assert!(harness.contains("Asynchronous results are not supported"));
    }

    #[test]
    fn temporary_names_are_unique_test_files() {
        let first = temporary_file_name();
        let second = temporary_file_name();
        assert_ne!(first, second);
        assert!(first.ends_with(".test.cjs"));
        assert!(validate(&Sample {
            module: "shipping.cjs".into(),
            export: "shipping".into(),
            args: json!([]),
            expected: json!(null),
        })
        .is_ok());
    }
}
