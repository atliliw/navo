//! Lead planner JSON parsing and strict per-worker coverage validation.
//!
//! The planner must return a JSON object with one assignment per configured
//! worker. Prose, code fences and surrounding commentary are tolerated while
//! locating the JSON object, but a missing, duplicate or unknown worker is a
//! hard error: the orchestrator never invents a decomposition on its own.

use std::collections::{HashMap, HashSet};

use anyhow::{anyhow, bail, Result};
use serde_json::Value;

use crate::registry::Profile;

use super::prompts::{bound, MAX_SUBTASK_CHARS};

/// One validated planner assignment, ordered like the configured workers.
pub(super) struct Assignment {
    /// Stable worker profile id.
    pub(super) agent_id: String,
    /// Bounded, non-empty subtask text.
    pub(super) task: String,
}

/// Parse and validate the lead planner response for `workers`.
pub(super) fn parse_plan(raw: &str, workers: &[Profile]) -> Result<Vec<Assignment>> {
    let value = parse_json_object(raw)?;
    let assignments = value
        .as_object()
        .and_then(|object| object.get("assignments"))
        .and_then(Value::as_array)
        .ok_or_else(|| anyhow!("Lead planner JSON must contain an 'assignments' array"))?;
    let expected: HashSet<&str> = workers.iter().map(|worker| worker.id.as_str()).collect();
    let mut tasks: HashMap<String, String> = HashMap::with_capacity(workers.len());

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
        if !expected.contains(agent) {
            bail!("Lead planner assigned unknown worker '{agent}'");
        }
        let bounded = bound(task, MAX_SUBTASK_CHARS);
        if tasks.insert(agent.to_string(), bounded).is_some() {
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
        let task = tasks
            .remove(&worker.id)
            .ok_or_else(|| anyhow!("Lead planner missed worker '{}'", worker.id))?;
        ordered.push(Assignment {
            agent_id: worker.id.clone(),
            task,
        });
    }
    Ok(ordered)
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
