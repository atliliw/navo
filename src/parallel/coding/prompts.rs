//! Bounded prompts and trace-summary helpers for parallel coding.
//!
//! Prompts include only the user task, profile instructions, approved file
//! content, worker assignments and merge state. They never include candidate
//! or worktree filesystem paths. Trace summaries are constructed here so raw
//! model patch output and source code never reach persisted events.

use anyhow::{bail, Result};

use crate::delivery::api_patch::{self, ApprovedFile};
use crate::registry::Profile;

use super::super::planner::Assignment;
use super::super::prompts::{
    bound, display_name, MAX_INSTRUCTIONS_CHARS, MAX_SUBTASK_CHARS, MAX_TASK_CHARS,
};

/// Maximum characters kept in a persisted trace summary for coding calls.
pub(super) const MAX_TRACE_SUMMARY_CHARS: usize = 600;
/// Maximum characters accepted in the final plain-text synthesis summary.
pub(super) const MAX_SUMMARY_CHARS: usize = 4_000;

/// Stable logical worktree label for one configured worker position.
pub(super) fn worktree_label(index: usize, worker: &Profile) -> String {
    let sanitized: String = worker
        .id
        .chars()
        .map(|ch| {
            if ch.is_ascii_alphanumeric() || ch == '-' || ch == '_' {
                ch
            } else {
                '-'
            }
        })
        .take(60)
        .collect();
    let sanitized = if sanitized.is_empty() {
        "worker".to_string()
    } else {
        sanitized
    };
    format!("worktree-{}-{}", index + 1, sanitized)
}

/// Worker event task text that always carries the worktree label first.
pub(super) fn worker_event_task(label: &str, subtask: &str) -> String {
    format!("{label}: {}", bound(subtask.trim(), MAX_SUBTASK_CHARS))
}

/// Merge event task text identifying the file and contributing worker.
pub(super) fn merge_task(path: &str, worker: &Profile, label: &str) -> String {
    format!("merge {path} from worker {} ({label})", worker.id)
}

/// Conflict event task text identifying the file and contributing worker.
pub(super) fn conflict_task(path: &str, worker: &Profile, label: &str) -> String {
    format!(
        "resolve conflict in {path} from worker {} ({label})",
        worker.id
    )
}

/// Profile instructions block, or an empty string when none are configured.
fn instructions_block(profile: &Profile) -> String {
    let instructions = bound(profile.instructions.trim(), MAX_INSTRUCTIONS_CHARS);
    if instructions.is_empty() {
        String::new()
    } else {
        format!("Your profile instructions:\n{instructions}\n\n")
    }
}

/// Planning prompt giving the lead the exact approved file contents so it can
/// split real work across every worker.
pub(super) fn planner_prompt(
    lead: &Profile,
    workers: &[Profile],
    task: &str,
    files: &[ApprovedFile],
) -> String {
    let mut prompt = String::new();
    prompt.push_str(&format!(
        "You are {} ({}), the lead agent planning a parallel coding team.\n\n",
        display_name(lead),
        lead.id
    ));
    prompt.push_str(&instructions_block(lead));
    prompt.push_str("Task supplied by the user:\n");
    prompt.push_str(&bound(task.trim(), MAX_TASK_CHARS));
    prompt.push_str("\n\nApproved files (exact current content):\n");
    for file in files {
        prompt.push_str(&format!(
            "\n### File: {}\nSHA-256: {}\n<<<CONTENT\n{}\nCONTENT>>>\n",
            file.path, file.sha256, file.content
        ));
    }
    prompt.push_str("\nWorkers to assign (assign every worker exactly once):\n");
    for (index, worker) in workers.iter().enumerate() {
        prompt.push_str(&format!(
            "- id: {} | name: {} | {}\n",
            worker.id,
            display_name(worker),
            worktree_label(index, worker)
        ));
    }
    prompt.push_str(
        "\nRules:\n\
- Planning only. Do not edit files or return patches in this step.\n\
- Use only the supplied task and approved files. Do not invent files or features.\n\
- Split the approved files into independent subtasks, one per worker. Each subtask \
must name the file(s) the worker owns and the concrete change, and avoid assigning \
the same lines to different workers when possible.\n\
- Do not paste whole file contents or raw code into task descriptions.\n\
- Every worker gets its own private worktree and returns a structured JSON patch.\n\
- Return only one JSON object with this exact shape and no markdown:\n\
{\"assignments\":[{\"agent\":\"<worker id>\",\"task\":\"<specific subtask naming files>\"}]}\n\
- Every worker id must appear exactly once and no other ids may appear.\n",
    );
    prompt
}

/// Worker prompt with the approved file contents and strict patch format.
pub(super) fn worker_prompt(
    worker: &Profile,
    task: &str,
    subtask: &str,
    label: &str,
    files: &[ApprovedFile],
) -> String {
    let mut instructions = String::new();
    instructions.push_str(&format!(
        "You are {} ({}), a worker agent in a parallel coding team.\n\n",
        display_name(worker),
        worker.id
    ));
    instructions.push_str(&instructions_block(worker));
    instructions.push_str(&format!("Your private worktree label: {label}\n\n"));
    instructions.push_str("Original task:\n");
    instructions.push_str(&bound(task.trim(), MAX_TASK_CHARS));
    instructions.push_str("\n\nYour assigned subtask:\n");
    instructions.push_str(&bound(subtask.trim(), MAX_SUBTASK_CHARS));
    instructions.push_str(
        "\n\nWorker rules:\n\
- Work only on your assigned subtask and only inside your private worktree label above.\n\
- Do not inspect other workers' worktrees, message other agents, or run commands.\n\
- You have no shell, terminal or file tools; return a structured JSON patch below.\n\
- Keep edits minimal and limited to the approved files. Do not include secrets or credentials.\n\n",
    );
    api_patch::prompt(&instructions, files)
}

/// Lead prompt for resolving one real three-way conflict through a JSON patch.
#[allow(clippy::too_many_arguments)]
pub(super) fn conflict_prompt(
    lead: &Profile,
    task: &str,
    workers: &[Profile],
    assignments: &[Assignment],
    labels: &[String],
    file: &ApprovedFile,
    ours: &str,
    theirs: &str,
    conflicting_worker: &Profile,
    conflicting_label: &str,
) -> String {
    let mut prompt = String::new();
    prompt.push_str(&format!(
        "You are {} ({}), the lead agent resolving a merge conflict in a parallel coding team.\n\n",
        display_name(lead),
        lead.id
    ));
    prompt.push_str(&instructions_block(lead));
    prompt.push_str("Original task:\n");
    prompt.push_str(&bound(task.trim(), MAX_TASK_CHARS));
    prompt.push_str("\n\nWorker assignments:\n");
    for (index, (worker, assignment)) in workers.iter().zip(assignments.iter()).enumerate() {
        let label = labels.get(index).map(String::as_str).unwrap_or("worktree");
        prompt.push_str(&format!(
            "- id: {} | name: {} | worktree: {label} | task: {}\n",
            worker.id,
            display_name(worker),
            bound(assignment.task.trim(), MAX_SUBTASK_CHARS)
        ));
    }
    prompt.push_str(&format!(
        "\nConflict file: {} (SHA-256: {})\nConflicting worker: {} ({conflicting_label})\n",
        file.path, file.sha256, conflicting_worker.id
    ));
    prompt.push_str("\nBASE (original approved content):\n<<<BASE\n");
    prompt.push_str(&file.content);
    prompt.push_str("\nBASE>>>\n\nOURS (current merged content before this worker):\n<<<OURS\n");
    prompt.push_str(ours);
    prompt
        .push_str("\nOURS>>>\n\nTHEIRS (content produced by the conflicting worker):\n<<<THEIRS\n");
    prompt.push_str(theirs);
    prompt.push_str("\nTHEIRS>>>\n");
    let quoted_path =
        serde_json::to_string(&file.path).unwrap_or_else(|_| "\"approved file\"".to_string());
    prompt.push_str(&format!(
        "\n## Patch instructions\n\
Return only one JSON object with this exact shape and no markdown or commentary:\n\
{{\"summary\":\"short plain-text summary\",\"edits\":[{{\"path\":{quoted_path},\
\"before\":\"exact unique substring from OURS\",\"after\":\"replacement text\"}}]}}\n\
Rules:\n\
- Only the conflict file path above may be edited.\n\
- Each `before` value must match the current OURS content exactly once; edits apply in order.\n\
- The resolved content must integrate both OURS and THEIRS changes.\n\
- Do not include Git conflict markers (<<<<<<<, =======, >>>>>>>) in the result.\n\
- Do not leave BASE, OURS or THEIRS unchanged; produce a real merged result.\n\
- Return the structured JSON patch only, without fences or prose.\n\
- Do not expose secrets or credentials.\n"
    ));
    prompt
}

/// Lead prompt for the final plain-text change summary.
#[allow(clippy::too_many_arguments)]
pub(super) fn synthesis_prompt(
    lead: &Profile,
    task: &str,
    workers: &[Profile],
    assignments: &[Assignment],
    labels: &[String],
    worker_changes: &[Vec<String>],
    final_changed: &[String],
    conflicts_resolved: &[String],
) -> String {
    let mut prompt = String::new();
    prompt.push_str(&format!(
        "You are {} ({}), the lead agent summarizing a parallel coding team's work.\n\n",
        display_name(lead),
        lead.id
    ));
    prompt.push_str(&instructions_block(lead));
    prompt.push_str("Original task:\n");
    prompt.push_str(&bound(task.trim(), MAX_TASK_CHARS));
    prompt.push_str("\n\nWorker assignments and outcomes:\n");
    for (index, (worker, assignment)) in workers.iter().zip(assignments.iter()).enumerate() {
        let label = labels.get(index).map(String::as_str).unwrap_or("worktree");
        let changed = worker_changes
            .get(index)
            .map(|paths| paths.join(", "))
            .unwrap_or_default();
        prompt.push_str(&format!(
            "- id: {} | name: {} | worktree: {label}\n  task: {}\n  changed files: {changed}\n",
            worker.id,
            display_name(worker),
            bound(assignment.task.trim(), MAX_SUBTASK_CHARS)
        ));
    }
    prompt.push_str("\nFinal changed files:\n");
    for path in final_changed {
        prompt.push_str(&format!("- {path}\n"));
    }
    if final_changed.is_empty() {
        prompt.push_str("- (none)\n");
    }
    prompt.push_str("\nConflicts resolved:\n");
    if conflicts_resolved.is_empty() {
        prompt.push_str("- (none)\n");
    } else {
        for item in conflicts_resolved {
            prompt.push_str(&format!(
                "- {}\n",
                bound(item.trim(), MAX_TRACE_SUMMARY_CHARS)
            ));
        }
    }
    prompt.push_str(
        "\nRules:\n\
- Write one concise plain-text summary in the user's language for the user.\n\
- Describe what changed and why at a high level; mention approved file paths only.\n\
- Do not include raw code, diffs, file contents, JSON patches or markdown code fences.\n\
- Do not mention internal worktrees, worktree labels, tooling or orchestration details.\n\
- Do not expose secrets or credentials.\n\
- Return only the summary text with no preamble.\n",
    );
    prompt
}

/// Validate the final synthesis response as a concise plain-text summary.
pub(super) fn validate_summary(raw: &str) -> Result<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        bail!("Parallel coding synthesis returned an empty summary");
    }
    if trimmed.chars().count() > MAX_SUMMARY_CHARS {
        bail!("Parallel coding synthesis summary exceeds {MAX_SUMMARY_CHARS} characters");
    }
    for marker in ["<<<<<<<", "=======", ">>>>>>>", "|||||||"] {
        if trimmed.contains(marker) {
            bail!("Parallel coding synthesis summary contains conflict markers");
        }
    }
    if trimmed.contains("```") {
        bail!("Parallel coding synthesis summary must be plain text without code fences");
    }
    for line in trimmed.lines() {
        let line = line.trim_start();
        if line.starts_with("diff --git ")
            || line.starts_with("+++ ")
            || line.starts_with("--- ")
            || line.starts_with("@@ ")
        {
            bail!("Parallel coding synthesis summary must not contain raw diffs");
        }
    }
    Ok(trimmed.to_string())
}

/// Safe trace summary for one worker call: file paths only, never patch code.
pub(super) fn worker_trace_summary(worker_id: &str, changed: &[String]) -> String {
    let mut text = format!(
        "Worker {worker_id} prepared patches for {} file(s)",
        changed.len()
    );
    if !changed.is_empty() {
        text.push_str(": ");
        text.push_str(&changed.join(", "));
    }
    bound(&text, MAX_TRACE_SUMMARY_CHARS)
}

/// Safe trace summary for a conflict resolution call: file path only.
pub(super) fn conflict_trace_summary(path: &str) -> String {
    bound(
        &format!("Resolved merge conflict in {path}"),
        MAX_TRACE_SUMMARY_CHARS,
    )
}

/// Safe trace summary for the planning call.
pub(super) fn plan_trace_summary(assignments: usize) -> String {
    format!("Planned {assignments} worker assignment(s)")
}
