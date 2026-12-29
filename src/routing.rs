//! Side-effect-free agent recommendation for verified deliveries.
//!
//! Ordering only filters enabled profiles and available executables, then
//! compares comparable acceptance history for the same runner and role.
//! Role validation and manual overrides still happen in `Registry::assign`.

use std::cmp::Ordering;

use serde::{Deserialize, Serialize};

use crate::delivery::Suite;
use crate::registry::Profile;

/// Comparable runs required before historical metrics outrank the default.
pub const MIN_SAMPLES: usize = 5;

/// Role a profile would play in a verified delivery.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Role {
    Lead,
    Reviewer,
}

/// One finished verified delivery used as routing evidence.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Sample {
    /// Profile that performed the role.
    pub profile: String,
    /// Role performed in the delivery.
    pub role: Role,
    /// Test runner used by the delivery.
    pub suite: Suite,
    /// Whether the final acceptance result passed.
    pub accepted: bool,
    /// End-to-end execution time in milliseconds.
    pub duration_ms: u64,
    /// Reported tokens when both CLI usage and the meter were available.
    pub reported_tokens: Option<u64>,
}

/// Selected profile and the evidence behind the selection.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Recommendation {
    /// Recommended profile identifier.
    pub agent: String,
    /// Short human-readable explanation.
    pub reason: String,
    /// Number of comparable samples used for the selected profile.
    pub samples: usize,
}

#[derive(Default)]
struct Stats {
    total: usize,
    accepted: usize,
    durations: Vec<u64>,
    tokens: Vec<u64>,
}

impl Stats {
    fn from_samples(profile: &str, suite: Suite, samples: &[Sample]) -> Self {
        let mut stats = Self::default();
        for sample in samples {
            if sample.profile != profile || sample.suite != suite || sample.role != Role::Lead {
                continue;
            }
            stats.total += 1;
            stats.accepted += usize::from(sample.accepted);
            stats.durations.push(sample.duration_ms);
            if let Some(tokens) = sample.reported_tokens {
                stats.tokens.push(tokens);
            }
        }
        stats
    }

    fn median(values: &mut [u64]) -> u64 {
        if values.is_empty() {
            return 0;
        }
        values.sort_unstable();
        let mid = values.len() / 2;
        if values.len().is_multiple_of(2) {
            ((values[mid - 1] as u128 + values[mid] as u128) / 2) as u64
        } else {
            values[mid]
        }
    }

    fn median_duration(&self) -> u64 {
        let mut values = self.durations.clone();
        Self::median(&mut values)
    }

    fn median_tokens(&self) -> Option<u64> {
        if self.tokens.is_empty() {
            return None;
        }
        let mut values = self.tokens.clone();
        Some(Self::median(&mut values))
    }

    /// Compare usage-reporting coverage without floating point rounding.
    fn comparable_coverage(&self, other: &Stats) -> bool {
        self.tokens.len() * other.total == other.tokens.len() * self.total
    }

    fn compare(&self, other: &Stats) -> Ordering {
        // Higher acceptance rate first.
        let left = self.accepted * other.total;
        let right = other.accepted * self.total;
        let by_rate = right.cmp(&left);
        if by_rate != Ordering::Equal {
            return by_rate;
        }
        let by_duration = self.median_duration().cmp(&other.median_duration());
        if by_duration != Ordering::Equal {
            return by_duration;
        }
        if self.comparable_coverage(other) {
            if let (Some(a), Some(b)) = (self.median_tokens(), other.median_tokens()) {
                let by_usage = a.cmp(&b);
                if by_usage != Ordering::Equal {
                    return by_usage;
                }
            }
        }
        Ordering::Equal
    }
}

fn is_default(profile: &Profile, default_lead: &str) -> bool {
    profile.id == default_lead || profile.engine == default_lead
}

fn preferred_default<'a>(eligible: &[&'a Profile], default_lead: &str) -> Option<&'a Profile> {
    if let Some(exact) = eligible.iter().copied().find(|p| p.id == default_lead) {
        return Some(exact);
    }
    if let Some(same_engine) = eligible
        .iter()
        .copied()
        .filter(|p| p.engine == default_lead)
        .min_by(|a, b| a.id.cmp(&b.id))
    {
        return Some(same_engine);
    }
    eligible.iter().copied().min_by(|a, b| a.id.cmp(&b.id))
}

/// Rank enabled, available profiles for the lead role on `suite`.
///
/// When no candidate has at least [`MIN_SAMPLES`] comparable runs, the
/// available default profile wins and the reason states that evidence is
/// limited. Manual selection is never overridden by this function.
pub fn recommend(
    profiles: &[Profile],
    default_lead: &str,
    is_available: impl Fn(&Profile) -> bool,
    suite: Suite,
    samples: &[Sample],
) -> Recommendation {
    let eligible: Vec<&Profile> = profiles
        .iter()
        .filter(|p| p.enabled && is_available(p))
        .collect();
    if eligible.is_empty() {
        return Recommendation {
            agent: default_lead.to_owned(),
            reason: "No enabled agent CLI is available.".into(),
            samples: 0,
        };
    }

    let stats_of = |profile: &Profile| Stats::from_samples(&profile.id, suite, samples);
    let mut sufficient: Vec<(&Profile, Stats)> = eligible
        .iter()
        .map(|&profile| (profile, stats_of(profile)))
        .filter(|(_, stats)| stats.total >= MIN_SAMPLES)
        .collect();
    sufficient.sort_by(|(a_profile, a), (b_profile, b)| {
        a.compare(b).then_with(|| a_profile.id.cmp(&b_profile.id))
    });

    if let Some((best, stats)) = sufficient.first() {
        return Recommendation {
            agent: best.id.clone(),
            reason: format!(
                "{}/{} accepted runs; median {} ms across {} comparable samples.",
                stats.accepted,
                stats.total,
                stats.median_duration(),
                stats.total
            ),
            samples: stats.total,
        };
    }

    let default = preferred_default(&eligible, default_lead).expect("eligible is non-empty");
    let stats = stats_of(default);
    let exact_default = is_default(default, default_lead);
    let reason = if !exact_default {
        format!(
            "Default agent is unavailable; selected {} with {} comparable sample(s), fewer than {MIN_SAMPLES} needed to rank.",
            default.id, stats.total
        )
    } else {
        format!(
            "Default agent selected: {} comparable sample(s), fewer than {MIN_SAMPLES} needed to rank.",
            stats.total
        )
    };
    Recommendation {
        agent: default.id.clone(),
        reason,
        samples: stats.total,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn profile(id: &str, engine: &str, enabled: bool) -> Profile {
        Profile {
            id: id.into(),
            name: id.into(),
            engine: engine.into(),
            model: String::new(),
            instructions: String::new(),
            enabled,
            connection_id: String::new(),
            allow_edits: false,
        }
    }

    fn sample(
        profile: &str,
        accepted: bool,
        duration_ms: u64,
        reported_tokens: Option<u64>,
    ) -> Sample {
        Sample {
            profile: profile.into(),
            role: Role::Lead,
            suite: Suite::Node,
            accepted,
            duration_ms,
            reported_tokens,
        }
    }

    #[test]
    fn filters_disabled_and_unavailable_and_falls_back_to_default() {
        let profiles = [
            profile("claude", "claude", true),
            profile("codex", "codex", true),
            profile("off", "claude", false),
        ];
        let recommendation = recommend(
            &profiles,
            "claude",
            |p| p.engine == "codex" || p.id == "claude",
            Suite::Node,
            &[],
        );
        assert_eq!(recommendation.agent, "claude");
        assert_eq!(recommendation.samples, 0);
        assert!(recommendation.reason.contains("fewer than 5"));

        let only_codex = recommend(
            &profiles,
            "claude",
            |p| p.engine == "codex",
            Suite::Node,
            &[],
        );
        assert_eq!(only_codex.agent, "codex");
        assert!(only_codex.reason.contains("unavailable"));

        let disabled = recommend(
            &[profile("off", "claude", false)],
            "claude",
            |_| true,
            Suite::Node,
            &[],
        );
        assert_eq!(disabled.agent, "claude");
        assert!(disabled.reason.contains("No enabled"));
    }

    #[test]
    fn insufficient_samples_prefer_default_without_ranking() {
        let profiles = [
            profile("claude", "claude", true),
            profile("codex", "codex", true),
        ];
        // Codex has a perfect but tiny record; it is not enough evidence.
        let samples: Vec<_> = (0..4).map(|_| sample("codex", true, 10, None)).collect();
        let recommendation = recommend(&profiles, "claude", |_| true, Suite::Node, &samples);
        assert_eq!(recommendation.agent, "claude");
        assert_eq!(recommendation.samples, 0);
        assert!(recommendation.reason.contains("fewer than 5"));
    }

    #[test]
    fn ranks_sufficient_history_by_rate_then_median_duration_then_id() {
        let profiles = [
            profile("claude", "claude", true),
            profile("codex", "codex", true),
        ];
        let mut samples = Vec::new();
        for (accepted, duration) in [
            (true, 100),
            (true, 300),
            (false, 100),
            (true, 100),
            (true, 100),
        ] {
            samples.push(sample("claude", accepted, duration, None));
        }
        for (accepted, duration) in [
            (true, 200),
            (true, 200),
            (false, 200),
            (true, 200),
            (true, 200),
        ] {
            samples.push(sample("codex", accepted, duration, None));
        }
        let recommendation = recommend(&profiles, "codex", |_| true, Suite::Node, &samples);
        assert_eq!(recommendation.agent, "claude");
        assert_eq!(recommendation.samples, 5);
        assert!(recommendation.reason.contains("4/5"));
        assert!(recommendation.reason.contains("median 100 ms"));

        // Equal rate and median: the stable profile ID breaks the tie.
        let tied = [
            sample("claude", true, 100, None),
            sample("claude", true, 100, None),
            sample("claude", true, 100, None),
            sample("claude", true, 100, None),
            sample("claude", true, 100, None),
            sample("codex", true, 100, None),
            sample("codex", true, 100, None),
            sample("codex", true, 100, None),
            sample("codex", true, 100, None),
            sample("codex", true, 100, None),
        ];
        assert_eq!(
            recommend(&profiles, "codex", |_| true, Suite::Node, &tied).agent,
            "claude"
        );
    }

    #[test]
    fn usage_only_breaks_ties_when_reporting_coverage_is_comparable() {
        let profiles = [
            profile("claude", "claude", true),
            profile("codex", "codex", true),
        ];
        let mut samples = Vec::new();
        // Both cover 4/5 samples: codex reports fewer tokens and wins.
        for tokens in [Some(1000), Some(1000), Some(1000), Some(1000), None] {
            samples.push(sample("claude", true, 100, tokens));
        }
        for tokens in [Some(500), Some(500), Some(500), Some(500), None] {
            samples.push(sample("codex", true, 100, tokens));
        }
        assert_eq!(
            recommend(&profiles, "claude", |_| true, Suite::Node, &samples).agent,
            "codex"
        );

        // 5/5 versus 4/5 coverage is not comparable; the ID order decides.
        let uneven = [
            sample("claude", true, 100, Some(1)),
            sample("claude", true, 100, Some(1)),
            sample("claude", true, 100, Some(1)),
            sample("claude", true, 100, Some(1)),
            sample("claude", true, 100, Some(1)),
            sample("codex", true, 100, Some(999)),
            sample("codex", true, 100, Some(999)),
            sample("codex", true, 100, Some(999)),
            sample("codex", true, 100, Some(999)),
            sample("codex", true, 100, None),
        ];
        assert_eq!(
            recommend(&profiles, "codex", |_| true, Suite::Node, &uneven).agent,
            "claude"
        );
    }

    #[test]
    fn ignores_other_suites_roles_and_unrelated_profiles() {
        let profiles = [
            profile("claude", "claude", true),
            profile("builder", "claude", true),
        ];
        let mut samples: Vec<_> = (0..5).map(|_| sample("claude", false, 10, None)).collect();
        for n in 0..5 {
            let mut other = sample("claude", true, 5, None);
            other.suite = Suite::Python;
            samples.push(other);
            let mut review = sample("claude", true, 5, None);
            review.role = Role::Reviewer;
            samples.push(review);
            let mut foreign = sample("builder", true, 5, None);
            foreign.duration_ms = n;
            samples.push(foreign);
        }
        let recommendation = recommend(&profiles, "claude", |_| true, Suite::Node, &samples);
        assert_eq!(recommendation.agent, "builder");
        assert_eq!(recommendation.samples, 5);
        let claude_only = recommend(&profiles[..1], "builder", |_| true, Suite::Node, &samples);
        assert_eq!(claude_only.samples, 5);
    }
}
