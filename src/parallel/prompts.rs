//! Bounded prompts and context formatting for parallel ordinary chat.
//!
//! Prompts contain only the supplied task text, profile instructions and
//! (for synthesis) worker results. They never include workspace paths, run
//! directories, CLI helpers or secrets.

use crate::registry::Profile;

/// Maximum characters of the user task included in any prompt.
pub(super) const MAX_TASK_CHARS: usize = 12_000;
/// Maximum characters of one planner subtask.
pub(super) const MAX_SUBTASK_CHARS: usize = 4_000;
/// Maximum characters of one worker result passed to the lead synthesizer.
pub(super) const MAX_OUTPUT_CHARS: usize = 8_000;
/// Maximum characters of profile instructions included in a prompt.
pub(super) const MAX_INSTRUCTIONS_CHARS: usize = 4_000;
/// Maximum characters of task text stored on an emitted event.
pub(super) const MAX_EVENT_TASK_CHARS: usize = 2_000;

/// One worker result formatted for the lead synthesis prompt.
pub(super) struct WorkerResult {
    /// Display name of the worker profile.
    pub(super) name: String,
    /// Stable worker profile id.
    pub(super) id: String,
    /// Subtask assigned to the worker.
    pub(super) subtask: String,
    /// Worker output text.
    pub(super) output: String,
}

/// Display name for events and prompts, falling back to the stable profile id.
pub(super) fn display_name(profile: &Profile) -> String {
    let name = profile.name.trim();
    if name.is_empty() {
        profile.id.clone()
    } else {
        name.to_string()
    }
}

/// Bound `text` to at most `max_chars` Unicode scalar values.
pub(super) fn bound(text: &str, max_chars: usize) -> String {
    if max_chars == 0 {
        return String::new();
    }
    if text.chars().count() <= max_chars {
        return text.to_string();
    }
    let marker = "\n...[truncated]";
    if max_chars <= marker.chars().count() {
        return text.chars().take(max_chars).collect();
    }
    let keep = max_chars - marker.chars().count();
    let mut bounded: String = text.chars().take(keep).collect();
    bounded.push_str(marker);
    bounded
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

/// Prompt for the lead planning call that must return structured JSON.
pub(super) fn planner_prompt(lead: &Profile, workers: &[Profile], task: &str) -> String {
    let mut prompt = String::new();
    prompt.push_str(&format!(
        "You are {} ({}), the lead agent planning a parallel team.\n\n",
        display_name(lead),
        lead.id
    ));
    prompt.push_str(&instructions_block(lead));
    prompt.push_str("Task and context supplied by the user:\n");
    prompt.push_str(&bound(task.trim(), MAX_TASK_CHARS));
    prompt.push_str("\n\nWorkers to assign (assign every worker exactly once):\n");
    for worker in workers {
        prompt.push_str(&format!(
            "- id: {} | name: {}\n",
            worker.id,
            display_name(worker)
        ));
    }
    prompt.push_str(
        "\nRules:\n\
- Read-only analysis only. Do not use tools, run commands, read files, or access the network.\n\
- Use only the supplied task and context. Do not invent facts or claim to inspect anything else.\n\
- Split the work into one specific, independent subtask per worker. Workers cannot talk to each other.\n\
- Return only one JSON object with this exact shape and no markdown:\n\
{\"assignments\":[{\"agent\":\"<worker id>\",\"task\":\"<specific subtask>\"}]}\n\
- Every worker id must appear exactly once and no other ids may appear.\n",
    );
    prompt
}

/// Prompt for one read-only worker analyzing its assigned subtask.
pub(super) fn worker_prompt(worker: &Profile, task: &str, subtask: &str) -> String {
    let mut prompt = String::new();
    prompt.push_str(&format!(
        "You are {} ({}), a worker agent in a parallel team.\n\n",
        display_name(worker),
        worker.id
    ));
    prompt.push_str(&instructions_block(worker));
    prompt.push_str("Original task and context:\n");
    prompt.push_str(&bound(task.trim(), MAX_TASK_CHARS));
    prompt.push_str("\n\nYour assigned subtask:\n");
    prompt.push_str(&bound(subtask.trim(), MAX_SUBTASK_CHARS));
    prompt.push_str(
        "\n\nRules:\n\
- Read-only analysis only. Do not use tools, run commands, read files, or access the network.\n\
- Use only the supplied task and context. If information is missing, state the limitation instead of guessing.\n\
- Work only on your assigned subtask. Do not message or wait for other agents.\n\
- Reply with a concise, self-contained analysis of your subtask. Do not expose secrets or credentials.\n",
    );
    prompt
}

/// Prompt for the lead synthesis call over all ordered worker results.
pub(super) fn synthesis_prompt(lead: &Profile, task: &str, results: &[WorkerResult]) -> String {
    let mut prompt = String::new();
    prompt.push_str(&format!(
        "You are {} ({}), the lead agent synthesizing a parallel team's work.\n\n",
        display_name(lead),
        lead.id
    ));
    prompt.push_str(&instructions_block(lead));
    prompt.push_str("Original task and context:\n");
    prompt.push_str(&bound(task.trim(), MAX_TASK_CHARS));
    prompt.push_str("\n\nWorker results:\n");
    for result in results {
        prompt.push_str(&format!(
            "### {} ({})\nSubtask: {}\nResult:\n{}\n\n",
            result.name,
            result.id,
            bound(result.subtask.trim(), MAX_SUBTASK_CHARS),
            bound(result.output.trim(), MAX_OUTPUT_CHARS)
        ));
    }
    prompt.push_str(
        "Rules:\n\
- Read-only synthesis only. Do not use tools, run commands, read files, or access the network.\n\
- Use only the supplied task, context, subtasks and worker results. Do not invent findings.\n\
- Produce one final answer for the user in their language, resolving or noting disagreements and gaps.\n\
- Do not expose secrets or credentials or describe internal orchestration details.\n",
    );
    prompt
}
