//! Focused unit tests for parallel coding helpers.

use std::fs;

use crate::config::HubConfig;
use crate::delivery::api_patch::{self, ApprovedFile};
use crate::registry::Profile;

use super::super::planner::Assignment;
use super::{
    final_patch_answer, prompts, take_turn, validate_coding_inputs, PHASE_CONFLICT, PHASE_MERGE,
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
