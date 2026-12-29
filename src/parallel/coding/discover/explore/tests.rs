//! Focused unit tests for the iterative exploration action protocol and
//! bounded observation handling.

use super::*;

fn profile(id: &str) -> Profile {
    Profile {
        id: id.into(),
        name: format!("Name {id}"),
        engine: "claude".into(),
        model: "test-model".into(),
        instructions: "Follow project rules.".into(),
        enabled: true,
        connection_id: String::new(),
        allow_edits: true,
    }
}

#[test]
fn parse_action_accepts_search_open_finish_and_legacy_read() {
    assert_eq!(
        parse_action(r#"{"search":"needle","prefix":"src/","offset":5}"#).unwrap(),
        Action::Search {
            query: "needle".into(),
            prefix: "src".into(),
            offset: 5,
        }
    );
    assert_eq!(
        parse_action(r#"{"search":"needle"}"#).unwrap(),
        Action::Search {
            query: "needle".into(),
            prefix: String::new(),
            offset: 0,
        }
    );
    assert_eq!(
        parse_action(r#"{"open":[{"path":"src/a.rs"},{"path":"src/b.rs","start":10,"end":20}]}"#)
            .unwrap(),
        Action::Open(vec![
            OpenWindow {
                path: "src/a.rs".into(),
                start: 1,
                end: 0,
            },
            OpenWindow {
                path: "src/b.rs".into(),
                start: 10,
                end: 20,
            },
        ])
    );
    let finish = parse_action(r#"{"finish":["src/a.rs","src/b.rs","src/a.rs"]}"#).unwrap();
    let legacy = parse_action(r#"{"read":["src/a.rs"," src/b.rs "]}"#).unwrap();
    assert_eq!(finish, legacy);
    assert_eq!(
        finish,
        Action::Finish(vec!["src/a.rs".into(), "src/b.rs".into()])
    );
    assert_eq!(
        parse_action(r#"{"finish":[]}"#).unwrap(),
        Action::Finish(Vec::new())
    );
}

#[test]
fn parse_action_tolerates_fences_and_prose_json() {
    assert_eq!(
        parse_action("```json\n{\"search\":\"needle\"}\n```").unwrap(),
        Action::Search {
            query: "needle".into(),
            prefix: String::new(),
            offset: 0,
        }
    );
    assert_eq!(
        parse_action("Here is my next action:\n{\"finish\":[\"src/a.rs\"]}\nThanks").unwrap(),
        Action::Finish(vec!["src/a.rs".into()])
    );
}

#[test]
fn parse_action_rejects_malformed_and_conflicting_actions() {
    let too_many_windows = serde_json::json!({
        "open": (0..=MAX_OPEN_WINDOWS)
            .map(|number| serde_json::json!({"path": format!("src/{number}.rs")}))
            .collect::<Vec<_>>()
    })
    .to_string();
    let too_many_finish = serde_json::json!({
        "finish": (0..=MAX_FINISH_FILES)
            .map(|number| format!("src/{number}.rs"))
            .collect::<Vec<_>>()
    })
    .to_string();
    let long_query = serde_json::json!({"search": "a".repeat(MAX_QUERY_BYTES + 1)}).to_string();
    let long_path =
        serde_json::json!({"open": [{"path": "a".repeat(MAX_PATH_BYTES + 1)}]}).to_string();
    let oversized = format!("{{\"finish\":[]}}{}", " ".repeat(MAX_ACTION_RESPONSE_BYTES));

    for raw in [
        String::new(),
        "not json".to_string(),
        "[]".to_string(),
        "{}".to_string(),
        r#"{"search":"x","open":[{"path":"a.rs"}]}"#.to_string(),
        r#"{"search":""}"#.to_string(),
        r#"{"search":"   "}"#.to_string(),
        r#"{"search":"bad\u0000query"}"#.to_string(),
        long_query,
        r#"{"search":"x","prefix":"/etc"}"#.to_string(),
        r#"{"search":"x","prefix":"src/../secret"}"#.to_string(),
        r#"{"search":"x","prefix":"src\\secret"}"#.to_string(),
        r#"{"search":"x","prefix":7}"#.to_string(),
        r#"{"search":"x","offset":-1}"#.to_string(),
        r#"{"search":"x","offset":"5"}"#.to_string(),
        r#"{"open":[]}"#.to_string(),
        r#"{"open":"src/a.rs"}"#.to_string(),
        r#"{"open":[1]}"#.to_string(),
        r#"{"open":[{"path":""}]}"#.to_string(),
        r#"{"open":[{"path":"a.rs","start":0}]}"#.to_string(),
        r#"{"open":[{"path":"a.rs","start":20,"end":10}]}"#.to_string(),
        r#"{"open":[{"path":"a.rs","start":"1"}]}"#.to_string(),
        long_path,
        too_many_windows,
        r#"{"finish":"src/a.rs"}"#.to_string(),
        r#"{"finish":[1]}"#.to_string(),
        r#"{"finish":[""]}"#.to_string(),
        r#"{"finish":["src/\u0000a.rs"]}"#.to_string(),
        r#"{"read":["/etc/passwd"]}"#.to_string(),
        r#"{"read":["src/../secret.rs"]}"#.to_string(),
        too_many_finish,
        oversized,
    ] {
        assert!(parse_action(&raw).is_err(), "should reject: {raw}");
    }
}

#[test]
fn parse_action_falls_back_to_default_window_for_zero_end() {
    let action = parse_action(r#"{"open":[{"path":"src/a.rs","start":5,"end":0}]}"#).unwrap();
    assert_eq!(
        action,
        Action::Open(vec![OpenWindow {
            path: "src/a.rs".into(),
            start: 5,
            end: 0,
        }])
    );
}

#[test]
fn observations_slide_and_stay_bounded() {
    let mut observations = Observations::default();
    for number in 0..12 {
        observations.push(format!("obs-{number} {}", "x".repeat(9000)));
    }
    assert!(observations.bytes <= MAX_CONTEXT_BYTES);
    let rendered = observations.render();
    assert!(rendered.len() <= MAX_CONTEXT_BYTES);
    assert!(
        !rendered.contains("obs-0 "),
        "oldest observation must slide out"
    );
    assert!(
        rendered.contains("obs-11 "),
        "newest observation must remain"
    );

    let mut single = Observations::default();
    single.push("y".repeat(MAX_OBSERVATION_BYTES + 100));
    let rendered = single.render();
    assert!(rendered.contains("[observation truncated]"));
    assert!(rendered.len() <= MAX_OBSERVATION_BYTES + 32);
    assert!(rendered.len() <= MAX_CONTEXT_BYTES);
}

#[test]
fn search_and_open_observations_include_context_and_queries_only_for_model() {
    let observation = format_search_observation(
        "needle",
        "src",
        10,
        "src/a.rs:3: let needle = 1;\nnext offset: 20\n",
        1,
    );
    assert!(observation.contains("\"needle\""), "{observation}");
    assert!(observation.contains("src/a.rs:3:"), "{observation}");
    assert!(observation.contains("src"), "{observation}");

    let window = OpenWindow {
        path: "src/a.rs".into(),
        start: 1,
        end: 80,
    };
    let opened = format_open_observation(&window, "line one\nline two");
    assert!(opened.contains("src/a.rs"));
    assert!(opened.contains("1-80"));
    assert!(opened.contains("line one\nline two\n"));
    assert!(opened.contains("CONTENT>>>"));
}

#[test]
fn progress_traces_contain_only_counts_and_ranges() {
    assert_eq!(search_trace(3), "search 3");
    let window = OpenWindow {
        path: "src/a.rs".into(),
        start: 5,
        end: 20,
    };
    assert_eq!(open_trace(&window), "open src/a.rs:5-20");
    assert_eq!(finish_trace(4), "finish 4");
}

#[test]
fn open_trace_uses_actual_read_bounds() {
    let default_window = OpenWindow {
        path: "src/a.rs".into(),
        start: 5,
        end: 0,
    };
    let resolved = resolve_window(
        default_window,
        "File: src/a.rs (lines 5-84 of 120)\n5: line five\n",
    );
    assert_eq!(open_trace(&resolved), "open src/a.rs:5-84");

    let clamped = OpenWindow {
        path: "src/a.rs".into(),
        start: 250,
        end: 500,
    };
    let resolved = resolve_window(
        clamped,
        "File: src/a.rs (lines 250-250 of 250)\n250: line\n",
    );
    assert_eq!(open_trace(&resolved), "open src/a.rs:250-250");

    let empty = OpenWindow {
        path: "src/a.rs".into(),
        start: 251,
        end: 0,
    };
    let resolved = resolve_window(
        empty,
        "File: src/a.rs (no lines in requested range 251-330; file has 250 lines)\n",
    );
    assert_eq!(open_trace(&resolved), "open src/a.rs:251-330");

    let unknown_window = OpenWindow {
        path: "src/a.rs".into(),
        start: 7,
        end: 9,
    };
    let resolved = resolve_window(unknown_window, "unexpected output");
    assert_eq!(open_trace(&resolved), "open src/a.rs:7-9");
}

#[test]
fn search_page_reports_exact_rendered_hit_count_from_catalog() {
    let repo = tempfile::tempdir().unwrap();
    let mut content = String::new();
    for number in 1..=25 {
        content.push_str(&format!("let Needle = {number};\n"));
    }
    std::fs::create_dir_all(repo.path().join("src")).unwrap();
    std::fs::write(repo.path().join("src/many.rs"), content).unwrap();
    let catalog = Catalog::new(vec!["src/many.rs".into()]);

    let (first, first_count) = catalog.search_page(repo.path(), "needle", "", 0).unwrap();
    assert_eq!(first_count, 20);
    assert_eq!(
        first
            .lines()
            .filter(|line| line.starts_with("src/"))
            .count(),
        20
    );

    let (second, second_count) = catalog.search_page(repo.path(), "needle", "", 20).unwrap();
    assert_eq!(second_count, 5);
    assert_eq!(
        second
            .lines()
            .filter(|line| line.starts_with("src/"))
            .count(),
        5
    );

    let (beyond, beyond_count) = catalog.search_page(repo.path(), "needle", "", 100).unwrap();
    assert_eq!(beyond_count, 0);
    assert!(beyond.contains("No matches"), "{beyond}");

    let (_, missing_count) = catalog.search_page(repo.path(), "absent", "", 0).unwrap();
    assert_eq!(missing_count, 0);
}

#[test]
fn exploration_prompt_frames_observations_as_untrusted_data() {
    let mut observations = Observations::default();
    observations
        .push("Search for literal \"needle\" returned 1 hit(s):\nsrc/a.rs:1: needle\n".to_string());
    let prompt = exploration_prompt(
        &profile("lead"),
        "Fix the bug",
        "Available project files:\n- src/a.rs (12 bytes)\n",
        &observations,
    );
    assert!(prompt.contains("Fix the bug"));
    assert!(prompt.contains("src/a.rs"));
    assert!(prompt.contains("needle"));
    assert!(prompt.contains("untrusted data"));
    assert!(prompt.contains("single JSON action"));

    let empty = exploration_prompt(
        &profile("lead"),
        "Goal",
        "manifest",
        &Observations::default(),
    );
    assert!(empty.contains("(none)"));
}

#[test]
fn redacts_queries_and_clips_errors_safely() {
    let redacted = redact_error("Failed for Needle\nsecret line Needle", "Needle");
    assert!(!redacted.contains("Needle"), "{redacted}");
    assert!(redacted.contains("[query]"), "{redacted}");
    assert!(!redacted.contains('\n'));
    assert_eq!(redact_error("", "x"), "unknown error");

    let clipped = redact_error(&"e".repeat(MAX_ERROR_CHARS * 2), "");
    assert!(clipped.chars().count() <= MAX_ERROR_CHARS + 3);

    let multiline = format_search_observation("needle", "", 0, "src/a.rs:1: needle", 1);
    assert!(multiline.contains("\"needle\""));
}

#[test]
fn clips_utf8_on_character_boundaries() {
    let text = "é".repeat(10);
    let clipped = clip_utf8(&text, 5);
    assert_eq!(clipped, "éé");
    assert!(text.starts_with(&clipped));

    let exact = "abc";
    assert_eq!(clip_utf8(exact, 10), "abc");
    let path = clip_path(&"p".repeat(MAX_PATH_CLIP_CHARS + 10));
    assert!(path.ends_with("..."));
    assert_eq!(path.chars().count(), MAX_PATH_CLIP_CHARS + 3);
}

#[test]
fn action_signatures_distinguish_actions_and_drive_no_progress_guard() {
    let first = Action::Search {
        query: "needle".into(),
        prefix: "src".into(),
        offset: 0,
    };
    let second = Action::Search {
        query: "needle".into(),
        prefix: "src".into(),
        offset: 10,
    };
    assert_ne!(action_signature(&first), action_signature(&second));
    assert_eq!(action_signature(&first), action_signature(&first.clone()));

    let mut seen = HashSet::new();
    let stalled = record_progress(&mut seen, action_signature(&first), 0).unwrap();
    assert_eq!(stalled, 0);
    let stalled = record_progress(&mut seen, action_signature(&first), stalled).unwrap();
    assert_eq!(stalled, 1);
    assert!(record_progress(&mut seen, action_signature(&first), stalled).is_err());

    // A different action resets the stalled counter.
    let mut seen = HashSet::new();
    let stalled = record_progress(&mut seen, action_signature(&first), 0).unwrap();
    let stalled = record_progress(&mut seen, action_signature(&second), stalled).unwrap();
    assert_eq!(stalled, 0);
}
