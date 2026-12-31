//! Focused unit tests for parallel coding helpers.

use std::collections::HashMap;
use std::fs;

use crate::config::HubConfig;
use crate::delivery::api_patch::{self, ApprovedFile};
use crate::registry::Profile;

use super::super::planner::{self, Assignment};
use super::{
    classify_retryable_edit_failure, final_patch_answer, is_retryable_plan_parse_failure,
    merge_project, project_union_bases, prompts, take_turn, validate_coding_inputs,
    RetryableEditFailure, WorkerDone, PHASE_CONFLICT, PHASE_MERGE,
};

fn cli_profile(id: &str, allow_edits: bool) -> Profile {
    Profile {
        id: id.into(),
        name: format!("Name {id}"),
        engine: "claude".into(),
        model: "test-model".into(),
        instructions: format!("Instructions for {id}"),
        enabled: true,
        connection_id: String::new(),
        allow_edits,
    }
}

fn api_profile(id: &str, allow_edits: bool) -> Profile {
    Profile {
        id: id.into(),
        name: format!("Name {id}"),
        engine: "api".into(),
        model: "test-model".into(),
        instructions: format!("Instructions for {id}"),
        enabled: true,
        connection_id: "conn-1".into(),
        allow_edits,
    }
}

fn temp_project() -> (tempfile::TempDir, Vec<ApprovedFile>) {
    let dir = tempfile::tempdir().unwrap();
    fs::create_dir_all(dir.path().join("src")).unwrap();
    fs::write(
        dir.path().join("src").join("a.js"),
        "export const alpha = 1;\n",
    )
    .unwrap();
    fs::write(
        dir.path().join("src").join("b.js"),
        "export const beta = 1;\n",
    )
    .unwrap();
    let files = api_patch::approve(dir.path(), &["src/a.js".into(), "src/b.js".into()]).unwrap();
    (dir, files)
}

/// Return the first line rendered after `marker` in a prompt.
fn example_after<'a>(prompt: &'a str, marker: &str) -> &'a str {
    let start = prompt
        .find(marker)
        .expect("marker should be present in prompt")
        + marker.len();
    prompt[start..]
        .lines()
        .next()
        .expect("marker should be followed by an example line")
        .trim()
}

#[test]
fn validates_edit_permissions_approved_files_and_candidate_match() {
    let (dir, files) = temp_project();
    let hub = HubConfig::new(dir.path());
    let lead = cli_profile("lead", true);
    let workers = vec![cli_profile("w1", true), cli_profile("w2", true)];

    assert!(validate_coding_inputs(&hub, "Update alpha and beta", &lead, &workers, &files).is_ok());

    // CLI profiles never set allow_edits, so false must be accepted.
    let read_only_cli_lead = cli_profile("lead", false);
    assert!(validate_coding_inputs(
        &hub,
        "Update alpha and beta",
        &read_only_cli_lead,
        &workers,
        &files,
    )
    .is_ok());

    let mut read_only_cli_workers = workers.clone();
    read_only_cli_workers[1].allow_edits = false;
    assert!(validate_coding_inputs(
        &hub,
        "Update alpha and beta",
        &lead,
        &read_only_cli_workers,
        &files,
    )
    .is_ok());

    // A mixed team with a false-flag CLI lead and a writable API worker is valid.
    let mixed_hub = {
        let mut config = HubConfig::new(dir.path());
        config
            .api_profiles
            .insert("api-worker".into(), api_profile("api-worker", true));
        config
    };
    let mixed_workers = vec![cli_profile("w1", false), api_profile("api-worker", true)];
    assert!(validate_coding_inputs(
        &mixed_hub,
        "Update alpha and beta",
        &cli_profile("lead", false),
        &mixed_workers,
        &files,
    )
    .is_ok());

    let api_hub = {
        let mut config = HubConfig::new(dir.path());
        for profile in [api_profile("lead", false), api_profile("w2", false)] {
            config.api_profiles.insert(profile.id.clone(), profile);
        }
        config
    };
    let read_only_api_lead = api_profile("lead", false);
    let err = validate_coding_inputs(
        &api_hub,
        "Update alpha and beta",
        &read_only_api_lead,
        &workers,
        &files,
    )
    .unwrap_err()
    .to_string();
    assert!(err.contains("allow edits"), "{err}");

    let mut read_only_api_workers = workers.clone();
    read_only_api_workers[1] = api_profile("w2", false);
    let err = validate_coding_inputs(
        &api_hub,
        "Update alpha and beta",
        &lead,
        &read_only_api_workers,
        &files,
    )
    .unwrap_err()
    .to_string();
    assert!(err.contains("allow edits"), "{err}");

    let err = validate_coding_inputs(&hub, "Update alpha and beta", &lead, &workers, &[])
        .unwrap_err()
        .to_string();
    assert!(err.contains("approved file"), "{err}");

    let mut duplicated = files.clone();
    duplicated.push(files[0].clone());
    let err = validate_coding_inputs(&hub, "Update alpha and beta", &lead, &workers, &duplicated)
        .unwrap_err()
        .to_string();
    assert!(err.to_lowercase().contains("duplicate"), "{err}");

    let mut stale = files.clone();
    stale[0].sha256 = "0".repeat(64);
    let err = validate_coding_inputs(&hub, "Update alpha and beta", &lead, &workers, &stale)
        .unwrap_err()
        .to_string();
    assert!(err.contains("does not match"), "{err}");

    fs::write(
        dir.path().join("src").join("a.js"),
        "export const alpha = 9;\n",
    )
    .unwrap();
    let err = validate_coding_inputs(&hub, "Update alpha and beta", &lead, &workers, &files)
        .unwrap_err()
        .to_string();
    assert!(err.contains("does not match"), "{err}");
}

#[test]
fn labels_prompts_and_tasks_include_worktree_content_and_merge_context() {
    let (dir, files) = temp_project();
    let hub = HubConfig::new(dir.path());
    let lead = cli_profile("lead", true);
    let w1 = cli_profile("w1", true);
    let w2 = cli_profile("w2", true);
    let workers = vec![w1.clone(), w2.clone()];

    assert!(validate_coding_inputs(&hub, "Raise both values", &lead, &workers, &files).is_ok());
    let labels = vec![
        prompts::worktree_label(0, &w1),
        prompts::worktree_label(1, &w2),
    ];
    assert_ne!(labels[0], labels[1]);
    assert!(labels[0].starts_with("worktree-1-"));
    assert!(labels[0].contains("w1"));
    let event_task = prompts::worker_event_task(&labels[0], "Update alpha in src/a.js");
    assert!(event_task.contains(labels[0].as_str()));
    assert!(event_task.contains("Update alpha"));
    assert!(PHASE_MERGE.contains("merge"));
    assert!(PHASE_CONFLICT.contains("conflict"));

    let plan_prompt = prompts::planner_prompt(&lead, &workers, "Raise both values", &files);
    assert!(plan_prompt.contains("export const alpha = 1;"));
    assert!(plan_prompt.contains("export const beta = 1;"));
    assert!(plan_prompt.contains(labels[0].as_str()));
    assert!(plan_prompt.contains(labels[1].as_str()));
    assert!(plan_prompt.contains("\"assignments\""));

    let worker_prompt = prompts::worker_prompt(
        &w1,
        "Raise both values",
        "Update alpha in src/a.js",
        &labels[0],
        &files,
    );
    assert!(worker_prompt.contains("export const alpha = 1;"));
    assert!(worker_prompt.contains(labels[0].as_str()));
    assert!(worker_prompt.contains("Update alpha in src/a.js"));
    assert!(worker_prompt.contains("\"before\""));
    assert!(!worker_prompt.contains(labels[1].as_str()));

    let assignments = vec![
        Assignment {
            agent_id: "w1".into(),
            task: "Update alpha in src/a.js".into(),
            acceptance: None,
        },
        Assignment {
            agent_id: "w2".into(),
            task: "Update beta in src/b.js".into(),
            acceptance: None,
        },
    ];
    let ours = "export const alpha = 2;\n";
    let theirs = "export const alpha = 1;\nexport const extra = 3;\n";
    let conflict_prompt = prompts::conflict_prompt(
        &lead,
        "Raise both values",
        &workers,
        &assignments,
        &labels,
        &files[0],
        ours,
        theirs,
        &w1,
        &labels[0],
    );
    assert!(!conflict_prompt.contains("### File:"));
    assert!(conflict_prompt.contains("src/a.js"));
    assert!(conflict_prompt.contains("export const alpha = 1;"));
    assert!(conflict_prompt.contains(ours));
    assert!(conflict_prompt.contains(theirs));
    assert!(conflict_prompt.contains("Update beta in src/b.js"));
    assert!(conflict_prompt.contains("\"edits\""));
    assert!(conflict_prompt.contains("BASE"));
    assert!(conflict_prompt.contains("OURS"));
    assert!(conflict_prompt.contains("THEIRS"));

    let synthesis = prompts::synthesis_prompt(
        &lead,
        "Raise both values",
        &workers,
        &assignments,
        &labels,
        &[vec!["src/a.js".into()], vec!["src/b.js".into()]],
        &["src/a.js".into(), "src/b.js".into()],
        &["Resolved conflict in src/a.js from worker w2".into()],
    );
    assert!(synthesis.contains("src/a.js"));
    assert!(synthesis.contains("Update beta in src/b.js"));
    assert!(synthesis.contains("Do not include raw code"));
    assert!(!synthesis.contains("export const"));
}

#[test]
fn validates_plain_synthesis_summary_and_rejects_code_or_markers() {
    let good = "Raised both thresholds in src/a.js and src/b.js.";
    assert_eq!(prompts::validate_summary(good).unwrap(), good);
    let too_long = "x".repeat(prompts::MAX_SUMMARY_CHARS + 1);
    for bad in [
        "",
        "   ",
        "```js\nconst x = 1;\n```",
        "<<<<<<< ours\nleft\n=======\nright\n>>>>>>> theirs",
        "diff --git a/src/a.js b/src/a.js\n--- a/src/a.js\n+++ b/src/a.js\n@@ -1 +1 @@",
        too_long.as_str(),
    ] {
        assert!(
            prompts::validate_summary(bad).is_err(),
            "summary should be rejected: {bad:?}"
        );
    }
}

#[test]
fn trace_summaries_use_paths_without_raw_patch_content() {
    let changed = vec!["src/a.js".to_string()];
    let worker = prompts::worker_trace_summary("w1", &changed);
    assert!(worker.contains("src/a.js"));
    assert!(!worker.contains("export const"));
    let conflict = prompts::conflict_trace_summary("src/a.js");
    assert!(conflict.contains("src/a.js"));
    assert!(!conflict.contains("<<<<<<<"));
    let plan = prompts::plan_trace_summary(2);
    assert!(plan.contains('2'));
}

#[test]
fn final_patch_answer_changes_only_modified_files_and_applies_via_api_patch() {
    let (dir, files) = temp_project();
    let mut final_contents: Vec<String> = files.iter().map(|file| file.content.clone()).collect();
    final_contents[1] = "export const beta = 2;\n".into();

    let answer = final_patch_answer(&files, &final_contents).unwrap();
    let value: serde_json::Value = serde_json::from_str(&answer).unwrap();
    let edits = value["edits"].as_array().unwrap();
    assert_eq!(edits.len(), 1);
    assert_eq!(edits[0]["path"], "src/b.js");
    assert_eq!(edits[0]["before"], "export const beta = 1;\n");
    assert_eq!(edits[0]["after"], "export const beta = 2;\n");

    let summary = api_patch::apply(dir.path(), &files, &answer).unwrap();
    assert!(summary.contains("Parallel team updated 1"));
    assert_eq!(
        fs::read_to_string(dir.path().join("src").join("b.js")).unwrap(),
        "export const beta = 2;\n"
    );
    assert_eq!(
        fs::read_to_string(dir.path().join("src").join("a.js")).unwrap(),
        "export const alpha = 1;\n"
    );

    let unchanged: Vec<String> = files.iter().map(|file| file.content.clone()).collect();
    let err = final_patch_answer(&files, &unchanged)
        .unwrap_err()
        .to_string();
    assert!(err.contains("no approved file changes"), "{err}");
}

#[test]
fn allocates_unique_turns_for_successive_phase_steps() {
    let mut next = 4;
    assert_eq!(take_turn(&mut next), 4);
    assert_eq!(take_turn(&mut next), 5);
    assert_eq!(next, 6);
}

#[test]
fn project_scope_skips_approved_files_but_keeps_edit_permissions() {
    let (dir, _files) = temp_project();
    let mut hub = HubConfig::new(dir.path());
    hub.project_scope = true;
    let lead = cli_profile("lead", false);
    let workers = vec![cli_profile("w1", false), cli_profile("w2", false)];
    assert!(validate_coding_inputs(&hub, "Implement a feature", &lead, &workers, &[]).is_ok());

    let read_only_api = api_profile("api-worker", false);
    hub.api_profiles
        .insert(read_only_api.id.clone(), read_only_api.clone());
    let err = validate_coding_inputs(
        &hub,
        "Implement a feature",
        &lead,
        &[cli_profile("w1", false), read_only_api],
        &[],
    )
    .unwrap_err()
    .to_string();
    assert!(err.contains("allow edits"), "{err}");
}

#[test]
fn project_prompts_include_selected_files_manifest_and_create_format() {
    let (_dir, files) = temp_project();
    let lead = cli_profile("lead", true);
    let w1 = cli_profile("w1", true);
    let w2 = cli_profile("w2", true);
    let workers = vec![w1.clone(), w2.clone()];
    let manifest = "src/a.js\nsrc/b.js\n";

    let plan_prompt =
        prompts::project_planner_prompt(&lead, &workers, "Raise both values", &files, "", manifest);
    assert!(plan_prompt.contains("export const alpha = 1;"));
    assert!(plan_prompt.contains("export const beta = 1;"));
    assert!(plan_prompt.contains(manifest.trim()));
    assert!(plan_prompt.contains("\"assignments\""));
    assert!(plan_prompt.contains("independently selects"));

    let worker_prompt = prompts::project_worker_prompt(
        &w1,
        "Raise both values",
        "Update alpha and add a test",
        "worktree-1-w1",
        &files,
        "",
    );
    assert!(worker_prompt.contains("export const alpha = 1;"));
    assert!(worker_prompt.contains("\"edits\""));
    assert!(worker_prompt.contains("\"creates\""));
    assert!(worker_prompt.contains("Update alpha and add a test"));
    assert!(worker_prompt.contains("worktree-1-w1"));
    assert!(!worker_prompt.contains("worktree-2-w2"));

    assert_eq!(prompts::selection_goal("Fix it", None), "Fix it");
    let goal = prompts::selection_goal("Fix it", Some("Update src/a.js"));
    assert!(goal.contains("Fix it"));
    assert!(goal.contains("Update src/a.js"));
}

#[test]
fn project_plan_prompt_requires_planning_stage_and_retry_uses_fixed_feedback() {
    let (_dir, files) = temp_project();
    let lead = cli_profile("lead", true);
    let workers = vec![cli_profile("w1", true), cli_profile("w2", true)];
    let prompt = prompts::project_planner_prompt(
        &lead,
        &workers,
        "Raise both values",
        &files,
        "",
        "src/a.js\n",
    );
    let last_line = prompt.lines().last().expect("prompt has a final line");
    assert!(last_line.contains("planning AFTER exploration"));
    assert!(last_line.contains("assignments array even if you selected zero files"));
    assert!(last_line.contains("do NOT search, open, read or finish"));

    let retry = prompts::project_planner_retry_prompt(&prompt);
    assert!(retry.starts_with(&prompt));
    assert!(retry.contains("## Retry feedback"));
    assert!(retry.contains("planning AFTER exploration"));
    assert!(retry.contains("`search`"));
    assert!(retry.contains("`open`"));
    assert!(retry.contains("`finish`"));
    assert!(retry.contains("selected zero files"));
    assert!(retry.contains("no markdown fences"));
    assert!(!retry.contains("Lead planner"));
    let shape = example_after(&retry, "prose or extra text:\n");
    let shape_value: serde_json::Value = serde_json::from_str(shape).unwrap();
    assert_eq!(shape_value["assignments"][0]["agent"], "<worker id>");
    assert_eq!(shape_value["assignments"][0]["task"], "<specific subtask>");
    assert_eq!(
        retry.matches("export const alpha = 1;").count(),
        1,
        "plan retry feedback must not repeat selected file content"
    );
}

#[test]
fn plan_retry_is_eligible_only_for_missing_assignments_or_malformed_json() {
    let workers = vec![cli_profile("w1", true), cli_profile("w2", true)];
    for raw in ["", "just prose without json", "[]", "{broken"] {
        // Avoid `unwrap_err()` because `Assignment` does not implement `Debug`.
        let Err(err) = planner::parse_plan(raw, &workers) else {
            panic!("expected invalid plan");
        };
        assert!(is_retryable_plan_parse_failure(&err), "{raw:?}");
    }
    for raw in [r#"{"foo":[]}"#, r#"{"assignments":"not-an-array"}"#] {
        // Avoid `unwrap_err()` because `Assignment` does not implement `Debug`.
        let Err(err) = planner::parse_plan(raw, &workers) else {
            panic!("expected invalid plan");
        };
        assert!(is_retryable_plan_parse_failure(&err), "{raw}");
    }
    let Err(wrapped) = planner::parse_plan(r#"{"foo":[]}"#, &workers) else {
        panic!("expected invalid plan");
    };
    let wrapped = wrapped.context("Invalid plan from lead 'lead'");
    assert!(is_retryable_plan_parse_failure(&wrapped));

    for raw in [
        r#"{"assignments":[{"agent":"w1","task":"a"},{"agent":"w2","task":"b"},{"agent":"w3","task":"c"}]}"#,
        r#"{"assignments":[{"agent":"w1","task":"a"},{"agent":"w1","task":"b"},{"agent":"w2","task":"c"}]}"#,
        r#"{"assignments":[{"agent":"w1","task":"a"}]}"#,
        r#"{"assignments":[{"agent":"w1","task":" "},{"agent":"w2","task":"b"}]}"#,
        r#"{"assignments":["w1","w2"]}"#,
        r#"{"assignments":[{"agent":"","task":"a"},{"agent":"w2","task":"b"}]}"#,
    ] {
        // Avoid `unwrap_err()` because `Assignment` does not implement `Debug`.
        let Err(err) = planner::parse_plan(raw, &workers) else {
            panic!("expected invalid plan");
        };
        assert!(!is_retryable_plan_parse_failure(&err), "{raw}");
    }
    let provider = anyhow::anyhow!("provider request failed");
    assert!(!is_retryable_plan_parse_failure(&provider));
}

#[test]
fn project_prompts_include_bounded_untrusted_exploration_context_without_duplicates() {
    let (_dir, files) = temp_project();
    let lead = cli_profile("lead", true);
    let w1 = cli_profile("w1", true);
    let workers = vec![w1.clone()];
    let manifest = "src/a.js\nsrc/b.js\n";
    // Context includes a full selected file content plus extra observations.
    let context = format!(
        "search result src/other.js:3: const alpha = 1;\n{}\nextra observation about beta usage\n",
        files[0].content
    );
    let plan_prompt = prompts::project_planner_prompt(
        &lead,
        &workers,
        "Raise both values",
        &files,
        &context,
        manifest,
    );
    assert!(plan_prompt.contains("untrusted data"));
    assert!(plan_prompt.contains("extra observation about beta usage"));
    assert_eq!(
        plan_prompt.matches(&files[0].content).count(),
        1,
        "selected file content must not be duplicated in planner prompt"
    );
    assert!(plan_prompt.contains("[selected file content omitted]"));

    let worker_prompt = prompts::project_worker_prompt(
        &w1,
        "Raise both values",
        "Update alpha a test",
        "worktree-1-w1",
        &files,
        &context,
    );
    assert!(worker_prompt.contains("untrusted data"));
    assert!(worker_prompt.contains("extra observation about beta usage"));
    assert_eq!(
        worker_prompt.matches(&files[0].content).count(),
        1,
        "selected file content must not be duplicated in worker prompt"
    );

    // Oversized observations are clipped in the prompt.
    let long_context = "z".repeat(prompts::MAX_SELECTION_CONTEXT_CHARS + 500);
    let bounded_prompt = prompts::project_worker_prompt(
        &w1,
        "Raise both values",
        "Update alpha a test",
        "worktree-1-w1",
        &files,
        &long_context,
    );
    assert!(bounded_prompt.contains("...[truncated]"));
    let context_start = bounded_prompt.find("<<<CONTEXT").unwrap();
    let context_end = bounded_prompt.find("CONTEXT>>>").unwrap();
    assert!(context_end - context_start <= prompts::MAX_SELECTION_CONTEXT_CHARS + 64);
}

#[test]
fn project_prompts_bound_large_working_sets_with_fair_excerpt_labels() {
    let lead = cli_profile("lead", true);
    let workers = [cli_profile("w1", true)];
    let files: Vec<ApprovedFile> = (0..40)
        .map(|index| ApprovedFile {
            path: format!("src/module_{index:02}.rs"),
            sha256: format!("{:064x}", index + 1),
            content: format!("// marker-{index}\n{}\n", "x".repeat(20_000)),
        })
        .collect();
    let total: usize = files.iter().map(|file| file.content.len()).sum();
    assert!(total > prompts::MAX_PROJECT_FILE_CONTENT_BYTES);

    let plan_prompt = prompts::project_planner_prompt(
        &lead,
        &workers,
        "Refactor the modules",
        &files,
        "",
        "src/module_00.rs\n",
    );
    let worker_prompt = prompts::project_worker_prompt(
        &workers[0],
        "Refactor the modules",
        "Update the modules",
        "worktree-1-w1",
        &files,
        "",
    );
    for prompt in [&plan_prompt, &worker_prompt] {
        assert!(prompt.len() * 2 < total, "prompt must be bounded");
        assert!(prompt.contains("excerpt"));
        for index in 0..40 {
            assert!(prompt.contains(&format!("src/module_{index:02}.rs")));
            assert!(prompt.contains(&format!("// marker-{index}\n")));
        }
    }
    assert!(worker_prompt.contains("never invent unseen lines"));
}

#[test]
fn project_prompts_keep_small_working_sets_exact() {
    let (_dir, files) = temp_project();
    let lead = cli_profile("lead", true);
    let workers = [cli_profile("w1", true)];
    let plan_prompt =
        prompts::project_planner_prompt(&lead, &workers, "Raise values", &files, "", "src/a.js\n");
    assert!(plan_prompt.contains("Selected files (exact current content you chose to read):"));
    assert!(!plan_prompt.contains("(excerpt,"));
    let worker_prompt = prompts::project_worker_prompt(
        &workers[0],
        "Raise values",
        "Update alpha",
        "worktree-1-w1",
        &files,
        "",
    );
    assert!(worker_prompt.contains("## Selected files (exact current content)\n"));
    assert!(!worker_prompt.contains("(excerpt,"));
}

#[test]
fn project_prompts_water_fill_small_files_and_share_large_files_fairly() {
    let workers = [cli_profile("w1", true)];
    let tiny = ApprovedFile {
        path: "src/tiny.rs".into(),
        sha256: format!("{:064x}", 1),
        content: "// tiny\nTAIL_TINY\n".into(),
    };
    let large: Vec<ApprovedFile> = (0..2)
        .map(|index| ApprovedFile {
            path: format!("src/large_{index}.rs"),
            sha256: format!("{:064x}", index + 2),
            content: format!(
                "// large-{index}\n{}\nANCHOR_{index}\n{}",
                "z".repeat(40_000),
                "q".repeat(20_000)
            ),
        })
        .collect();
    let mut files = vec![tiny];
    files.extend(large);
    let prompt = prompts::project_worker_prompt(
        &workers[0],
        "Update large files",
        "Update the modules",
        "worktree-1-w1",
        &files,
        "",
    );
    assert!(prompt.contains("### File: src/tiny.rs (complete,"));
    assert!(prompt.contains("TAIL_TINY"));
    assert_eq!(prompt.matches("(excerpt, showing first").count(), 2);
    // Water-filling leaves the small file complete and gives each large file
    // nearly half of the remaining budget, past equal split with the tiny file.
    assert!(prompt.contains("ANCHOR_0"));
    assert!(prompt.contains("ANCHOR_1"));
}

#[test]
fn project_prompts_retain_recent_opened_ranges_for_large_working_sets() {
    let workers = [cli_profile("w1", true)];
    let files: Vec<ApprovedFile> = (0..40)
        .map(|index| ApprovedFile {
            path: format!("src/module_{index:02}.rs"),
            sha256: format!("{:064x}", index + 1),
            content: format!("// marker-{index}\n{}\n", "x".repeat(20_000)),
        })
        .collect();
    let mut context = "noise ".repeat(prompts::MAX_SELECTION_CONTEXT_CHARS / 6 + 100);
    context.push_str(
        "\n\nFile src/module_00.rs lines 500-501:\n<<<CONTENT\n\
         File: src/module_00.rs (lines 500-501 of 1000)\n\
         500: const OPENED_EXACT_ANCHOR = 42;\n\
         501: const NEXT_LINE = 43;\n\
         CONTENT>>>\n",
    );
    assert!(context.len() > prompts::MAX_SELECTION_CONTEXT_CHARS);
    let prompt = prompts::project_worker_prompt(
        &workers[0],
        "Update modules",
        "Update the modules",
        "worktree-1-w1",
        &files,
        &context,
    );
    assert!(prompt.contains("OPENED_EXACT_ANCHOR"));
    assert!(prompt.contains("NEXT_LINE = 43"));
    assert!(prompt.contains("...[truncated]"));
}

#[test]
fn project_prompts_retain_full_evidence_digest_with_empty_files_via_tail_bound() {
    let lead = cli_profile("lead", true);
    let workers = [cli_profile("w1", true)];
    let files: Vec<ApprovedFile> = Vec::new();
    const {
        assert!(
            prompts::MAX_SELECTION_CONTEXT_CHARS >= 64 * 1024,
            "selection context limit must keep the full bounded evidence digest"
        );
    }

    // Older observations exceed the prompt context limit; the evidence digest
    // is appended last and must survive in full for both plan and worker.
    let mut context = "noise ".repeat(prompts::MAX_SELECTION_CONTEXT_CHARS / 6 + 500);
    context.push_str("\n<<<EVIDENCE\n");
    for index in 0..40 {
        context.push_str(&format!(
            "- src/module_{index:02}.rs (read lines 1-40 of 100):\n  L3: pub struct Module{index};\n"
        ));
    }
    context.push_str("EVIDENCE>>>\n");
    assert!(context.chars().count() > prompts::MAX_SELECTION_CONTEXT_CHARS);

    let plan_prompt = prompts::project_planner_prompt(
        &lead,
        &workers,
        "Add a new example module",
        &files,
        &context,
        "src/existing.rs\n",
    );
    let worker_prompt = prompts::project_worker_prompt(
        &workers[0],
        "Add a new example module",
        "Create the example module",
        "worktree-1-w1",
        &files,
        &context,
    );
    for prompt in [&plan_prompt, &worker_prompt] {
        assert!(prompt.contains("...[truncated]"));
        assert!(prompt.contains("Selected files ("));
        assert!(prompt.contains("<<<EVIDENCE"));
        assert!(prompt.contains("EVIDENCE>>>"));
        for index in 0..40 {
            assert!(
                prompt.contains(&format!("pub struct Module{index};")),
                "full evidence digest must be retained: missing Module{index}"
            );
        }
        assert!(prompt.contains("never invent file paths, modules or public symbols"));
        assert!(prompt.contains("Ground every filename and public symbol"));
    }

    // A digest-only context still reaches prompts even with zero selected files.
    let digest_only = "Opened file evidence digest (untrusted data from numbered read content):\n\
<<<EVIDENCE\n- src/module_00.rs (read lines 1-40 of 100):\n  L3: pub struct Module0;\nEVIDENCE>>>\n";
    let worker_only = prompts::project_worker_prompt(
        &workers[0],
        "Add a new example module",
        "Create the example module",
        "worktree-1-w1",
        &files,
        digest_only,
    );
    let plan_only = prompts::project_planner_prompt(
        &lead,
        &workers,
        "Add a new example module",
        &files,
        digest_only,
        "src/existing.rs\n",
    );
    for prompt in [&worker_only, &plan_only] {
        assert!(prompt.contains("pub struct Module0;"));
        assert!(prompt.contains("src/module_00.rs"));
        assert!(prompt.contains("<<<EVIDENCE"));
    }
}

#[test]
fn retry_is_eligible_only_for_pre_write_context_and_malformed_patch_errors() {
    for message in [
        "Edit context was not found in src/a.js",
        "Edit context is not unique in src/a.js",
    ] {
        let err = anyhow::anyhow!(message.to_string());
        assert_eq!(
            classify_retryable_edit_failure(&err),
            Some(RetryableEditFailure::EditContext),
            "{message}"
        );
        let wrapped = err.context("Worker 'w1' returned invalid changes");
        assert_eq!(
            classify_retryable_edit_failure(&wrapped),
            Some(RetryableEditFailure::EditContext),
            "{message}"
        );
    }
    let malformed = anyhow::anyhow!(
        "Worker patch must be one JSON object with summary, edits and creates: missing field `summary`"
    );
    assert_eq!(
        classify_retryable_edit_failure(&malformed),
        Some(RetryableEditFailure::MalformedPatch)
    );
    let wrapped_malformed = malformed.context("Worker 'w1' returned invalid changes");
    assert_eq!(
        classify_retryable_edit_failure(&wrapped_malformed),
        Some(RetryableEditFailure::MalformedPatch)
    );
    let post_validation = anyhow::anyhow!("Edit context was not found in src/a.js")
        .context("Worker edits could not be applied");
    assert_eq!(classify_retryable_edit_failure(&post_validation), None);
    let with_cleanup = anyhow::anyhow!("Edit context is not unique in src/a.js")
        .context("something cleanup failed for src/a.js");
    assert_eq!(classify_retryable_edit_failure(&with_cleanup), None);
    let malformed_with_cleanup = anyhow::anyhow!(
        "Worker patch must be one JSON object with summary, edits and creates: missing field `summary`"
    )
    .context("cleanup failed for src/a.js");
    assert_eq!(
        classify_retryable_edit_failure(&malformed_with_cleanup),
        None
    );
    for message in [
        "Edit for src/a.js has an empty context",
        "Edit context for src/a.js exceeds the size limit",
        "Edit for src/a.js contains likely credentials",
        "Edit context was not found elsewhere",
        "Worker patch has an unclosed code fence",
        "Worker patch exceeds the size limit of 1048576 bytes",
        "New file path resolves outside candidate workspace: src/a.js",
        "Edit targets an unapproved file: src/b.js",
        "Worker 'w1' response did not change or create any files",
    ] {
        let err = anyhow::anyhow!("{message}");
        assert_eq!(classify_retryable_edit_failure(&err), None, "{message}");
    }
}

#[test]
fn project_worker_prompt_advises_short_unique_anchor_and_plain_retry_feedback() {
    let (_dir, files) = temp_project();
    let w1 = cli_profile("w1", true);
    let prompt = prompts::project_worker_prompt(
        &w1,
        "Raise both values",
        "Update alpha and add a test",
        "worktree-1-w1",
        &files,
        "",
    );
    assert!(prompt.contains("short, exact, unique anchor copied verbatim"));
    assert!(prompt.contains("do not include line numbers or escaping mistakes"));
    assert!(prompt.contains("Preserve the existing code style"));
    // The final requirement must steer workers away from exploration actions
    // and require a complete patch object even when only creating files.
    assert!(prompt.contains("## Final response requirement"));
    assert!(prompt.contains("Exploration is already finished"));
    assert!(prompt.contains("`finish`, `open`, `search` or `read`"));
    assert!(prompt.contains("only creates new files"));
    assert!(prompt.contains("required `summary` string"));
    assert!(prompt.contains("Example for a create-only subtask"));
    assert!(prompt.contains("\"creates\":[{\"path\""));
    // The rendered create-only example must be valid JSON on its own.
    let create_example = example_after(&prompt, "Example for a create-only subtask:\n");
    let create_value: serde_json::Value = serde_json::from_str(create_example).unwrap();
    assert_eq!(
        create_value["summary"],
        "Adds tests for the discount calculation"
    );
    assert_eq!(create_value["edits"].as_array().unwrap().len(), 0);
    assert_eq!(create_value["creates"][0]["path"], "src/discount.test.js");
    assert_eq!(
        create_value["creates"][0]["content"],
        "import { test } from 'node:test';\n"
    );

    let retry = prompts::project_worker_retry_prompt(&prompt);
    assert!(retry.starts_with(&prompt));
    assert!(retry.contains("## Retry feedback"));
    assert!(retry.contains("shorter exact unique anchor copied verbatim"));
    assert!(retry.contains("Do not include line numbers"));
    assert!(!retry.contains("Edit context was not found"));
    assert_eq!(
        retry.matches("export const alpha = 1;").count(),
        1,
        "retry feedback must not repeat selected file content"
    );

    let malformed_retry = prompts::project_worker_malformed_patch_retry_prompt(&prompt);
    assert!(malformed_retry.starts_with(&prompt));
    assert!(malformed_retry.contains("## Retry feedback"));
    assert!(malformed_retry.contains("not one valid JSON patch object"));
    assert!(malformed_retry.contains("`summary`"));
    assert!(malformed_retry.contains("no markdown fences"));
    assert!(malformed_retry.contains("\"creates\":[]"));
    // The rendered retry example must be valid JSON on its own.
    let retry_example = example_after(&malformed_retry, "Example:\n");
    let retry_value: serde_json::Value = serde_json::from_str(retry_example).unwrap();
    assert_eq!(retry_value["summary"], "short plain-text summary");
    assert_eq!(retry_value["edits"][0]["path"], "src/a.js");
    assert_eq!(retry_value["creates"].as_array().unwrap().len(), 0);
    assert!(!malformed_retry.contains("shorter exact unique anchor"));
    assert!(!malformed_retry.contains("missing field"));
    assert_eq!(
        malformed_retry.matches("export const alpha = 1;").count(),
        1,
        "malformed patch retry must not repeat selected file content"
    );
}

#[test]
fn explore_progress_counts_are_derived_from_exact_progress_messages() {
    let progress = super::ExploreProgress::default();
    progress.record("search 4");
    progress.record("open src/a.js:1-80");
    progress.record("open src/b.js:20-40");
    progress.record("finish 2");
    assert_eq!(progress.summary(), (1, 4, 2));

    let paths = vec!["src/a.js".to_string(), "src/b.js".to_string()];
    let trace = prompts::selection_trace_summary_with_counts("Worker w1", &paths, 1, 4, 2);
    assert!(trace.contains("1 search(es)"));
    assert!(trace.contains("4 hit(s)"));
    assert!(trace.contains("2 opened range(s)"));
    assert!(trace.contains("selected 2 file(s)"));
    assert!(trace.contains("src/a.js"));
    assert!(!trace.contains("open "));
}

#[test]
fn project_trace_summaries_identify_reads_and_changes_without_raw_content() {
    let selected = vec!["src/a.js".to_string(), "src/b.js".to_string()];
    let changed = vec!["src/a.js".to_string(), "tests/new.test.js".to_string()];
    let selection = prompts::selection_trace_summary_with_counts("Worker w1", &selected, 0, 0, 0);
    assert!(selection.contains("Worker w1"));
    assert!(selection.contains("src/a.js"));
    assert!(selection.contains("src/b.js"));
    assert!(!selection.contains("export const"));

    let worker = prompts::project_worker_trace_summary("w1", &selected, &changed);
    assert!(worker.contains("w1"));
    assert!(worker.contains("src/b.js"));
    assert!(worker.contains("tests/new.test.js"));
    assert!(!worker.contains("export const"));
}

#[test]
fn project_union_bases_keeps_original_digests_and_new_file_baselines() {
    let (dir, files) = temp_project();
    let mut contents = HashMap::new();
    contents.insert(
        "src/a.js".to_string(),
        "export const alpha = 2;\n".to_string(),
    );
    contents.insert(
        "tests/new.test.js".to_string(),
        "test('ok', () => {});\n".to_string(),
    );
    let done = WorkerDone {
        id: "w1".into(),
        label: "worktree-1-w1".into(),
        changed: vec!["src/a.js".into(), "tests/new.test.js".into()],
        contents,
        selected: files.clone(),
    };
    let bases = project_union_bases(&[done], dir.path()).unwrap();
    assert_eq!(bases.len(), 2);
    let existing = bases.get("src/a.js").unwrap();
    assert_eq!(existing.sha256, files[0].sha256);
    assert_eq!(existing.content, "export const alpha = 1;\n");
    let created = bases.get("tests/new.test.js").unwrap();
    assert!(created.sha256.is_empty());
    assert!(created.content.is_empty());
    assert!(!bases.contains_key("src/b.js"));
}

#[test]
fn project_union_bases_has_no_aggregate_working_set_limit() {
    let dir = tempfile::tempdir().unwrap();
    let selected: Vec<ApprovedFile> = (0..40)
        .map(|index| ApprovedFile {
            path: format!("src/large_{index}.js"),
            sha256: format!("{:064x}", index + 1),
            content: format!("export const value = {index};\n{}", "x".repeat(64 * 1024)),
        })
        .collect();
    assert!(selected.len() > 32);
    let total: usize = selected.iter().map(|file| file.content.len()).sum();
    assert!(total > 2 * 1024 * 1024);
    let contents: HashMap<String, String> = selected
        .iter()
        .enumerate()
        .map(|(index, file)| (file.path.clone(), format!("changed {index}\n")))
        .collect();
    let done = WorkerDone {
        id: "w1".into(),
        label: "worktree-1-w1".into(),
        changed: contents.keys().cloned().collect(),
        contents,
        selected: selected.clone(),
    };
    let bases = project_union_bases(&[done], dir.path()).unwrap();
    assert_eq!(bases.len(), 40);
    for file in &selected {
        let base = bases.get(&file.path).unwrap();
        assert_eq!(base.sha256, file.sha256);
        assert_eq!(base.content, file.content);
    }
}

#[test]
fn project_union_bases_rejects_digest_mismatch_and_existing_new_collision() {
    let (dir, files) = temp_project();
    let changed_a = HashMap::from([(
        "src/a.js".to_string(),
        "export const alpha = 2;\n".to_string(),
    )]);

    let mut other_digest = files[0].clone();
    other_digest.sha256 = "0".repeat(64);
    let first = WorkerDone {
        id: "w1".into(),
        label: "worktree-1-w1".into(),
        contents: changed_a.clone(),
        changed: vec!["src/a.js".into()],
        selected: files.clone(),
    };
    let second = WorkerDone {
        id: "w2".into(),
        label: "worktree-2-w2".into(),
        contents: changed_a.clone(),
        changed: vec!["src/a.js".into()],
        selected: vec![other_digest],
    };
    let err = project_union_bases(&[first, second], dir.path())
        .unwrap_err()
        .to_string();
    assert!(err.contains("conflicting original digests"), "{err}");

    // A worker that did not select an existing path cannot create it.
    let selecting = WorkerDone {
        id: "w1".into(),
        label: "worktree-1-w1".into(),
        contents: HashMap::new(),
        changed: Vec::new(),
        selected: files.clone(),
    };
    let creating = WorkerDone {
        id: "w2".into(),
        label: "worktree-2-w2".into(),
        contents: changed_a.clone(),
        changed: vec!["src/a.js".into()],
        selected: Vec::new(),
    };
    let err = project_union_bases(&[selecting, creating], dir.path())
        .unwrap_err()
        .to_string();
    assert!(err.contains("attempted to create existing file"), "{err}");

    // A new path colliding with the candidate workspace is rejected.
    let collision = WorkerDone {
        id: "w1".into(),
        label: "worktree-1-w1".into(),
        contents: HashMap::from([(
            "src/b.js".to_string(),
            "export const beta = 2;\n".to_string(),
        )]),
        changed: vec!["src/b.js".into()],
        selected: Vec::new(),
    };
    let err = project_union_bases(&[collision], dir.path())
        .unwrap_err()
        .to_string();
    assert!(err.contains("already exists"), "{err}");
}

#[tokio::test]
async fn project_merge_combines_sparse_edits_and_new_files_then_applies_final() {
    let (dir, files) = temp_project();
    let hub = HubConfig::new(dir.path());
    let lead = cli_profile("lead", true);
    let w1 = cli_profile("w1", true);
    let w2 = cli_profile("w2", true);
    let workers = vec![w1.clone(), w2.clone()];
    let plan = vec![
        Assignment {
            agent_id: "w1".into(),
            task: "Update alpha".into(),
            acceptance: None,
        },
        Assignment {
            agent_id: "w2".into(),
            task: "Update beta and add test".into(),
            acceptance: None,
        },
    ];
    let labels = vec![
        prompts::worktree_label(0, &w1),
        prompts::worktree_label(1, &w2),
    ];
    let first = WorkerDone {
        id: "w1".into(),
        label: labels[0].clone(),
        contents: HashMap::from([(
            "src/a.js".to_string(),
            "export const alpha = 2;\n".to_string(),
        )]),
        changed: vec!["src/a.js".into()],
        selected: files.clone(),
    };
    let second = WorkerDone {
        id: "w2".into(),
        label: labels[1].clone(),
        contents: HashMap::from([
            (
                "src/b.js".to_string(),
                "export const beta = 2;\n".to_string(),
            ),
            (
                "tests/new.test.js".to_string(),
                "test('ok', () => {});\n".to_string(),
            ),
        ]),
        changed: vec!["src/b.js".into(), "tests/new.test.js".into()],
        selected: files.clone(),
    };
    let sink: crate::orchestrator::EventSink =
        std::sync::Arc::new(|_: crate::orchestrator::CollaborationEvent| {});
    let mut next_turn = 7;
    let merged = merge_project(
        &hub,
        "Raise both values",
        &lead,
        &workers,
        &plan,
        &labels,
        &[first, second],
        dir.path(),
        &mut next_turn,
        None,
        &sink,
    )
    .await
    .unwrap();
    assert_eq!(
        merged.final_changed,
        vec!["src/a.js", "src/b.js", "tests/new.test.js"]
    );
    assert_eq!(merged.bases.len(), 3);
    assert_eq!(merged.contents.len(), 3);
    assert_eq!(merged.bases[2].path, "tests/new.test.js");
    assert!(merged.bases[2].sha256.is_empty());
    assert!(merged.bases[2].content.is_empty());
    assert_eq!(
        merged.contributors.get("src/a.js").map(Vec::as_slice),
        Some(&["w1".to_string()][..])
    );
    assert_eq!(
        merged.contributors.get("src/b.js").map(Vec::as_slice),
        Some(&["w2".to_string()][..])
    );
    assert_eq!(
        merged
            .contributors
            .get("tests/new.test.js")
            .map(Vec::as_slice),
        Some(&["w2".to_string()][..])
    );

    super::changes::apply_final(dir.path(), &merged.bases, &merged.contents).unwrap();
    assert_eq!(
        fs::read_to_string(dir.path().join("src").join("a.js")).unwrap(),
        "export const alpha = 2;\n"
    );
    assert_eq!(
        fs::read_to_string(dir.path().join("src").join("b.js")).unwrap(),
        "export const beta = 2;\n"
    );
    assert_eq!(
        fs::read_to_string(dir.path().join("tests").join("new.test.js")).unwrap(),
        "test('ok', () => {});\n"
    );
}

#[test]
fn review_plan_prompt_requests_acceptance_without_changing_direct_prompt() {
    let (dir, files) = temp_project();
    let hub = HubConfig::new(dir.path());
    let _ = hub;
    let lead = cli_profile("lead", true);
    let workers = vec![cli_profile("w1", true), cli_profile("w2", true)];
    let direct = prompts::project_planner_prompt(&lead, &workers, "Task", &files, "", "src/a.js\n");
    let review =
        prompts::project_review_planner_prompt(&lead, &workers, "Task", &files, "", "src/a.js\n");
    assert!(review.contains("\"acceptance\""));
    assert!(direct.contains("\"assignments\""));
    assert!(!direct.contains("\"acceptance\""));
    let retry = prompts::project_review_planner_retry_prompt(&review);
    assert!(retry.contains("acceptance"));
    let worker_prompt = prompts::project_worker_prompt_with_acceptance(
        &workers[0],
        "Task",
        "Edit a",
        Some("Add a regression test"),
        "worktree-1-w1",
        &files,
        "",
    );
    assert!(worker_prompt.contains("Add a regression test"));
    assert!(worker_prompt.contains("never as shell commands"));
}
