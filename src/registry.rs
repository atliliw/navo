//! Local agent profiles and repeatable lead/review workflows.
use crate::config::HubConfig;
use serde::{Deserialize, Serialize};
use std::collections::HashSet;
use std::path::Path;

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Profile {
    pub id: String,
    pub name: String,
    /// Runtime kind: `claude`, `codex` or `api`.
    pub engine: String,
    pub model: String,
    pub instructions: String,
    pub enabled: bool,
    /// Connection id referenced by HTTP API profiles.
    #[serde(default)]
    pub connection_id: String,
    /// Whether an HTTP API profile may generate candidate patches.
    #[serde(default)]
    pub allow_edits: bool,
}

impl Profile {
    /// Runtime identifier used in role maps, event payloads and provider
    /// dispatch. API profiles are keyed by their own stable profile id, while
    /// CLI profiles keep their engine name.
    pub fn runtime_id(&self) -> &str {
        if self.is_api() {
            &self.id
        } else {
            &self.engine
        }
    }

    /// Whether this profile is backed by an HTTP API connection.
    pub fn is_api(&self) -> bool {
        self.engine == "api"
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Workflow {
    pub id: String,
    pub name: String,
    pub lead: String,
    pub reviewer: Option<String>,
    pub brief: String,
    pub rounds: usize,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Registry {
    pub revision: u64,
    pub profiles: Vec<Profile>,
    pub workflows: Vec<Workflow>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Assignment {
    pub lead: Profile,
    pub reviewer: Option<Profile>,
    pub workflow: Option<Workflow>,
}

impl Default for Registry {
    fn default() -> Self {
        let profiles = [("claude", "Claude Code"), ("codex", "Codex")]
            .into_iter()
            .map(|(id, name)| Profile {
                id: id.into(),
                engine: id.into(),
                name: name.into(),
                model: String::new(),
                instructions: String::new(),
                enabled: true,
                connection_id: String::new(),
                allow_edits: false,
            })
            .collect();
        Self {
            revision: 0,
            profiles,
            workflows: vec![],
        }
    }
}

fn safe_id(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= 80
        && s.bytes()
            .all(|c| c.is_ascii_alphanumeric() || b"_-".contains(&c))
}

/// Return the error message when `reviewer` may not review `lead`.
///
/// A profile can never review itself. CLI profiles must also use different
/// engines so the historical Claude/Codex pairing is preserved. API profiles
/// may share a connection or protocol with another profile, but still need a
/// distinct profile identity.
fn reviewer_conflict(lead: &Profile, reviewer: &Profile) -> Option<&'static str> {
    if lead.id == reviewer.id {
        return Some("Reviewer must be a different profile");
    }
    if !lead.is_api() && !reviewer.is_api() && lead.engine == reviewer.engine {
        return Some("Reviewer must use the other engine");
    }
    None
}

impl Registry {
    pub fn load(dir: &Path) -> Result<Self, String> {
        match std::fs::read(dir.join("registry.json")) {
            Ok(bytes) => {
                let data: Self = serde_json::from_slice(&bytes).map_err(|e| e.to_string())?;
                data.validate()?;
                Ok(data)
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Self::default()),
            Err(e) => Err(e.to_string()),
        }
    }
    pub fn save(&self, dir: &Path) -> std::io::Result<()> {
        std::fs::create_dir_all(dir)?;
        let tmp = dir.join(format!(".registry-{}.tmp", uuid::Uuid::new_v4()));
        std::fs::write(&tmp, serde_json::to_vec_pretty(self)?)?;
        std::fs::rename(tmp, dir.join("registry.json"))
    }
    fn profile(&self, id: &str) -> Result<&Profile, String> {
        self.profiles
            .iter()
            .find(|p| p.id == id)
            .ok_or_else(|| format!("Unknown agent: {id}"))
    }
    pub fn validate(&self) -> Result<(), String> {
        if self.profiles.len() > 128 || self.workflows.len() > 128 {
            return Err("Too many profiles or workflows".into());
        }
        if !self.profiles.iter().any(|p| p.enabled) {
            return Err("At least one profile must remain enabled".into());
        }
        let mut ids = HashSet::new();
        let mut names = HashSet::new();
        for p in &self.profiles {
            let valid_engine = matches!(p.engine.as_str(), "claude" | "codex" | "api");
            // API profiles must carry the connection and model required to
            // dispatch a request. CLI profiles keep their optional model.
            let api_fields = !p.is_api()
                || (!p.model.is_empty()
                    && !p.connection_id.is_empty()
                    && safe_id(&p.connection_id));
            if !safe_id(&p.id)
                || !ids.insert(&p.id)
                || p.name.trim().is_empty()
                || p.name.chars().count() > 40
                || !names.insert(p.name.trim().to_lowercase())
                || !valid_engine
                || !api_fields
                || p.instructions.chars().count() > 4000
                || p.model.len() > 100
                || p.model.starts_with('-')
                || !p
                    .model
                    .bytes()
                    .all(|c| c.is_ascii_alphanumeric() || b"_.:/-".contains(&c))
            {
                return Err("Invalid or duplicate agent name, engine or model".into());
            }
        }
        for engine in ["claude", "codex"] {
            if self.profile(engine)?.engine != engine {
                return Err("Built-in engine cannot be changed".into());
            }
        }
        // An API profile id may not collide with a built-in CLI runtime name.
        // Duplicate ids already catch this through the built-in profiles, but
        // keep the invariant explicit for hand-built registries.
        for p in &self.profiles {
            if p.is_api() && (p.id == "claude" || p.id == "codex") {
                return Err("API profile id collides with a CLI runtime".into());
            }
        }
        names.clear();
        for f in &self.workflows {
            if !safe_id(&f.id)
                || !ids.insert(&f.id)
                || f.name.trim().is_empty()
                || f.name.chars().count() > 40
                || !names.insert(f.name.trim().to_lowercase())
                || f.brief.chars().count() > 4000
                || !(2..=12).contains(&f.rounds)
            {
                return Err("Invalid or duplicate workflow".into());
            }
            let lead = self.profile(&f.lead)?;
            if let Some(id) = &f.reviewer {
                let reviewer = self.profile(id)?;
                if let Some(message) = reviewer_conflict(lead, reviewer) {
                    return Err(message.into());
                }
            }
        }
        Ok(())
    }
    pub fn assign(
        &self,
        lead: &str,
        peer: bool,
        reviewer: Option<&str>,
        workflow: Option<&str>,
    ) -> Result<Assignment, String> {
        let flow = workflow
            .map(|id| {
                self.workflows
                    .iter()
                    .find(|f| f.id == id)
                    .cloned()
                    .ok_or("Unknown workflow")
            })
            .transpose()?;
        let lead = self
            .profile(flow.as_ref().map_or(lead, |f| &f.lead))?
            .clone();
        let review_id = match &flow {
            Some(f) => f.reviewer.as_deref(),
            None if peer => match reviewer {
                Some(id) => Some(id),
                None if lead.is_api() => {
                    return Err("Choose a reviewer profile for an API lead".into());
                }
                None => Some(if lead.engine == "claude" {
                    "codex"
                } else {
                    "claude"
                }),
            },
            None => None,
        };
        let reviewer = review_id.map(|id| self.profile(id).cloned()).transpose()?;
        if !lead.enabled {
            return Err("Agent disabled or reviewer uses the same engine".into());
        }
        if let Some(reviewer) = &reviewer {
            if let Some(message) = reviewer_conflict(&lead, reviewer) {
                return Err(message.into());
            }
            if !reviewer.enabled {
                return Err("Agent disabled or reviewer uses the same engine".into());
            }
        }
        Ok(Assignment {
            lead,
            reviewer,
            workflow: flow,
        })
    }
}

impl Assignment {
    pub fn configure(&self, hub: &mut HubConfig, mock: bool) {
        hub.lead_agent = self.lead.runtime_id().to_string();
        hub.reviewer_agent = self
            .reviewer
            .as_ref()
            .map(|profile| profile.runtime_id().to_string());
        hub.peer_review = self.reviewer.is_some();
        if let Some(f) = &self.workflow {
            hub.max_rounds = f.rounds;
        }
        for p in std::iter::once(&self.lead).chain(self.reviewer.iter()) {
            let runtime = p.runtime_id().to_string();
            match p.engine.as_str() {
                "api" => {
                    hub.api_profiles.insert(runtime.clone(), p.clone());
                }
                "claude" if !mock && !p.model.is_empty() => {
                    hub.claude.args.extend(["--model".into(), p.model.clone()]);
                }
                "codex" if !mock && !p.model.is_empty() => {
                    hub.codex.args.extend(["--model".into(), p.model.clone()]);
                }
                _ => {}
            }
            // Plain chats need no synthetic lead assignment. Keep any custom
            // instructions and workflow briefs selected by the user.
            if !hub.peer_review && p.instructions.trim().is_empty() && self.workflow.is_none() {
                hub.roles.remove(&runtime);
                continue;
            }
            let role = if p.id == self.lead.id {
                "lead"
            } else {
                "reviewer"
            };
            hub.roles.insert(
                runtime,
                format!(
                    "Your assignment: {} ({role}).\n{}\n{}",
                    p.name,
                    p.instructions,
                    self.workflow.as_ref().map_or("", |f| &f.brief)
                ),
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn api_profile(id: &str, connection_id: &str, allow_edits: bool) -> Profile {
        Profile {
            id: id.into(),
            name: id.into(),
            engine: "api".into(),
            model: "test-model".into(),
            instructions: "Be precise.".into(),
            enabled: true,
            connection_id: connection_id.into(),
            allow_edits,
        }
    }

    fn registry_with(profiles: Vec<Profile>, workflows: Vec<Workflow>) -> Registry {
        let mut registry = Registry::default();
        registry.profiles.extend(profiles);
        registry.workflows = workflows;
        registry
    }

    #[test]
    fn legacy_profiles_default_new_fields() {
        let profile: Profile = serde_json::from_value(serde_json::json!({
            "id": "claude",
            "name": "Claude Code",
            "engine": "claude",
            "model": "",
            "instructions": "",
            "enabled": true
        }))
        .unwrap();
        assert_eq!(profile.connection_id, "");
        assert!(!profile.allow_edits);
        assert_eq!(profile.runtime_id(), "claude");
    }

    #[test]
    fn runtime_id_uses_profile_id_for_api_and_engine_for_cli() {
        let api = api_profile("custom_agent", "conn-1", true);
        assert_eq!(api.runtime_id(), "custom_agent");
        assert!(api.is_api());
        let cli = Profile {
            id: "builder".into(),
            name: "Builder".into(),
            engine: "claude".into(),
            model: String::new(),
            instructions: String::new(),
            enabled: true,
            connection_id: String::new(),
            allow_edits: false,
        };
        assert_eq!(cli.runtime_id(), "claude");
        assert!(!cli.is_api());
    }

    #[test]
    fn api_profiles_require_model_and_connection_and_cannot_collide_with_cli() {
        let mut registry = registry_with(vec![api_profile("helper", "conn-1", false)], vec![]);
        assert!(registry.validate().is_ok());

        // Missing model.
        registry.profiles[2].model.clear();
        assert!(registry.validate().is_err());
        registry.profiles[2].model = "test-model".into();

        // Missing or malformed connection id.
        registry.profiles[2].connection_id.clear();
        assert!(registry.validate().is_err());
        registry.profiles[2].connection_id = "conn-1".into();

        // An API profile cannot take the built-in CLI ids.
        let mut collision = registry_with(
            vec![{
                let mut p = api_profile("codex", "conn-1", false);
                p.name = "Different Name".into();
                p
            }],
            vec![],
        );
        assert!(collision.validate().is_err());
        collision.profiles[2].id = "claude".into();
        assert!(collision.validate().is_err());

        // A non-API profile still may not claim an unknown engine.
        let mut unknown = registry_with(
            vec![Profile {
                id: "custom".into(),
                name: "Custom".into(),
                engine: "claude".into(),
                model: String::new(),
                instructions: String::new(),
                enabled: true,
                connection_id: String::new(),
                allow_edits: false,
            }],
            vec![],
        );
        assert!(unknown.validate().is_ok());
        unknown.profiles[2].engine = "gemini".into();
        assert!(unknown.validate().is_err());
    }

    #[test]
    fn workflows_allow_distinct_api_profiles_but_reject_self_review() {
        let profiles = vec![
            api_profile("writer", "shared", true),
            api_profile("checker", "shared", false),
        ];
        let workflow = |reviewer: &str| Workflow {
            id: "flow".into(),
            name: "Flow".into(),
            lead: "writer".into(),
            reviewer: Some(reviewer.into()),
            brief: "Review carefully".into(),
            rounds: 2,
        };
        assert!(registry_with(profiles.clone(), vec![workflow("checker")])
            .validate()
            .is_ok());
        // Same profile self-review is rejected even with an API connection.
        assert!(registry_with(profiles.clone(), vec![workflow("writer")])
            .validate()
            .is_err());
        // An API lead may also pair with a CLI reviewer.
        assert!(registry_with(profiles.clone(), vec![workflow("claude")])
            .validate()
            .is_ok());
        // CLI profiles still require the other engine.
        let cli_same_engine = Workflow {
            id: "flow".into(),
            name: "Flow".into(),
            lead: "codex".into(),
            reviewer: Some("builder".into()),
            brief: String::new(),
            rounds: 2,
        };
        let mut builder = registry_with(vec![], vec![cli_same_engine]);
        builder.profiles.push(Profile {
            id: "builder".into(),
            name: "Builder".into(),
            engine: "codex".into(),
            model: String::new(),
            instructions: String::new(),
            enabled: true,
            connection_id: String::new(),
            allow_edits: false,
        });
        assert!(builder.validate().is_err());
    }

    #[test]
    fn assign_routes_api_roles_and_rejects_same_profile_reviewer() {
        let registry = registry_with(
            vec![
                api_profile("writer", "shared", true),
                api_profile("checker", "shared", false),
            ],
            vec![],
        );
        let assignment = registry
            .assign("writer", true, Some("checker"), None)
            .unwrap();
        assert_eq!(assignment.lead.runtime_id(), "writer");
        assert_eq!(
            assignment.reviewer.as_ref().unwrap().runtime_id(),
            "checker"
        );

        // API leads need an explicit reviewer instead of defaulting to a CLI.
        assert!(registry.assign("writer", true, None, None).is_err());
        // Self-review is rejected.
        assert!(registry
            .assign("writer", true, Some("writer"), None)
            .is_err());
        // A CLI reviewer remains valid for an API lead.
        assert!(registry
            .assign("writer", true, Some("claude"), None)
            .is_ok());
        // API lead without peer review is a plain single-agent run.
        let solo = registry.assign("writer", false, None, None).unwrap();
        assert!(solo.reviewer.is_none());
    }

    #[test]
    fn configure_populates_api_profiles_roles_and_reviewer() {
        let registry = registry_with(
            vec![
                api_profile("writer", "shared", true),
                api_profile("checker", "shared", false),
            ],
            vec![],
        );
        let assignment = registry
            .assign("writer", true, Some("checker"), None)
            .unwrap();
        let mut hub = HubConfig::new(".");
        let original_claude_args = hub.claude.args.clone();
        assignment.configure(&mut hub, false);

        assert_eq!(hub.lead_agent, "writer");
        assert_eq!(hub.reviewer_agent.as_deref(), Some("checker"));
        assert!(hub.peer_review);
        assert!(hub.api_profiles.contains_key("writer"));
        assert!(hub.api_profiles.contains_key("checker"));
        assert_eq!(hub.api_profiles["writer"].connection_id, "shared");
        // API profiles never append CLI model arguments.
        assert_eq!(hub.claude.args, original_claude_args);
        assert_eq!(
            hub.codex.args,
            crate::config::AgentCliConfig::codex_default().args
        );

        // Roles are keyed by runtime id so API profiles sharing the `api`
        // engine keep distinct instructions.
        assert!(hub.roles["writer"].contains("Be precise."));
        assert!(hub.roles["checker"].contains("Be precise."));
        assert!(hub.roles["writer"].contains("(lead)"));
        assert!(hub.roles["checker"].contains("(reviewer)"));
    }

    #[test]
    fn configure_keeps_cli_behavior_unchanged() {
        let mut registry = Registry::default();
        registry.profiles.push(Profile {
            id: "builder".into(),
            name: "Builder".into(),
            engine: "claude".into(),
            model: "sonnet".into(),
            instructions: "Format code".into(),
            enabled: true,
            connection_id: String::new(),
            allow_edits: false,
        });
        let assignment = registry
            .assign("builder", true, Some("codex"), None)
            .unwrap();
        let mut hub = HubConfig::new(".");
        assignment.configure(&mut hub, false);

        assert_eq!(hub.lead_agent, "claude");
        assert_eq!(hub.reviewer_agent.as_deref(), Some("codex"));
        assert!(hub.api_profiles.is_empty());
        assert!(hub.roles["claude"].contains("Format code"));
        assert!(hub.roles["codex"].contains("(reviewer)"));
        assert!(hub
            .claude
            .args
            .ends_with(&["--model".to_string(), "sonnet".to_string()]));
    }
}
