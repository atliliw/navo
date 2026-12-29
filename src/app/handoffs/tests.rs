use super::*;
use crate::runtime::budget::{PhaseReport, RunLimits};

#[test]
fn budget_value_exposes_used_and_remaining_limits() {
    let report = BudgetReport {
        limits: RunLimits {
            max_seconds: Some(60),
            max_agent_calls: Some(3),
            max_reported_tokens: Some(1_000),
        },
        elapsed_ms: 15_000,
        calls: 1,
        reported_tokens: 400,
        missing_usage: 0,
        stop_reason: None,
        phases: vec![PhaseReport {
            phase: "implement".into(),
            elapsed_ms: 15_000,
            calls: 1,
            reported_tokens: 400,
            missing_usage: 0,
            ..PhaseReport::default()
        }],
        ..BudgetReport::default()
    };
    let value = budget_value(Some(&report));
    assert_eq!(value["limits"]["max_agent_calls"], 3);
    assert_eq!(value["remaining"]["hasLimits"], true);
    assert_eq!(value["remaining"]["seconds_ms"], 45_000);
    assert_eq!(value["remaining"]["calls"], 2);
    assert_eq!(value["remaining"]["tokens"], 600);
    assert_eq!(value["remaining"]["tokensKnown"], true);
    let empty = budget_value(None);
    assert_eq!(empty["remaining"]["hasLimits"], false);
    assert!(empty["remaining"]["calls"].is_null());
}

#[test]
fn exhausted_or_unreported_budgets_block_previews() {
    let base = BudgetReport {
        limits: RunLimits {
            max_agent_calls: Some(2),
            max_reported_tokens: Some(100),
            ..RunLimits::default()
        },
        calls: 2,
        ..BudgetReport::default()
    };
    assert!(budget_blocked(Some(&base)).unwrap().contains("call limit"));
    let tokens = BudgetReport {
        limits: RunLimits {
            max_reported_tokens: Some(100),
            ..RunLimits::default()
        },
        reported_tokens: 100,
        ..BudgetReport::default()
    };
    assert!(budget_blocked(Some(&tokens))
        .unwrap()
        .contains("token limit"));
    let missing = BudgetReport {
        limits: RunLimits {
            max_reported_tokens: Some(100),
            ..RunLimits::default()
        },
        missing_usage: 1,
        ..BudgetReport::default()
    };
    assert!(budget_blocked(Some(&missing))
        .unwrap()
        .contains("not reported"));
    // Without a token limit missing usage does not block calls.
    let unlimited = BudgetReport {
        missing_usage: 1,
        ..BudgetReport::default()
    };
    assert!(budget_blocked(Some(&unlimited)).is_none());
    let healthy = BudgetReport {
        limits: RunLimits {
            max_agent_calls: Some(2),
            ..RunLimits::default()
        },
        calls: 1,
        ..BudgetReport::default()
    };
    assert!(budget_blocked(Some(&healthy)).is_none());
}

#[test]
fn preview_warning_mentions_token_risk_and_previous_phase_cost() {
    let report = BudgetReport {
        limits: RunLimits {
            max_reported_tokens: Some(500),
            ..RunLimits::default()
        },
        reported_tokens: 100,
        phases: vec![PhaseReport {
            phase: "diagnose".into(),
            reported_tokens: 600,
            ..PhaseReport::default()
        }],
        ..BudgetReport::default()
    };
    let warning = preview_warning(Some(&report), "Codex").unwrap();
    assert!(warning.contains("Codex"));
    assert!(warning.contains("diagnose"));
    assert!(preview_warning(None, "Codex").is_none());
}

#[test]
fn preview_store_purges_expired_entries_and_caps_size() {
    fn response(id: &str) -> PreviewResponse {
        PreviewResponse {
            preview_id: id.into(),
            expires_at_ms: 0,
            profile_id: "codex".into(),
            recipient: "Codex".into(),
            purpose: "diagnose".into(),
            prompt: "prompt".into(),
            prompt_bytes: 6,
            omissions: Vec::new(),
            budget: serde_json::json!({}),
            warning: None,
            blocked: None,
            endpoint: None,
            model: None,
            protocol: None,
            connection_revision: None,
        }
    }
    let mut store = HandoffStore::default();
    store.previews.insert(
        "expired".into(),
        StoredPreview {
            response: response("expired"),
            parent_id: "p".into(),
            parent_status: SessionStatus::Failed,
            project: "ws".into(),
            workspace: "ws".into(),
            owner_id: "o".into(),
            candidate_id: "c".into(),
            candidate_fingerprint: "f".into(),
            test_digest: "d".into(),
            profile: Profile {
                id: "codex".into(),
                name: "Codex".into(),
                engine: "codex".into(),
                model: String::new(),
                instructions: String::new(),
                enabled: true,
                connection_id: String::new(),
                allow_edits: false,
            },
            registry_revision: 0,
            purpose: "diagnose".into(),
            implementer_id: "claude".into(),
            task: "task".into(),
            plan: Plan {
                suite: crate::delivery::Suite::Node,
                repairs: 0,
                check_only: false,
            },
            references: Vec::new(),
            expires_at_ms: 5,
            api: None,
        },
    );
    store.purge(10);
    assert!(store.previews.is_empty());
}

#[test]
fn implementer_defaults_to_record_then_assignment_then_engine() {
    let mut record: SessionRecord = serde_json::from_value(serde_json::json!({
        "id": "s", "task": "t", "status": "failed", "workspace": "ws",
        "created_at_ms": 1, "updated_at_ms": 1, "events": []
    }))
    .unwrap();
    record.lead_agent = "codex".into();
    assert_eq!(implementer_for(&record), "codex");
    record.implementer_id = "builder".into();
    assert_eq!(implementer_for(&record), "builder");
}

fn profile(id: &str, engine: &str) -> Profile {
    Profile {
        id: id.into(),
        name: id.into(),
        engine: engine.into(),
        model: "model-a".into(),
        instructions: String::new(),
        enabled: true,
        connection_id: String::new(),
        allow_edits: false,
    }
}

#[test]
fn execution_revalidation_rejects_expired_or_changed_bindings() {
    let stored_profile = profile("codex", "codex");
    let owner_events = vec![CollaborationEvent::TestBaseline {
        digest: "baseline-1".into(),
        files: 2,
    }];

    // Matching bindings pass.
    let bindings = ExecutionBindings {
        now: 100,
        expires_at_ms: 200,
        stored_test_digest: "baseline-1",
        owner_events: &owner_events,
        stored_registry_revision: 3,
        current_registry_revision: 3,
        stored_profile: &stored_profile,
        current_profile: Some(&stored_profile),
        references_ok: true,
    };
    assert!(validate_execution_bindings(&bindings).is_ok());

    // Expired previews are rejected even if everything else matches.
    let expired = validate_execution_bindings(&ExecutionBindings {
        now: 200,
        ..bindings
    })
    .unwrap_err();
    assert!(expired.contains("expired"));

    // A changed original test baseline is rejected.
    let baseline = validate_execution_bindings(&ExecutionBindings {
        stored_test_digest: "baseline-2",
        ..bindings
    })
    .unwrap_err();
    assert!(baseline.contains("baseline"));

    // A registry revision change rejects even when the target profile still
    // matches, so a previewed profile cannot run against edited configuration.
    let revision = validate_execution_bindings(&ExecutionBindings {
        current_registry_revision: 4,
        ..bindings
    })
    .unwrap_err();
    assert!(revision.contains("configuration"), "{revision}");

    // Missing, disabled or edited profiles require a new preview.
    let missing = validate_execution_bindings(&ExecutionBindings {
        current_profile: None,
        ..bindings
    })
    .unwrap_err();
    assert!(missing.contains("configuration"));
    let mut disabled = stored_profile.clone();
    disabled.enabled = false;
    assert!(validate_execution_bindings(&ExecutionBindings {
        current_profile: Some(&disabled),
        ..bindings
    })
    .is_err());
    let mut changed = stored_profile.clone();
    changed.model = "model-b".into();
    assert!(validate_execution_bindings(&ExecutionBindings {
        current_profile: Some(&changed),
        ..bindings
    })
    .is_err());

    // A selected reference that is no longer valid is rejected.
    let references = validate_execution_bindings(&ExecutionBindings {
        references_ok: false,
        ..bindings
    })
    .unwrap_err();
    assert!(references.contains("reference"));
}

fn state_for(root: &Path) -> DesktopState {
    let workspace = root.join("workspace");
    let data_dir = root.join("data");
    std::fs::create_dir_all(&workspace).unwrap();
    std::fs::create_dir_all(&data_dir).unwrap();
    let hub = crate::config::HubConfig::new(&workspace);
    let sessions = crate::app::SessionStore::load(data_dir.clone());
    DesktopState {
        hub,
        data_dir,
        mock: true,
        sessions,
    }
}

#[test]
fn references_must_still_be_completed_turns_in_the_same_workspace() {
    let root = tempfile::tempdir().unwrap();
    let state = state_for(root.path());
    let workspace = state.hub.workspace.display().to_string();
    let mut record: SessionRecord = serde_json::from_value(serde_json::json!({
        "id": "ref-1", "task": "t", "status": "completed", "workspace": workspace,
        "output": "answer", "created_at_ms": 1, "updated_at_ms": 1, "events": []
    }))
    .unwrap();
    let (stop, _stop_rx) = tokio::sync::oneshot::channel();
    state.sessions.append(&mut record, stop).unwrap();
    let reference: Excerpt = serde_json::from_value(serde_json::json!({
        "id": "ref-1", "part": 0, "title": "t", "agent": "Codex",
        "engine": "codex", "updated_at_ms": 1, "text": "answer", "truncated": false
    }))
    .unwrap();
    let missing: Excerpt = serde_json::from_value(serde_json::json!({
        "id": "ref-missing", "part": 0, "title": "t", "agent": "Codex",
        "engine": "codex", "updated_at_ms": 1, "text": "answer", "truncated": false
    }))
    .unwrap();
    assert!(references_valid(&state, &[], &workspace));
    assert!(references_valid(
        &state,
        std::slice::from_ref(&reference),
        &workspace
    ));
    assert!(!references_valid(&state, &[missing], &workspace));
    assert!(!references_valid(
        &state,
        &[reference],
        "C:/some-other-workspace"
    ));
}

#[test]
fn real_mode_diagnostician_defaults_to_enabled_claude_even_for_claude_implementer() {
    let registry = Registry::default();
    let owner: SessionRecord = serde_json::from_value(serde_json::json!({
        "id": "s", "task": "t", "status": "failed", "workspace": "ws",
        "created_at_ms": 1, "updated_at_ms": 1, "events": []
    }))
    .unwrap();
    // Real diagnosis can only be enforced through tool-free Claude Code, so
    // even a Claude implementer keeps an enabled Claude diagnostician.
    assert_eq!(
        default_diagnostician(&registry, "claude", &owner, false),
        "claude"
    );
    // Mock mode preserves the historical other-engine fallback.
    assert_eq!(
        default_diagnostician(&registry, "claude", &owner, true),
        "codex"
    );
    // A disabled built-in Claude is skipped for another enabled Claude profile.
    let mut registry = Registry::default();
    for item in &mut registry.profiles {
        if item.id == "claude" {
            item.enabled = false;
        }
    }
    registry.profiles.push(profile("claude-alt", "claude"));
    assert_eq!(
        default_diagnostician(&registry, "codex", &owner, false),
        "claude-alt"
    );
    // With every Claude profile disabled the fallback fails closed to the
    // built-in id so preview blocks instead of silently choosing Codex.
    registry.profiles.retain(|item| item.id != "claude-alt");
    assert_eq!(
        default_diagnostician(&registry, "codex", &owner, false),
        "claude"
    );
}

#[test]
fn child_budget_snapshot_survives_cancellation_before_budget_starts() {
    let snapshot = BudgetReport {
        limits: RunLimits {
            max_agent_calls: Some(3),
            ..RunLimits::default()
        },
        calls: 1,
        reported_tokens: 120,
        ..BudgetReport::default()
    };
    let mut parent: SessionRecord = serde_json::from_value(serde_json::json!({
        "id": "p", "task": "t", "status": "failed", "workspace": "ws",
        "created_at_ms": 1, "updated_at_ms": 1, "events": []
    }))
    .unwrap();
    parent.budget = Some(snapshot.clone());
    assert_eq!(child_initial_budget(&parent), Some(snapshot.clone()));
    // Cancellation or revalidation failure before the child budget begins
    // keeps the inherited parent snapshot instead of clearing it.
    assert_eq!(
        merge_child_budget(None, Some(snapshot.clone())),
        Some(snapshot.clone())
    );
    // Once the child has a budget report, that report becomes authoritative.
    let next = BudgetReport {
        calls: 2,
        ..snapshot.clone()
    };
    assert_eq!(
        merge_child_budget(Some(next.clone()), Some(snapshot)),
        Some(next)
    );
    assert_eq!(merge_child_budget(None, None), None);
}

#[test]
fn cancelled_diagnosis_allows_explicit_repair_only_when_budget_is_safe() {
    let mut diagnosis: SessionRecord = serde_json::from_value(serde_json::json!({
        "id": "diag", "task": "t", "status": "cancelled", "workspace": "ws",
        "created_at_ms": 1, "updated_at_ms": 1, "events": []
    }))
    .unwrap();
    diagnosis.purpose = Some("diagnose".into());
    diagnosis.isolate = true;
    diagnosis.delivery = Some(Plan {
        suite: crate::delivery::Suite::Node,
        repairs: 0,
        check_only: false,
    });
    assert!(repair_source_allowed(&diagnosis));
    // Reported usage within limits is safe to continue on the same candidate.
    diagnosis.budget = Some(BudgetReport {
        limits: RunLimits {
            max_agent_calls: Some(4),
            max_reported_tokens: Some(1_000),
            ..RunLimits::default()
        },
        calls: 1,
        reported_tokens: 200,
        stop_reason: Some("cancelled".into()),
        ..BudgetReport::default()
    });
    assert!(budget_blocked(diagnosis.budget.as_ref()).is_none());
    // Missing usage under a token limit is unsafe and blocks repair.
    diagnosis.budget = Some(BudgetReport {
        limits: RunLimits {
            max_reported_tokens: Some(1_000),
            ..RunLimits::default()
        },
        calls: 1,
        missing_usage: 1,
        ..BudgetReport::default()
    });
    assert!(budget_blocked(diagnosis.budget.as_ref()).is_some());
    // A cancelled ordinary chat is not a repair source.
    diagnosis.purpose = None;
    assert!(!repair_source_allowed(&diagnosis));
    // A completed diagnosis remains a valid repair source.
    diagnosis.purpose = Some("diagnose".into());
    diagnosis.status = SessionStatus::Completed;
    assert!(repair_source_allowed(&diagnosis));
}

#[test]
fn interrupted_candidate_run_blocks_handoff_with_actionable_reason() {
    let root = tempfile::tempdir().unwrap();
    let state = state_for(root.path());
    let workspace = state.hub.workspace.display().to_string();
    let mut owner: SessionRecord = serde_json::from_value(serde_json::json!({
        "id": "owner", "task": "t", "status": "failed", "workspace": workspace,
        "error": "delivery failed", "created_at_ms": 1, "updated_at_ms": 1, "events": []
    }))
    .unwrap();
    owner.candidate_id = "cand-1".into();
    owner.isolate = true;
    let (stop, _rx) = tokio::sync::oneshot::channel();
    state.sessions.append(&mut owner, stop).unwrap();

    let mut interrupted: SessionRecord = serde_json::from_value(serde_json::json!({
        "id": "diag-interrupted", "task": "t", "status": "failed",
        "workspace": workspace, "error": INTERRUPTED_ERROR,
        "parent_id": "owner", "purpose": "diagnose",
        "created_at_ms": 2, "updated_at_ms": 2, "events": []
    }))
    .unwrap();
    interrupted.candidate_id = "cand-1".into();
    let (stop, _rx) = tokio::sync::oneshot::channel();
    state.sessions.append(&mut interrupted, stop).unwrap();

    let seeds = candidate_chain_seeds(&state, "owner", "owner");
    let reason = interrupted_charge_block(&state, &workspace, "cand-1", &seeds).unwrap();
    assert!(reason.contains("interrupted"), "{reason}");
    assert!(reason.contains("uncertain"), "{reason}");
    assert!(reason.contains("budget"), "{reason}");
    assert!(reason.contains("start a new task"), "{reason}");
    // Other candidates and other workspaces are not blocked by this run.
    assert!(
        interrupted_charge_block(&state, &workspace, "cand-2", &["owner".to_string()]).is_none()
    );
    assert!(interrupted_charge_block(&state, "other-workspace", "cand-1", &seeds).is_none());
    // An ordinary failed run without the interruption marker does not block.
    let (stop, _rx) = tokio::sync::oneshot::channel();
    let mut ordinary = interrupted.clone();
    ordinary.id = "ordinary-failed".into();
    ordinary.parent_id = None;
    ordinary.purpose = None;
    ordinary.error = Some("Tests failed".into());
    state.sessions.append(&mut ordinary, stop).unwrap();
    assert!(interrupted_charge_block(
        &state,
        &workspace,
        "cand-3",
        &["ordinary-failed".to_string()]
    )
    .is_none());
}

fn approved(path: &str, content: &str) -> ApprovedFile {
    ApprovedFile {
        path: path.into(),
        sha256: "hash".into(),
        content: content.into(),
    }
}

fn base_prompt() -> HandoffPrompt {
    HandoffPrompt {
        prompt: "# Confirmed repair handoff\n\nBase evidence".into(),
        prompt_bytes: 38,
        omissions: vec!["base omission".into()],
        blocked: None,
        content_digest: "digest".into(),
    }
}

#[test]
fn api_repair_prompt_appends_exact_approved_file_text() {
    let content = "exports.fee = n => n > 100 ? 0 : 5;\n";
    let (prompt, omissions) =
        api_repair_prompt(&base_prompt(), &[approved("shipping.cjs", content)]).unwrap();
    assert!(prompt.contains("# Confirmed repair handoff"));
    assert!(prompt.contains(content));
    assert!(prompt.contains("shipping.cjs"));
    assert!(prompt.contains("edits"), "{prompt}");
    assert!(prompt.contains("before"), "{prompt}");
    assert!(omissions.iter().any(|note| note.contains("verbatim")));
    assert!(omissions.iter().any(|note| note == "base omission"));
}

#[test]
fn api_repair_prompt_rejects_credentials_and_oversized_prompts() {
    let base = base_prompt();
    let secret = "const api_key = \"sk-secretvalue1234567890\";\n";
    let error = api_repair_prompt(&base, &[approved("config.js", secret)]).unwrap_err();
    assert!(error.contains("credentials"), "{error}");

    let big = "x".repeat(context::MAX_PROMPT_BYTES + 32);
    let error = api_repair_prompt(&base, &[approved("big.txt", &big)]).unwrap_err();
    assert!(error.contains("byte preview limit"), "{error}");

    let mut blocked = base_prompt();
    blocked.blocked = Some("too large".into());
    let error = api_repair_prompt(&blocked, &[approved("a.js", "safe")]).unwrap_err();
    assert!(error.contains("preview size limit"), "{error}");
}

fn connection(revision: u64) -> crate::connections::Connection {
    crate::connections::Connection {
        id: "conn-1".into(),
        name: "Gateway".into(),
        base_url: "https://gateway.example/v1".into(),
        endpoint: "https://gateway.example/v1/chat/completions".into(),
        protocol: "openai_chat".into(),
        auth_mode: "bearer".into(),
        enabled: true,
        stream: true,
        has_key: true,
        revision,
    }
}

fn api_binding() -> ApiBinding {
    ApiBinding {
        connection_id: "conn-1".into(),
        connection_revision: 2,
        endpoint: "https://gateway.example/v1/chat/completions".into(),
        protocol: "openai_chat".into(),
        model: "model-a".into(),
        files: Vec::new(),
    }
}

#[test]
fn connection_problem_pins_revision_endpoint_protocol_and_secret() {
    let binding = api_binding();
    let conn = connection(2);
    assert!(connection_problem(&binding, &conn, true).is_none());

    let mut disabled = conn.clone();
    disabled.enabled = false;
    assert!(connection_problem(&binding, &disabled, true)
        .unwrap()
        .contains("disabled"));

    let stale = connection(3);
    assert!(connection_problem(&binding, &stale, true)
        .unwrap()
        .contains("changed"));

    let mut moved = conn.clone();
    moved.endpoint = "https://other.example/v1/chat/completions".into();
    assert!(connection_problem(&binding, &moved, true)
        .unwrap()
        .contains("changed"));

    let mut other_protocol = conn.clone();
    other_protocol.protocol = "anthropic_messages".into();
    assert!(connection_problem(&binding, &other_protocol, true)
        .unwrap()
        .contains("changed"));

    let mut other_id = conn.clone();
    other_id.id = "conn-2".into();
    assert!(connection_problem(&binding, &other_id, true)
        .unwrap()
        .contains("changed"));

    assert!(connection_problem(&binding, &conn, false)
        .unwrap()
        .contains("credentials"));
    let mut no_auth = conn.clone();
    no_auth.auth_mode = "none".into();
    assert!(connection_problem(&binding, &no_auth, false).is_none());

    let mut unsupported = conn.clone();
    unsupported.protocol = "custom".into();
    let mut unsupported_binding = binding.clone();
    unsupported_binding.protocol = "custom".into();
    assert!(connection_problem(&unsupported_binding, &unsupported, true)
        .unwrap()
        .contains("not supported"));
}

#[test]
fn approved_files_match_detects_path_hash_and_content_changes() {
    let stored = vec![approved("shipping.cjs", "one")];
    assert!(approved_files_match(
        &stored,
        &[approved("shipping.cjs", "one")]
    ));
    assert!(!approved_files_match(
        &stored,
        &[approved("shipping.cjs", "two")]
    ));
    assert!(!approved_files_match(
        &stored,
        &[approved("other.cjs", "one")]
    ));
    let mut changed_hash = approved("shipping.cjs", "one");
    changed_hash.sha256 = "different".into();
    assert!(!approved_files_match(&stored, &[changed_hash]));
    assert!(!approved_files_match(&stored, &[]));
}

#[test]
fn api_binding_validation_rejects_read_only_repairs_before_io() {
    let root = tempfile::tempdir().unwrap();
    let state = state_for(root.path());
    let owner: SessionRecord = serde_json::from_value(serde_json::json!({
        "id": "owner", "task": "t", "status": "failed", "workspace": "ws",
        "created_at_ms": 1, "updated_at_ms": 1, "events": []
    }))
    .unwrap();
    let mut agent = profile("api-agent", "api");
    agent.connection_id = "conn-1".into();
    agent.model = "model-a".into();
    let mut binding = api_binding();
    binding.files = vec![approved("shipping.cjs", "x")];

    let error = validate_api_binding(&state, &owner, &agent, "repair", &binding).unwrap_err();
    assert!(error.contains("read-only"), "{error}");

    agent.allow_edits = true;
    let diagnosis_binding = ApiBinding {
        files: Vec::new(),
        ..binding.clone()
    };
    let error = validate_api_binding(&state, &owner, &agent, "diagnose", &binding).unwrap_err();
    assert!(error.contains("diagnosis"), "{error}");

    let error =
        validate_api_binding(&state, &owner, &agent, "diagnose", &diagnosis_binding).unwrap_err();
    assert!(error.contains("connection"), "{error}");
}

#[test]
fn apply_api_hub_sets_data_dir_files_and_pinned_revision() {
    let root = tempfile::tempdir().unwrap();
    let state = state_for(root.path());
    let mut hub = state.hub.clone();
    let mut api = api_binding();
    api.files = vec![approved("shipping.cjs", "x")];
    apply_api_hub(&mut hub, &state.data_dir, Some(&api));
    assert_eq!(hub.data_dir, state.data_dir);
    assert_eq!(hub.api_files.len(), 1);
    assert_eq!(hub.api_files[0].path, "shipping.cjs");
    assert_eq!(hub.connection_revisions.get("conn-1"), Some(&2));

    apply_api_hub(&mut hub, &state.data_dir, None);
    assert!(hub.api_files.is_empty());
    assert!(hub.connection_revisions.is_empty());
    assert_eq!(hub.data_dir, state.data_dir);
}
