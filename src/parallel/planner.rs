//! Lead planner JSON parsing and strict per-worker coverage validation.
//!
//! The planner must return a JSON object with one assignment per configured
//! worker. Prose, code fences and surrounding commentary are tolerated while
//! locating the JSON object, but a missing, duplicate or unknown worker is a
//! hard error: the orchestrator never invents a decomposition on its own.

use std::collections::{HashMap, HashSet};

use anyhow::{anyhow, bail, Result};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::delivery::targets::VerificationSpec;
use crate::registry::Profile;

use super::prompts::{bound, MAX_SUBTASK_CHARS};

/// One validated planner assignment, ordered like the configured workers.
///
/// The assignment is also the public plan-review JSON shape: `agent_id`,
/// `task` and an optional `acceptance` completion criterion.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub(crate) struct Assignment {
    /// Stable worker profile id.
    pub(crate) agent_id: String,
    /// Bounded, non-empty subtask text.
    pub(crate) task: String,
    /// Optional completion criteria supplied by the lead or edited by the user.
    #[serde(default)]
    pub(crate) acceptance: Option<String>,
}

/// Parse and validate the lead planner response for `workers`.
pub(super) fn parse_plan(raw: &str, workers: &[Profile]) -> Result<Vec<Assignment>> {
    let value = parse_json_object(raw)?;
    parse_assignments(&value, workers)
}

/// Parse a planner response that also carries a top-level verification plan.
///
/// The verification object is parsed from the same model request as the
/// assignments so the suggested targets, regression case and worker ownership
/// stay bound to one plan revision. Syntax validation against the project
/// layout happens later with the stored suite.
pub(super) fn parse_plan_with_verification(
    raw: &str,
    workers: &[Profile],
    mode: &str,
) -> Result<(Vec<Assignment>, VerificationSpec)> {
    let value = parse_json_object(raw)?;
    let assignments = parse_assignments(&value, workers)?;
    let verification = value
        .as_object()
        .and_then(|object| object.get("verification"))
        .filter(|verification| !verification.is_null())
        .ok_or_else(|| {
            anyhow!("Lead planner JSON must contain a 'verification' object when a verification mode is requested")
        })?;
    let mut normalized = verification.clone();
    if let Some(object) = normalized.as_object_mut() {
        // Optional fields may be omitted by the model.
        object
            .entry("reason")
            .or_insert_with(|| Value::String(String::new()));
        if mode == "targeted" {
            object.entry("regression").or_insert(Value::Null);
        }
    }
    let spec: VerificationSpec = serde_json::from_value(normalized)
        .map_err(|error| anyhow!("Lead planner 'verification' object is invalid: {error}"))?;
    match mode {
        "regression" => {
            if spec.regression.is_none() {
                bail!("Lead planner 'verification' must include a regression object for regression mode");
            }
        }
        "targeted" => {
            if spec.regression.is_some() {
                bail!("Lead planner 'verification.regression' is only allowed in regression mode");
            }
        }
        _ => bail!("Unsupported verification mode '{mode}'"),
    }
    Ok((assignments, spec))
}

/// Validate the `assignments` array of one parsed planner JSON object.
fn parse_assignments(value: &Value, workers: &[Profile]) -> Result<Vec<Assignment>> {
    let assignments = value
        .as_object()
        .and_then(|object| object.get("assignments"))
        .and_then(Value::as_array)
        .ok_or_else(|| anyhow!("Lead planner JSON must contain an 'assignments' array"))?;
    let expected: HashSet<&str> = workers.iter().map(|worker| worker.id.as_str()).collect();
    let mut tasks: HashMap<String, (String, Option<String>)> =
        HashMap::with_capacity(workers.len());

    for item in assignments {
        let object = item
            .as_object()
            .ok_or_else(|| anyhow!("Each planner assignment must be a JSON object"))?;
        let agent = object
            .get("agent")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|id| !id.is_empty())
            .ok_or_else(|| anyhow!("Each planner assignment requires a non-empty 'agent' id"))?;
        let task = object
            .get("task")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|task| !task.is_empty())
            .ok_or_else(|| anyhow!("Each planner assignment requires a non-empty 'task'"))?;
        let acceptance = parse_acceptance(object.get("acceptance"))?;
        if !expected.contains(agent) {
            bail!("Lead planner assigned unknown worker '{agent}'");
        }
        let bounded = bound(task, MAX_SUBTASK_CHARS);
        if tasks
            .insert(agent.to_string(), (bounded, acceptance))
            .is_some()
        {
            bail!("Lead planner assigned worker '{agent}' more than once");
        }
    }

    if tasks.len() != expected.len() {
        let missing = workers
            .iter()
            .find(|worker| !tasks.contains_key(&worker.id))
            .map(|worker| worker.id.as_str())
            .unwrap_or("unknown");
        bail!("Lead planner did not assign every worker (missing '{missing}')");
    }

    let mut ordered = Vec::with_capacity(workers.len());
    for worker in workers {
        let (task, acceptance) = tasks
            .remove(&worker.id)
            .ok_or_else(|| anyhow!("Lead planner missed worker '{}'", worker.id))?;
        ordered.push(Assignment {
            agent_id: worker.id.clone(),
            task,
            acceptance,
        });
    }
    Ok(ordered)
}

/// Parse the optional planner `acceptance` field.
///
/// Missing, null and blank strings mean the lead did not identify completion
/// criteria. A non-string value is rejected instead of being coerced.
fn parse_acceptance(value: Option<&Value>) -> Result<Option<String>> {
    match value {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(text)) => {
            let trimmed = text.trim();
            if trimmed.is_empty() {
                Ok(None)
            } else {
                Ok(Some(bound(trimmed, MAX_SUBTASK_CHARS)))
            }
        }
        Some(_) => bail!("Planner assignment 'acceptance' must be a string"),
    }
}

/// Validate and normalize assignments edited by a user or restored from a plan.
///
/// The worker order and membership are fixed by the stored team. Only `task`
/// and `acceptance` may change. Empty tasks are rejected, overlong text is
/// rejected instead of silently truncated and blank acceptance becomes `None`.
pub(crate) fn validate_assignments(
    assignments: &[Assignment],
    workers: &[Profile],
) -> std::result::Result<Vec<Assignment>, String> {
    if assignments.len() != workers.len() {
        return Err(format!(
            "Assignments must contain exactly {} saved team member(s)",
            workers.len()
        ));
    }
    let mut normalized = Vec::with_capacity(assignments.len());
    for (assignment, worker) in assignments.iter().zip(workers.iter()) {
        if assignment.agent_id != worker.id {
            return Err(format!(
                "Assignments must keep the saved team order; expected '{}'",
                worker.id
            ));
        }
        let task = assignment.task.trim();
        if task.is_empty() {
            return Err(format!(
                "Assignment task for '{}' must not be empty",
                worker.id
            ));
        }
        if task.chars().count() > MAX_SUBTASK_CHARS {
            return Err(format!(
                "Assignment task for '{}' exceeds {MAX_SUBTASK_CHARS} characters",
                worker.id
            ));
        }
        let acceptance = match assignment.acceptance.as_deref().map(str::trim) {
            Some(text) if !text.is_empty() => {
                if text.chars().count() > MAX_SUBTASK_CHARS {
                    return Err(format!(
                        "Acceptance criteria for '{}' exceeds {MAX_SUBTASK_CHARS} characters",
                        worker.id
                    ));
                }
                Some(text.to_string())
            }
            _ => None,
        };
        normalized.push(Assignment {
            agent_id: worker.id.clone(),
            task: task.to_string(),
            acceptance,
        });
    }
    Ok(normalized)
}

/// Locate the first JSON object in `raw`, tolerating markdown fences and
/// surrounding prose.
fn parse_json_object(raw: &str) -> Result<Value> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        bail!("Lead planner returned an empty response");
    }
    let mut candidates = vec![trimmed.to_string()];
    candidates.extend(fenced_blocks(trimmed));
    if let (Some(start), Some(end)) = (trimmed.find('{'), trimmed.rfind('}')) {
        if start < end {
            candidates.push(trimmed[start..=end].to_string());
        }
    }
    for candidate in candidates {
        if let Ok(value) = serde_json::from_str::<Value>(candidate.trim()) {
            if value.is_object() {
                return Ok(value);
            }
        }
    }
    bail!("Lead planner did not return a valid JSON object")
}

/// Extract the contents of triple-backtick fenced blocks, ignoring the fence
/// language tag and unclosed fences.
fn fenced_blocks(text: &str) -> Vec<String> {
    let mut blocks = Vec::new();
    let mut current: Option<Vec<&str>> = None;
    for line in text.lines() {
        if line.trim_start().starts_with("```") {
            if let Some(lines) = current.take() {
                blocks.push(lines.join("\n"));
            } else {
                current = Some(Vec::new());
            }
        } else if let Some(lines) = current.as_mut() {
            lines.push(line);
        }
    }
    blocks
}

#[cfg(test)]
mod tests {
    use super::*;

    fn worker(id: &str) -> Profile {
        Profile {
            id: id.into(),
            name: id.into(),
            engine: "claude".into(),
            model: String::new(),
            instructions: String::new(),
            enabled: true,
            connection_id: String::new(),
            allow_edits: true,
        }
    }

    #[test]
    fn parse_plan_reads_optional_acceptance_and_keeps_old_format() {
        let workers = vec![worker("w1"), worker("w2")];
        let old =
            r#"{"assignments":[{"agent":"w1","task":"Edit a"},{"agent":"w2","task":"Edit b"}]}"#;
        let plan = parse_plan(old, &workers).unwrap();
        assert_eq!(plan.len(), 2);
        assert_eq!(plan[0].acceptance, None);
        assert_eq!(plan[1].acceptance, None);

        let with_acceptance = r#"{"assignments":[
            {"agent":"w1","task":"Edit a","acceptance":"  Tests pass  "},
            {"agent":"w2","task":"Edit b","acceptance":"   "}
        ]}"#;
        let plan = parse_plan(with_acceptance, &workers).unwrap();
        assert_eq!(plan[0].acceptance.as_deref(), Some("Tests pass"));
        assert_eq!(plan[1].acceptance, None);

        let invalid = r#"{"assignments":[
            {"agent":"w1","task":"Edit a","acceptance":7},
            {"agent":"w2","task":"Edit b"}
        ]}"#;
        assert!(parse_plan(invalid, &workers).is_err());
    }

    #[test]
    fn parse_plan_with_verification_reads_top_level_spec_and_enforces_mode() {
        let workers = vec![worker("w1"), worker("w2")];
        let targeted = r#"{"assignments":[{"agent":"w1","task":"Fix fee"},{"agent":"w2","task":"Add test"}],
            "verification":{"scope":"targeted","targets":["shipping.test.js"],"regression":null,"reason":"covers fee"}}"#;
        let (assignments, spec) =
            parse_plan_with_verification(targeted, &workers, "targeted").unwrap();
        assert_eq!(assignments.len(), 2);
        assert_eq!(spec.scope, "targeted");
        assert_eq!(spec.targets, vec!["shipping.test.js".to_string()]);
        assert!(spec.regression.is_none());

        let regression = r#"{"assignments":[{"agent":"w1","task":"Fix fee"},{"agent":"w2","task":"Add test"}],
            "verification":{"scope":"targeted","targets":["shipping.test.js","fee.test.js"],"regression":{"case_id":"fee-100","worker_id":"w2","expected":"fee(100) is 0","path":"fee.test.js","name":"fee at 100 is free","new_file":true},"reason":"reproduces bug"}}"#;
        let (_, spec) = parse_plan_with_verification(regression, &workers, "regression").unwrap();
        let case = spec.regression.expect("regression spec");
        assert_eq!(case.worker_id, "w2");
        assert!(case.new_file);
        assert!(parse_plan_with_verification(regression, &workers, "targeted").is_err());

        let missing =
            r#"{"assignments":[{"agent":"w1","task":"Fix fee"},{"agent":"w2","task":"Add test"}]}"#;
        assert!(parse_plan_with_verification(missing, &workers, "targeted").is_err());
    }

    #[test]
    fn validate_assignments_keeps_team_order_and_rejects_invalid_edits() {
        let workers = vec![worker("w1"), worker("w2")];
        let assignments = vec![
            Assignment {
                agent_id: "w1".into(),
                task: "  Edit a  ".into(),
                acceptance: Some("  Added test  ".into()),
            },
            Assignment {
                agent_id: "w2".into(),
                task: "Edit b".into(),
                acceptance: Some("   ".into()),
            },
        ];
        let normalized = validate_assignments(&assignments, &workers).unwrap();
        assert_eq!(normalized[0].task, "Edit a");
        assert_eq!(normalized[0].acceptance.as_deref(), Some("Added test"));
        assert_eq!(normalized[1].acceptance, None);

        let swapped = vec![
            Assignment {
                agent_id: "w2".into(),
                task: "Edit a".into(),
                acceptance: None,
            },
            Assignment {
                agent_id: "w1".into(),
                task: "Edit b".into(),
                acceptance: None,
            },
        ];
        assert!(validate_assignments(&swapped, &workers).is_err());

        let mut empty = normalized.clone();
        empty[0].task = "   ".into();
        assert!(validate_assignments(&empty, &workers).is_err());

        let mut too_long = normalized.clone();
        too_long[0].task = "x".repeat(MAX_SUBTASK_CHARS + 1);
        assert!(validate_assignments(&too_long, &workers).is_err());

        assert!(validate_assignments(&normalized[..1], &workers).is_err());
    }
}
