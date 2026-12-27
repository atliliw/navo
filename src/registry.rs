//! Local agent profiles and repeatable lead/review workflows.
use crate::config::HubConfig;
use serde::{Deserialize, Serialize};
use std::collections::HashSet;
use std::path::Path;

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Profile {
    pub id: String,
    pub name: String,
    pub engine: String,
    pub model: String,
    pub instructions: String,
    pub enabled: bool,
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
            if !safe_id(&p.id)
                || !ids.insert(&p.id)
                || p.name.trim().is_empty()
                || p.name.chars().count() > 40
                || !names.insert(p.name.trim().to_lowercase())
                || !matches!(p.engine.as_str(), "claude" | "codex")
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
                if self.profile(id)?.engine == lead.engine {
                    return Err("Reviewer must use the other engine".into());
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
        let other = if lead.engine == "claude" {
            "codex"
        } else {
            "claude"
        };
        let review_id = match &flow {
            Some(f) => f.reviewer.as_deref(),
            None if peer => Some(reviewer.unwrap_or(other)),
            None => None,
        };
        let reviewer = review_id.map(|id| self.profile(id).cloned()).transpose()?;
        if !lead.enabled
            || reviewer
                .as_ref()
                .is_some_and(|p| !p.enabled || p.engine == lead.engine)
        {
            return Err("Agent disabled or reviewer uses the same engine".into());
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
        hub.lead_agent = self.lead.engine.clone();
        hub.peer_review = self.reviewer.is_some();
        if let Some(f) = &self.workflow {
            hub.max_rounds = f.rounds;
        }
        for p in std::iter::once(&self.lead).chain(self.reviewer.iter()) {
            let cli = if p.engine == "claude" {
                &mut hub.claude
            } else {
                &mut hub.codex
            };
            if !mock && !p.model.is_empty() {
                cli.args.extend(["--model".into(), p.model.clone()]);
            }
            // Plain chats need no synthetic lead assignment. Keep any custom
            // instructions and workflow briefs selected by the user.
            if !hub.peer_review && p.instructions.trim().is_empty() && self.workflow.is_none() {
                hub.roles.remove(&p.engine);
                continue;
            }
            let role = if p.id == self.lead.id {
                "lead"
            } else {
                "reviewer"
            };
            hub.roles.insert(
                p.engine.clone(),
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
