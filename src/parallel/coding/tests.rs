//! Focused unit tests for parallel coding helpers.

use std::collections::HashMap;
use std::fs;

use crate::config::HubConfig;
use crate::delivery::api_patch::{self, ApprovedFile};
use crate::registry::Profile;

use super::super::planner::Assignment;
use super::{
    final_patch_answer, is_retryable_edit_context_error, merge_project, project_union_bases,
    prompts, take_turn, validate_coding_inputs, WorkerDone, PHASE_CONFLICT, PHASE_MERGE,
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
        },
        Assignment {
            agent_id: "w2".into(),
            task: "Update beta in src/b.js".into(),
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
fn retry_is_eligible_only_for_missing_or_ambiguous_edit_context() {
    for message in [
        "Edit context was not found in src/a.js",
        "Edit context is not unique in src/a.js",
    ] {
        let err = anyhow::anyhow!(message.to_string());
        assert!(is_retryable_edit_context_error(&err), "{message}");
        let wrapped = err.context("Worker 'w1' returned invalid changes");
        assert!(is_retryable_edit_context_error(&wrapped), "{message}");
    }
    let post_validation = anyhow::anyhow!("Edit context was not found in src/a.js")
        .context("Worker edits could not be applied");
    assert!(!is_retryable_edit_context_error(&post_validation));
    let with_cleanup = anyhow::anyhow!("Edit context is not unique in src/a.js")
        .context("something cleanup failed for src/a.js");
    assert!(!is_retryable_edit_context_error(&with_cleanup));
    for message in [
        "Edit for src/a.js has an empty context",
        "Edit context for src/a.js exceeds the size limit",
        "Edit for src/a.js contains likely credentials",
        "Edit context was not found elsewhere",
        "Worker patch must be one JSON object with summary, edits and creates",
        "Worker 'w1' response did not change or create any files",
    ] {
        let err = anyhow::anyhow!("{message}");
        assert!(!is_retryable_edit_context_error(&err), "{message}");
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
        },
        Assignment {
            agent_id: "w2".into(),
            task: "Update beta and add test".into(),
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
