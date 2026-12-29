//! Focused unit tests for parallel ordinary chat helpers.

use std::sync::{Arc, Mutex};
use std::time::Duration;

use super::{
    emit_parallel, emit_turn_finished, emit_turn_started, planner, prompts, run, runner,
    validate_inputs,
};
use crate::config::HubConfig;
use crate::orchestrator::{CollaborationEvent, EventSink};
use crate::registry::Profile;

fn profile(id: &str, engine: &str) -> Profile {
    Profile {
        id: id.into(),
        name: format!("Name {id}"),
        engine: engine.into(),
        model: "test-model".into(),
        instructions: format!("Instructions for {id}"),
        enabled: true,
        connection_id: String::new(),
        allow_edits: false,
    }
}

fn api_profile(id: &str) -> Profile {
    let mut value = profile(id, "api");
    value.connection_id = "conn-1".into();
    value
}

fn hub_with(profiles: &[Profile]) -> HubConfig {
    let mut hub = HubConfig::new(".");
    for profile in profiles {
        if profile.is_api() {
            hub.api_profiles.insert(profile.id.clone(), profile.clone());
        }
    }
    hub
}

fn capture_sink() -> (EventSink, Arc<Mutex<Vec<CollaborationEvent>>>) {
    let events = Arc::new(Mutex::new(Vec::new()));
    let captured = events.clone();
    let sink: EventSink = Arc::new(move |event| {
        captured.lock().unwrap().push(event);
    });
    (sink, events)
}

#[test]
fn parses_plain_fenced_and_surrounded_plan_json_for_every_worker() {
    let workers = vec![api_profile("w1"), api_profile("w2")];
    let plain = r#"{"assignments":[{"agent":"w2","task":"Check risks"},{"agent":"w1","task":"Summarize facts"}]}"#;

    let plan = planner::parse_plan(plain, &workers).unwrap();
    // The result is normalized to the configured worker order.
    assert_eq!(plan.len(), 2);
    assert_eq!(plan[0].agent_id, "w1");
    assert_eq!(plan[0].task, "Summarize facts");
    assert_eq!(plan[1].agent_id, "w2");
    assert_eq!(plan[1].task, "Check risks");

    let fenced = format!("Here is the plan:\n```json\n{plain}\n```\nThanks");
    let fenced_plan = planner::parse_plan(&fenced, &workers).unwrap();
    assert_eq!(fenced_plan.len(), 2);
    assert_eq!(fenced_plan[1].task, "Check risks");

    let surrounded = format!("Plan follows: {plain} (end)");
    assert!(planner::parse_plan(&surrounded, &workers).is_ok());
}

#[test]
fn rejects_incomplete_unknown_duplicate_or_malformed_plans() {
    let workers = vec![api_profile("w1"), api_profile("w2")];

    let missing = r#"{"assignments":[{"agent":"w1","task":"Only one"}]}"#;
    let err = planner::parse_plan(missing, &workers)
        .err()
        .expect("missing worker must fail")
        .to_string();
    assert!(err.contains("every worker"), "{err}");

    let unknown = r#"{"assignments":[{"agent":"w1","task":"a"},{"agent":"w2","task":"b"},{"agent":"w3","task":"c"}]}"#;
    let err = planner::parse_plan(unknown, &workers)
        .err()
        .expect("unknown worker must fail")
        .to_string();
    assert!(err.contains("unknown worker"), "{err}");

    let duplicate = r#"{"assignments":[{"agent":"w1","task":"a"},{"agent":"w1","task":"b"}]}"#;
    let err = planner::parse_plan(duplicate, &workers)
        .err()
        .expect("duplicate worker must fail")
        .to_string();
    assert!(err.contains("more than once"), "{err}");

    let empty_task = r#"{"assignments":[{"agent":"w1","task":" "},{"agent":"w2","task":"b"}]}"#;
    assert!(planner::parse_plan(empty_task, &workers).is_err());

    let wrong_shape = r#"{"assignments":"not-an-array"}"#;
    let err = planner::parse_plan(wrong_shape, &workers)
        .err()
        .expect("wrong shape must fail")
        .to_string();
    assert!(err.contains("'assignments' array"), "{err}");

    for garbage in ["just prose without json", "", "[]", "{broken"] {
        assert!(
            planner::parse_plan(garbage, &workers).is_err(),
            "{garbage:?} must be rejected"
        );
    }
}

#[test]
fn bounds_planner_tasks_and_context_at_char_boundaries() {
    let workers = vec![api_profile("w1"), api_profile("w2")];
    let long_task = "é".repeat(prompts::MAX_SUBTASK_CHARS + 50);
    let raw = serde_json::json!({
        "assignments": [
            {"agent": "w1", "task": long_task},
            {"agent": "w2", "task": "short"}
        ]
    })
    .to_string();
    let plan = planner::parse_plan(&raw, &workers).unwrap();
    assert!(plan[0].task.chars().count() <= prompts::MAX_SUBTASK_CHARS);
    assert!(plan[0].task.contains("truncated"));
    assert_eq!(plan[1].task, "short");

    assert_eq!(prompts::bound("short", 50), "short");
    assert_eq!(prompts::bound("abc", 0), "");
    let bounded = prompts::bound(&"é".repeat(30), 20);
    assert_eq!(bounded.chars().count(), 20);
    assert!(bounded.contains("truncated"));
    assert_eq!(prompts::bound(&"é".repeat(3), 2).chars().count(), 2);

    let long = "x".repeat(300);
    let plan_prompt = prompts::planner_prompt(&workers[0], &workers, &long);
    assert!(plan_prompt.chars().count() < 20_000);
}

#[test]
fn prompts_include_profile_instructions_subtasks_and_results() {
    let lead = api_profile("lead");
    let workers = vec![api_profile("w1"), api_profile("w2")];

    let plan_prompt = prompts::planner_prompt(&lead, &workers, "Analyze the proposal");
    assert!(plan_prompt.contains("Instructions for lead"));
    assert!(plan_prompt.contains("Analyze the proposal"));
    assert!(plan_prompt.contains("id: w1"));
    assert!(plan_prompt.contains("id: w2"));
    assert!(plan_prompt.contains("\"assignments\""));
    assert!(!plan_prompt.contains("--allowedTools"));
    assert!(!plan_prompt.contains("--mcp-config"));

    let worker_prompt = prompts::worker_prompt(&workers[0], "Analyze the proposal", "Check risks");
    assert!(worker_prompt.contains("Instructions for w1"));
    assert!(worker_prompt.contains("Check risks"));
    assert!(worker_prompt.contains("Analyze the proposal"));
    assert!(worker_prompt.contains("Do not message or wait for other agents"));
    assert!(!worker_prompt.contains("Instructions for w2"));

    let results = vec![
        prompts::WorkerResult {
            name: "Name w1".into(),
            id: "w1".into(),
            subtask: "Check risks".into(),
            output: "Risk one".into(),
        },
        prompts::WorkerResult {
            name: "Name w2".into(),
            id: "w2".into(),
            subtask: "Summarize".into(),
            output: "Summary text".into(),
        },
    ];
    let synthesis = prompts::synthesis_prompt(&lead, "Analyze the proposal", &results);
    assert!(synthesis.contains("Instructions for lead"));
    assert!(synthesis.contains("Risk one"));
    assert!(synthesis.contains("Summary text"));
    assert!(synthesis.contains("Name w1 (w1)"));
    assert!(synthesis.contains("Do not invent findings"));
}

#[test]
fn cli_configs_remove_tools_use_read_only_codex_and_explicit_models() {
    let hub = HubConfig::new(".");
    let claude = profile("claude", "claude");
    let config = runner::cli_config(&hub, &claude).unwrap();
    assert!(config
        .args
        .windows(2)
        .any(|pair| pair[0] == "--tools" && pair[1].is_empty()));
    // `--strict-mcp-config` must be directly followed by `--mcp-config` and
    // the disabled-server JSON so no MCP servers can be loaded.
    assert!(config
        .args
        .windows(2)
        .any(|pair| pair[0] == "--strict-mcp-config" && pair[1] == "--mcp-config"));
    assert!(config
        .args
        .windows(2)
        .any(|pair| pair[0] == "--mcp-config" && pair[1] == r#"{"mcpServers":{}}"#));
    assert!(config
        .args
        .windows(2)
        .any(|pair| pair[0] == "--model" && pair[1] == "test-model"));
    assert!(config.args.contains(&"--safe-mode".to_string()));
    assert!(config
        .args
        .contains(&"--disable-slash-commands".to_string()));
    assert!(config
        .args
        .contains(&"--no-session-persistence".to_string()));
    for forbidden in [
        "--allowedTools",
        "--add-dir",
        "--permission-mode",
        "acceptEdits",
        "Bash(*)",
    ] {
        assert!(!config.args.contains(&forbidden.to_string()), "{forbidden}");
    }

    // A CLI profile without a model reuses the validated configured model.
    let mut fallback_hub = HubConfig::new(".");
    fallback_hub
        .claude
        .args
        .extend(["--model".into(), "opus".into()]);
    let mut no_model = profile("claude", "claude");
    no_model.model.clear();
    let config = runner::cli_config(&fallback_hub, &no_model).unwrap();
    assert!(config
        .args
        .windows(2)
        .any(|pair| pair[0] == "--model" && pair[1] == "opus"));

    // Malformed model names are rejected before launching a CLI.
    let mut bad_model = profile("claude", "claude");
    bad_model.model = "bad model;calc".into();
    assert!(runner::cli_config(&hub, &bad_model).is_err());

    let codex = profile("codex", "codex");
    let config = runner::cli_config(&hub, &codex).unwrap();
    assert_eq!(config.args.first().map(String::as_str), Some("exec"));
    assert!(config
        .args
        .windows(2)
        .any(|pair| pair[0] == "--sandbox" && pair[1] == "read-only"));
    assert!(config
        .args
        .windows(2)
        .any(|pair| pair[0] == "--model" && pair[1] == "test-model"));
    assert!(config.args.iter().any(|arg| arg == "{workspace}"));
    assert!(config.args.iter().any(|arg| arg == "{last_message}"));
    assert!(!config.args.iter().any(|arg| arg == "workspace-write"));
}

#[test]
fn validates_worker_roster_bounds_uniqueness_and_api_registration() {
    let lead = api_profile("lead");
    let w1 = api_profile("w1");
    let w2 = api_profile("w2");
    let hub = hub_with(&[lead.clone(), w1.clone(), w2.clone()]);

    assert!(validate_inputs(&hub, "task", &lead, std::slice::from_ref(&w1)).is_err());
    assert!(validate_inputs(&hub, "", &lead, &[w1.clone(), w2.clone()]).is_err());

    let too_many: Vec<Profile> = (0..9).map(|i| api_profile(&format!("w{i}"))).collect();
    assert!(validate_inputs(&hub, "task", &lead, &too_many).is_err());

    let mut disabled = w2.clone();
    disabled.enabled = false;
    assert!(validate_inputs(&hub, "task", &lead, &[w1.clone(), disabled]).is_err());

    let mut duplicate = w1.clone();
    duplicate.name = "Other name".into();
    assert!(validate_inputs(&hub, "task", &lead, &[w1.clone(), duplicate]).is_err());

    assert!(validate_inputs(&hub, "task", &lead, &[w1.clone(), lead.clone()]).is_err());

    let ghost = api_profile("ghost");
    assert!(validate_inputs(&hub, "task", &lead, &[w1.clone(), ghost]).is_err());

    assert!(validate_inputs(&hub, "task", &lead, &[w1.clone(), w2]).is_ok());

    // CLI workers do not need API registration.
    let cli_lead = profile("claude", "claude");
    let cli_worker = profile("codex", "codex");
    let cli_hub = hub_with(std::slice::from_ref(&w1));
    assert!(validate_inputs(&cli_hub, "task", &cli_lead, &[w1, cli_worker]).is_ok());
}

#[test]
fn parallel_and_turn_events_use_stable_ids_and_expected_fields() {
    let (sink, events) = capture_sink();
    let worker = api_profile("w1");

    emit_parallel(&sink, "worker", "running", &worker, "Do work", 2);
    emit_turn_started(&sink, 2, "w1");
    emit_turn_finished(&sink, 2, "w1", "Worker answer", Duration::from_millis(7));

    let recorded = events.lock().unwrap();
    assert_eq!(recorded.len(), 3);
    match &recorded[0] {
        CollaborationEvent::Parallel {
            phase,
            state,
            agent,
            name,
            task,
            at_ms,
            turn,
        } => {
            assert_eq!(phase, "worker");
            assert_eq!(state, "running");
            assert_eq!(agent, "w1");
            assert_eq!(name, "Name w1");
            assert_eq!(task, "Do work");
            assert!(*at_ms > 0);
            assert_eq!(*turn, 2);
        }
        other => panic!("unexpected event: {other:?}"),
    }
    let json = serde_json::to_value(&recorded[0]).unwrap();
    assert_eq!(json["type"], "parallel");
    assert_eq!(json["phase"], "worker");
    assert_eq!(json["state"], "running");

    match &recorded[1] {
        CollaborationEvent::TurnStarted {
            turn, agent, inbox, ..
        } => {
            assert_eq!(*turn, 2);
            assert_eq!(agent, "w1");
            assert!(inbox.is_empty());
        }
        other => panic!("unexpected event: {other:?}"),
    }
    match &recorded[2] {
        CollaborationEvent::TurnFinished {
            turn,
            agent,
            raw_output,
            final_text,
            wait,
            duration_ms,
        } => {
            assert_eq!(*turn, 2);
            assert_eq!(agent, "w1");
            assert_eq!(raw_output, "Worker answer");
            assert_eq!(final_text.as_deref(), Some("Worker answer"));
            assert!(!*wait);
            assert_eq!(*duration_ms, 7);
        }
        other => panic!("unexpected event: {other:?}"),
    }
}

#[tokio::test]
async fn run_rejects_invalid_rosters_before_any_agent_call() {
    let lead = api_profile("lead");
    let worker = api_profile("w1");
    let hub = hub_with(&[lead.clone(), worker.clone()]);
    let (sink, events) = capture_sink();

    let err = run(&hub, "task", &lead, &[worker], sink)
        .await
        .expect_err("one worker must be rejected");
    assert!(err.to_string().contains("between 2 and 8"), "{err}");
    assert!(events.lock().unwrap().is_empty());

    let (sink, events) = capture_sink();
    let worker = api_profile("w1");
    let err = run(&hub, "   ", &lead, &[worker.clone(), worker], sink)
        .await
        .expect_err("empty task must be rejected");
    assert!(err.to_string().contains("task must not be empty"), "{err}");
    assert!(events.lock().unwrap().is_empty());
}
