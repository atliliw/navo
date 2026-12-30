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
    // Finish selection size is not capped by the exploration action parser;
    // the approval layer validates the final working-set limits.
    let many: Vec<String> = (0..64).map(|number| format!("src/{number}.rs")).collect();
    let many_json = serde_json::json!({"finish": many}).to_string();
    let parsed = parse_action(&many_json).unwrap();
    assert!(matches!(parsed, Action::Finish(paths) if paths.len() == 64));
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
    let report = BudgetReport {
        limits: budget::RunLimits {
            max_seconds: Some(300),
            max_agent_calls: Some(12),
            max_reported_tokens: Some(5000),
        },
        elapsed_ms: 30_000,
        calls: 4,
        reported_tokens: 1200,
        ..Default::default()
    };
    let prompt = exploration_prompt(
        &profile("lead"),
        "Fix the bug",
        "Available project files:\n- src/a.rs (12 bytes)\n",
        &observations,
        &OpenedTracker::default(),
        Some(&report),
    );
    assert!(prompt.contains("Fix the bug"));
    assert!(prompt.contains("src/a.rs"));
    assert!(prompt.contains("needle"));
    assert!(prompt.contains("untrusted data"));
    assert!(prompt.contains("single JSON action"));
    assert!(prompt.contains("8 of 12 agent calls remaining"));
    assert!(prompt.contains("3800 of 5000 reported tokens remaining"));
    assert!(prompt.contains("planning"), "{prompt}");
    assert!(prompt.contains("parallel worker"), "{prompt}");
    assert!(prompt.contains("merge"), "{prompt}");
    assert!(prompt.contains("Opened file windows so far"));

    let empty = exploration_prompt(
        &profile("lead"),
        "Goal",
        "manifest",
        &Observations::default(),
        &OpenedTracker::default(),
        None,
    );
    assert!(empty.contains("(none)"));
    assert!(empty.contains("No shared runtime budget is active"));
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

    let mut seen = RecentActions::default();
    let stalled = record_progress(&mut seen, action_signature(&first), 0).unwrap();
    assert_eq!(stalled, 0);
    let stalled = record_progress(&mut seen, action_signature(&first), stalled).unwrap();
    assert_eq!(stalled, 1);
    assert!(record_progress(&mut seen, action_signature(&first), stalled).is_err());

    // A different action resets the stalled counter.
    let mut seen = RecentActions::default();
    let stalled = record_progress(&mut seen, action_signature(&first), 0).unwrap();
    let stalled = record_progress(&mut seen, action_signature(&second), stalled).unwrap();
    assert_eq!(stalled, 0);
}

#[test]
fn recent_actions_detect_cycles_stay_bounded_and_allow_late_revisits() {
    let search = |query: &str| {
        action_signature(&Action::Search {
            query: query.into(),
            prefix: String::new(),
            offset: 0,
        })
    };
    let a = search("a");
    let b = search("b");
    let c = search("c");

    // A simple two-action cycle is detected instead of looping forever.
    let mut recent = RecentActions::default();
    assert_eq!(record_progress(&mut recent, a.clone(), 0).unwrap(), 0);
    assert_eq!(record_progress(&mut recent, b.clone(), 0).unwrap(), 0);
    let stalled = record_progress(&mut recent, a.clone(), 0).unwrap();
    assert_eq!(stalled, 1);
    assert!(record_progress(&mut recent, b.clone(), stalled).is_err());

    // A simple three-action cycle is also detected.
    let mut recent = RecentActions::default();
    assert_eq!(record_progress(&mut recent, a.clone(), 0).unwrap(), 0);
    assert_eq!(record_progress(&mut recent, b.clone(), 0).unwrap(), 0);
    assert_eq!(record_progress(&mut recent, c.clone(), 0).unwrap(), 0);
    let stalled = record_progress(&mut recent, a.clone(), 0).unwrap();
    assert_eq!(stalled, 1);
    assert!(record_progress(&mut recent, b.clone(), stalled).is_err());

    // The history is bounded; a path action revisited after eviction is accepted.
    let mut recent = RecentActions::default();
    assert_eq!(record_progress(&mut recent, a.clone(), 0).unwrap(), 0);
    for number in 0..MAX_RECENT_ACTIONS {
        let other = action_signature(&Action::Search {
            query: format!("other-{number}"),
            prefix: String::new(),
            offset: 0,
        });
        assert_eq!(record_progress(&mut recent, other, 0).unwrap(), 0);
        assert!(recent.signatures.len() <= MAX_RECENT_ACTIONS);
    }
    assert_eq!(recent.signatures.len(), MAX_RECENT_ACTIONS);
    assert_eq!(record_progress(&mut recent, a.clone(), 0).unwrap(), 0);
}

#[test]
fn no_progress_guard_stops_arbitrary_distinct_invalid_actions() {
    let mut seen = RecentActions::default();
    let mut streak = 0usize;
    for number in 0..MAX_NO_PROGRESS_ACTIONS {
        let raw = format!("not json {number}");
        // Distinct invalid responses do not repeat a signature, so only the
        // no-progress streak can stop them.
        let signature = invalid_signature(&raw);
        assert_eq!(record_progress(&mut seen, signature, 0).unwrap(), 0);
        if number + 1 < MAX_NO_PROGRESS_ACTIONS {
            streak = record_no_progress(streak, false).unwrap();
        } else {
            let err = record_no_progress(streak, false).expect_err("must stop");
            assert!(err.to_string().contains("made no progress"), "{err}");
        }
    }
    assert_ne!(invalid_signature("a"), invalid_signature("b"));
    // Any productive action resets the streak.
    assert_eq!(
        record_no_progress(MAX_NO_PROGRESS_ACTIONS - 1, true).unwrap(),
        0
    );
}

#[test]
fn budget_status_reports_accurate_remaining_limits_and_reserve_advice() {
    let report = BudgetReport {
        limits: budget::RunLimits {
            max_seconds: Some(120),
            max_agent_calls: Some(10),
            max_reported_tokens: Some(1000),
        },
        elapsed_ms: 45_000,
        calls: 3,
        reported_tokens: 250,
        ..Default::default()
    };
    let status = format_budget_status(Some(&report));
    assert!(
        status.contains("about 1m 15s of 120s wall-clock time remaining (45s elapsed)"),
        "{status}"
    );
    assert!(
        status.contains("7 of 10 agent calls remaining (3 used so far)"),
        "{status}"
    );
    assert!(
        status.contains("750 of 1000 reported tokens remaining (250 reported so far"),
        "{status}"
    );
    assert!(
        status.contains("reported by the provider after each call, not by the CLI"),
        "{status}"
    );
    assert!(status.contains("planning"), "{status}");
    assert!(status.contains("parallel worker"), "{status}");
    assert!(status.contains("merge"), "{status}");

    // Saturated limits report zero rather than underflowing.
    let over = BudgetReport {
        limits: report.limits,
        elapsed_ms: 200_000,
        calls: 15,
        reported_tokens: 2000,
        ..Default::default()
    };
    let status = format_budget_status(Some(&over));
    assert!(status.contains("about 0s of 120s"), "{status}");
    assert!(status.contains("0 of 10 agent calls remaining"), "{status}");
    assert!(
        status.contains("0 of 1000 reported tokens remaining"),
        "{status}"
    );

    let unlimited = BudgetReport {
        elapsed_ms: 5_000,
        calls: 2,
        reported_tokens: 42,
        ..Default::default()
    };
    let status = format_budget_status(Some(&unlimited));
    assert!(
        status.contains("no wall-clock time limit configured (5s elapsed)"),
        "{status}"
    );
    assert!(
        status.contains("no agent call limit configured (2 used so far)"),
        "{status}"
    );
    assert!(
        status.contains("no reported token limit configured (42 reported so far)"),
        "{status}"
    );
    let none = format_budget_status(None);
    assert!(
        none.contains("No shared runtime budget is active"),
        "{none}"
    );
    assert!(
        none.contains("Reported token usage depends on provider reporting, not the CLI"),
        "{none}"
    );
}

#[test]
fn opened_paths_remain_tracked_and_do_not_claim_unread_lines() {
    let mut opened = OpenedTracker::default();
    let first = OpenWindow {
        path: "src/a.rs".into(),
        start: 1,
        end: 80,
    };
    opened.record(&first, "File: src/a.rs (lines 1-80 of 200)\n1: line\n");
    // Overlapping reads merge into one accurate range without implying the rest.
    let second = OpenWindow {
        path: "src/a.rs".into(),
        start: 60,
        end: 90,
    };
    opened.record(&second, "File: src/a.rs (lines 60-90 of 200)\n60: line\n");
    let empty = OpenWindow {
        path: "src/b.rs".into(),
        start: 50,
        end: 60,
    };
    opened.record(
        &empty,
        "File: src/b.rs (no lines in requested range 50-60; file has 10 lines)\n",
    );
    let rendered = opened.render();
    assert!(
        rendered.contains("- src/a.rs: read lines 1-90 of 200 (other lines not read)"),
        "{rendered}"
    );
    assert!(
        rendered.contains("- src/b.rs: no lines read (file has 10 lines)"),
        "{rendered}"
    );
    assert!(!rendered.contains("full file"), "{rendered}");

    // Observations evict old content, but the compact opened list remains in
    // every later prompt and is framed without implying full reads.
    let mut observations = Observations::default();
    for number in 0..10 {
        observations.push(format!("obs-{number} {}", "x".repeat(9000)));
    }
    assert!(!observations.render().contains("obs-0 "));
    let prompt = exploration_prompt(
        &profile("lead"),
        "Goal",
        "manifest",
        &observations,
        &opened,
        None,
    );
    assert!(
        prompt.contains("src/a.rs: read lines 1-90 of 200"),
        "{prompt}"
    );
    assert!(
        prompt.contains("do not assume unlisted lines are known"),
        "{prompt}"
    );

    // Fully covered files are explicitly marked as full reads.
    let mut full = OpenedTracker::default();
    let whole = OpenWindow {
        path: "src/c.rs".into(),
        start: 1,
        end: 10,
    };
    full.record(&whole, "File: src/c.rs (lines 1-10 of 10)\n1: line\n");
    assert!(full.render().contains("read lines 1-10 of 10 (full file)"));
}

#[test]
fn opened_summary_fits_at_least_66_short_paths_without_count_cap() {
    let mut opened = OpenedTracker::default();
    for number in 0..66 {
        let path = format!("src/f{number}.rs");
        let window = OpenWindow {
            path: path.clone(),
            start: 1,
            end: 10,
        };
        opened.record(&window, &format!("File: {path} (lines 1-10 of 20)\n1: x\n"));
    }
    assert_eq!(opened.files.len(), 66);
    let rendered = opened.render();
    assert!(
        rendered.len() <= MAX_OPENED_SUMMARY_BYTES,
        "{}",
        rendered.len()
    );
    assert!(!rendered.contains("omitted"), "{rendered}");
    for number in 0..66 {
        assert!(
            rendered.contains(&format!("- src/f{number}.rs:")),
            "{rendered}"
        );
    }
}

#[test]
fn opened_paths_evict_oldest_by_rendered_size_and_keep_recent_paths() {
    let mut opened = OpenedTracker::default();
    let total = 300;
    for number in 0..total {
        let path = format!("src/f{number}.rs");
        let window = OpenWindow {
            path: path.clone(),
            start: 1,
            end: 10,
        };
        opened.record(&window, &format!("File: {path} (lines 1-10 of 20)\n1: x\n"));
    }
    assert!(opened.files.len() < total);
    assert_eq!(opened.files.len() + opened.omitted_paths, total);
    let rendered = opened.render();
    assert!(
        rendered.len() <= MAX_OPENED_SUMMARY_BYTES,
        "{}",
        rendered.len()
    );
    assert!(
        rendered.contains(&format!(
            "- {} other opened path(s) omitted",
            opened.omitted_paths
        )),
        "{rendered}"
    );
    assert!(!rendered.contains("- src/f0.rs"), "{rendered}");
    assert!(
        rendered.contains(&format!("- src/f{}.rs", total - 1)),
        "{rendered}"
    );
    // Reopening a retained path keeps it in the recent list.
    let recent = OpenWindow {
        path: format!("src/f{}.rs", total - 1),
        start: 1,
        end: 10,
    };
    opened.record(
        &recent,
        &format!("File: src/f{}.rs (lines 1-10 of 20)\n1: x\n", total - 1),
    );
    assert!(opened.render().len() <= MAX_OPENED_SUMMARY_BYTES);
    assert!(
        opened
            .render()
            .contains(&format!("- src/f{}.rs", total - 1)),
        "{}",
        opened.render()
    );
}

#[test]
fn evidence_digest_captures_declarations_doc_lines_and_ranges_with_bounds() {
    let mut opened = OpenedTracker::default();
    let window = OpenWindow {
        path: "src/widget.rs".into(),
        start: 1,
        end: 40,
    };
    let content = "File: src/widget.rs (lines 1-40 of 120)\n\
1: //! Widget module docs.\n\
2: /// Builds a widget.\n\
3: pub struct Widget {\n\
4:     field: usize,\n\
5: }\n\
6: pub(crate) fn helper() {}\n\
7: pub enum Mode { A }\n\
8: pub trait Render {}\n\
9: pub type Id = u64;\n\
10: export function createWidget() {}\n\
11: class Store {}\n\
12: def load_config():\n\
13: x = 1\n";
    opened.record(&window, content);
    let rendered = opened.evidence_render();
    assert!(
        rendered.contains("src/widget.rs (read lines 1-40 of 120)"),
        "{rendered}"
    );
    assert!(rendered.contains("L1: Widget module docs."), "{rendered}");
    assert!(rendered.contains("L2: Builds a widget."), "{rendered}");
    assert!(rendered.contains("L3: pub struct Widget {"), "{rendered}");
    assert!(
        rendered.contains("L6: pub(crate) fn helper() {}"),
        "{rendered}"
    );
    assert!(rendered.contains("L7: pub enum Mode { A }"), "{rendered}");
    assert!(rendered.contains("L8: pub trait Render {}"), "{rendered}");
    assert!(rendered.contains("L9: pub type Id = u64;"), "{rendered}");
    assert!(
        rendered.contains("L10: export function createWidget() {}"),
        "{rendered}"
    );
    assert!(rendered.contains("L11: class Store {}"), "{rendered}");
    assert!(rendered.contains("L12: def load_config():"), "{rendered}");
    assert!(!rendered.contains("x = 1"), "{rendered}");

    let digest = opened.evidence_digest_block();
    assert!(digest.contains("<<<EVIDENCE"), "{digest}");
    assert!(digest.contains("EVIDENCE>>>"), "{digest}");
    assert!(digest.contains("untrusted data"), "{digest}");
    assert!(digest.contains("never invent file paths"), "{digest}");

    // Per-path evidence stays clipped to its byte budget.
    let mut capped = OpenedTracker::default();
    let mut many = String::from("File: src/many.rs (lines 1-80 of 80)\n");
    for number in 0..40 {
        many.push_str(&format!(
            "{number}: pub fn exported_function_{number:02}() {{}}\n",
            number = number + 1
        ));
    }
    let many_window = OpenWindow {
        path: "src/many.rs".into(),
        start: 1,
        end: 80,
    };
    capped.record(&many_window, &many);
    let file = &capped.files[0];
    let body_bytes: usize = file
        .evidence
        .iter()
        .map(|line| format_evidence_line(line).len())
        .sum();
    assert!(
        body_bytes <= MAX_EVIDENCE_PER_PATH_BYTES,
        "{body_bytes} > {MAX_EVIDENCE_PER_PATH_BYTES}"
    );
    let rendered = capped.evidence_render();
    assert!(rendered.contains("exported_function_01"), "{rendered}");
    assert!(!rendered.contains("exported_function_40"), "{rendered}");
    assert!(!rendered.contains("exported_function_00"), "{rendered}");
}

#[test]
fn early_evidence_survives_thirty_files_rolling_eviction_and_finishes_last() {
    let mut opened = OpenedTracker::default();
    let mut observations = Observations::default();
    for number in 0..30 {
        let path = format!("src/module_{number:02}.rs");
        let window = OpenWindow {
            path: path.clone(),
            start: 1,
            end: 40,
        };
        let content = format!(
            "File: {path} (lines 1-40 of 80)\n\
1: /// Module {number} docs.\n\
2: pub struct Module{number};\n\
3: pub fn run_{number}() {{}}\n\
4: {}\n",
            "x".repeat(4000)
        );
        opened.record(&window, &content);
        observations.push(format_open_observation(&window, &content));
    }

    // The sliding observation window evicts the earliest read content.
    let rendered_observations = observations.render();
    assert!(rendered_observations.len() <= MAX_CONTEXT_BYTES);
    assert!(
        !rendered_observations.contains("src/module_00.rs"),
        "oldest observation must be evicted"
    );
    assert!(rendered_observations.contains("src/module_29.rs"));

    // The independent digest still shows the first path, ranges and declaration.
    let digest = opened.evidence_render();
    assert!(
        digest.len() <= MAX_EVIDENCE_DIGEST_BYTES,
        "{}",
        digest.len()
    );
    assert!(digest.contains("src/module_00.rs"), "{digest}");
    assert!(
        digest.contains("src/module_00.rs (read lines 1-40 of 80)"),
        "{digest}"
    );
    assert!(digest.contains("L2: pub struct Module0;"), "{digest}");
    assert!(digest.contains("L3: pub fn run_0() {}"), "{digest}");
    assert!(digest.contains("src/module_29.rs"), "{digest}");

    // Finish appends the digest last even when no selected files exist.
    let context = finish_context(&observations, &opened);
    assert!(context.contains("<<<EVIDENCE"), "{context}");
    assert!(context.ends_with("EVIDENCE>>>\n"), "{context}");
    let digest_start = context
        .find("Opened file evidence digest")
        .expect("digest block must be appended");
    assert!(context[digest_start..].contains("src/module_00.rs"));
    let empty_context = finish_context(&Observations::default(), &opened);
    assert!(empty_context.starts_with("Opened file evidence digest"));
    assert!(empty_context.contains("src/module_00.rs"));
    assert!(empty_context.contains("L2: pub struct Module0;"));
    assert!(empty_context.ends_with("EVIDENCE>>>\n"));

    // Exploration prompts include the digest before the opened-window summary
    // and instruct the model to ground paths and symbols in it.
    let prompt = exploration_prompt(
        &profile("lead"),
        "Catalogue existing code",
        "manifest",
        &observations,
        &opened,
        None,
    );
    assert!(prompt.contains("<<<EVIDENCE"), "{prompt}");
    assert!(prompt.contains("src/module_00.rs"), "{prompt}");
    assert!(prompt.contains("L2: pub struct Module0;"), "{prompt}");
    assert!(
        prompt.contains(
            "Ground filenames and public symbols in the opened-window summary and evidence digest"
        ),
        "{prompt}"
    );
    let digest_pos = prompt.find("<<<EVIDENCE").unwrap();
    let windows_pos = prompt.find("Opened file windows so far").unwrap();
    assert!(digest_pos < windows_pos);
}
