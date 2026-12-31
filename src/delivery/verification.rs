//! Task-local verification context and proof gates for targeted/regression
//! verification.
//!
//! The desktop execution path wraps a verified delivery and the workspace
//! evidence recorder in [`scope`] for plans that carry a
//! [`VerificationSpec`]. Delivery code reads the active specification to use
//! exact test targets instead of the broad legacy command, and publishes the
//! resulting [`VerificationReport`] for the workspace journal. Callers outside
//! that scope keep the original legacy behavior unchanged.

use std::future::Future;
use std::path::Path;
use std::sync::Mutex;

use anyhow::{bail, Result};

use super::regression::VerificationReport;
use super::targets::{self, VerificationSpec};

struct VerificationContext {
    spec: VerificationSpec,
    report: Mutex<Option<VerificationReport>>,
}

tokio::task_local! {
    static VERIFICATION_CONTEXT: VerificationContext;
}

/// Run `future` with an active verification specification and a mutable report
/// slot. The report is read by the workspace recorder inside the same scope.
pub async fn scope<F: Future>(spec: VerificationSpec, future: F) -> F::Output {
    VERIFICATION_CONTEXT
        .scope(
            VerificationContext {
                spec,
                report: Mutex::new(None),
            },
            future,
        )
        .await
}

/// Specification active in the current task, if any.
pub fn current_spec() -> Option<VerificationSpec> {
    VERIFICATION_CONTEXT
        .try_with(|context| context.spec.clone())
        .ok()
}

/// Latest verification report published in the current task, if any.
pub fn current_report() -> Option<VerificationReport> {
    VERIFICATION_CONTEXT
        .try_with(|context| {
            context
                .report
                .lock()
                .unwrap_or_else(|error| error.into_inner())
                .clone()
        })
        .ok()
        .flatten()
}

/// Publish (or replace) the verification report for the current task.
/// Returns false when no verification scope is active.
pub fn set_report(report: VerificationReport) -> bool {
    VERIFICATION_CONTEXT
        .try_with(|context| {
            *context
                .report
                .lock()
                .unwrap_or_else(|error| error.into_inner()) = Some(report);
        })
        .is_ok()
}

/// Drop a previous attempt's report before a fresh verification attempt.
pub fn clear_report() {
    let _ = VERIFICATION_CONTEXT.try_with(|context| {
        *context
            .report
            .lock()
            .unwrap_or_else(|error| error.into_inner()) = None;
    });
}

/// Stop before launching a test run when the volume has too little free space.
pub fn ensure_free_space(path: &Path) -> Result<()> {
    if let Some(available) = targets::free_bytes(path) {
        if available < targets::MIN_FREE_BYTES {
            bail!(
                "Not enough free disk space to run verification tests ({} bytes available)",
                available
            );
        }
    }
    Ok(())
}

/// Why a verification report does not allow accepting the candidate.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum VerificationGap {
    /// Required verification evidence is absent.
    Missing(String),
    /// Real candidate test failure; a repair attempt may address it.
    NeedsRepair(String),
    /// The outcome cannot be repaired or does not satisfy the approved policy.
    Blocked(String),
}

impl VerificationGap {
    pub fn message(&self) -> &str {
        match self {
            Self::Missing(message) | Self::NeedsRepair(message) | Self::Blocked(message) => message,
        }
    }

    pub fn is_blocked(&self) -> bool {
        matches!(self, Self::Blocked(_) | Self::Missing(_))
    }
}

/// Check whether the report satisfies the required specification and protects
/// the candidate. Missing evidence is always a blocking gap.
pub fn proof_gap(
    spec: &VerificationSpec,
    report: Option<&VerificationReport>,
) -> Option<VerificationGap> {
    let Some(report) = report else {
        return Some(VerificationGap::Missing(
            "Required verification evidence is missing".to_owned(),
        ));
    };
    if report.spec != *spec {
        return Some(VerificationGap::Blocked(
            "Verification evidence does not match the approved plan".to_owned(),
        ));
    }
    if spec.regression.is_some() {
        return match report.outcome.as_str() {
            "fixed" => {
                if report.protected_passed
                    && report.before == "assertion_failed"
                    && report.after == "passed"
                {
                    None
                } else if !report.protected_passed {
                    Some(VerificationGap::NeedsRepair(
                        "Protected tests did not pass for this candidate".to_owned(),
                    ))
                } else {
                    Some(VerificationGap::Blocked(
                        "Verification evidence does not show a reproduced regression fix"
                            .to_owned(),
                    ))
                }
            }
            "not_reproduced" => Some(VerificationGap::Blocked(
                "The regression test passed on the original commit and did not reproduce the issue"
                    .to_owned(),
            )),
            "still_failing" => Some(VerificationGap::NeedsRepair(
                "The regression test still fails on the candidate".to_owned(),
            )),
            "regressed" => Some(VerificationGap::Blocked(
                "The candidate regressed a test that passed on the original commit".to_owned(),
            )),
            "inconclusive" | "unknown" => Some(VerificationGap::Blocked(
                if report.detail.trim().is_empty() {
                    "Regression verification was inconclusive".to_owned()
                } else {
                    format!(
                        "Regression verification was inconclusive: {}",
                        report.detail.trim()
                    )
                },
            )),
            other => Some(VerificationGap::Blocked(format!(
                "Regression verification returned an unsupported outcome: {other}"
            ))),
        };
    }
    match report.outcome.as_str() {
        "target_passed" | "fixed" => {
            if report.protected_passed {
                None
            } else {
                Some(VerificationGap::NeedsRepair(
                    "Protected tests did not pass for this candidate".to_owned(),
                ))
            }
        }
        "target_failed" | "still_failing" => Some(VerificationGap::NeedsRepair(
            "Targeted verification tests failed on the candidate".to_owned(),
        )),
        "regressed" => Some(VerificationGap::Blocked(
            "The candidate regressed verification tests".to_owned(),
        )),
        "not_reproduced" => Some(VerificationGap::Blocked(
            "The verification test did not reproduce the issue".to_owned(),
        )),
        "inconclusive" | "unknown" => Some(VerificationGap::Blocked(
            if report.detail.trim().is_empty() {
                "Targeted verification was inconclusive".to_owned()
            } else {
                format!(
                    "Targeted verification was inconclusive: {}",
                    report.detail.trim()
                )
            },
        )),
        other => Some(VerificationGap::Blocked(format!(
            "Verification returned an unsupported outcome: {other}"
        ))),
    }
}

/// Normalize a project-relative path for exact target comparisons.
pub fn normalize_path(path: &str) -> String {
    let normalized = path.replace('\\', "/");
    let mut trimmed = normalized.as_str();
    while let Some(rest) = trimmed.strip_prefix("./") {
        trimmed = rest;
    }
    trimmed.to_owned()
}

/// Whether an exact declared target covers `path`.
///
/// Node targets are exact relative files. Cargo targets use
/// `package:testname`; the package is verified during target validation, and
/// for file-change checks the test target name must match the file stem.
pub fn targets_allow_path(spec: &VerificationSpec, path: &str) -> bool {
    let path = normalize_path(path);
    spec.targets.iter().any(|target| {
        let target = normalize_path(target);
        if target == path {
            return true;
        }
        if let Some((_, test_name)) = target.split_once(':') {
            let file_name = path.rsplit('/').next().unwrap_or(&path);
            let stem = file_name
                .rsplit_once('.')
                .map(|(stem, _)| stem)
                .unwrap_or(file_name);
            if stem == test_name {
                return true;
            }
        }
        false
    })
}

/// Whether a changed original test path is covered by an approved target.
///
/// Node targets are exact relative files. Cargo targets resolve through the
/// trusted workspace metadata with `cargo_target_path`, and the resolved
/// repo-relative source path must equal the normalized changed path exactly.
pub fn target_covers_original_test(spec: &VerificationSpec, root: &Path, path: &str) -> bool {
    let path = normalize_path(path);
    spec.targets.iter().any(|target| {
        let target = normalize_path(target);
        if target == path {
            return true;
        }
        if !target.contains(':') {
            return false;
        }
        targets::cargo_target_path(root, &target)
            .map(|resolved| normalize_path(&resolved) == path)
            .unwrap_or(false)
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::delivery::regression::VerificationReport;
    use crate::delivery::targets::RegressionSpec;

    fn regression_spec() -> VerificationSpec {
        VerificationSpec {
            scope: "targeted".into(),
            targets: vec!["shipping.test.cjs".into()],
            regression: Some(RegressionSpec {
                case_id: "case-1".into(),
                worker_id: "w1".into(),
                expected: "fee(100) is 0".into(),
                path: "shipping.test.cjs".into(),
                name: "free shipping at 100".into(),
                new_file: true,
            }),
            reason: "bug reproduction".into(),
        }
    }

    #[test]
    fn scope_exposes_spec_and_report_only_inside_the_wrapped_future() {
        let spec = regression_spec();
        let (spec_seen, report_seen) = futures_lite_block_on(async {
            let inside = scope(spec.clone(), async {
                assert_eq!(current_spec(), Some(spec.clone()));
                let report = VerificationReport {
                    spec: spec.clone(),
                    outcome: "fixed".into(),
                    before: "assertion_failed".into(),
                    after: "passed".into(),
                    protected_passed: true,
                    ..Default::default()
                };
                assert!(set_report(report.clone()));
                (current_spec(), current_report())
            })
            .await;
            assert_eq!(current_spec(), None);
            assert_eq!(current_report(), None);
            inside
        });
        assert_eq!(spec_seen, Some(spec));
        assert_eq!(report_seen.unwrap().outcome, "fixed");
    }

    fn futures_lite_block_on<F: Future>(future: F) -> F::Output {
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap()
            .block_on(future)
    }

    #[test]
    fn proof_gate_accepts_only_fixed_evidence_with_protected_checks() {
        let spec = regression_spec();
        assert!(matches!(
            proof_gap(&spec, None),
            Some(VerificationGap::Missing(_))
        ));
        let fixed = VerificationReport {
            spec: spec.clone(),
            outcome: "fixed".into(),
            before: "assertion_failed".into(),
            after: "passed".into(),
            protected_passed: true,
            ..Default::default()
        };
        assert_eq!(proof_gap(&spec, Some(&fixed)), None);

        let mut unprotected = fixed.clone();
        unprotected.protected_passed = false;
        assert!(matches!(
            proof_gap(&spec, Some(&unprotected)),
            Some(VerificationGap::NeedsRepair(_))
        ));

        for (outcome, blocked) in [
            ("not_reproduced", true),
            ("still_failing", false),
            ("regressed", true),
            ("inconclusive", true),
        ] {
            let mut report = fixed.clone();
            report.outcome = outcome.into();
            let gap = proof_gap(&spec, Some(&report)).expect("outcome must not be accepted");
            assert_eq!(gap.is_blocked(), blocked, "{outcome}: {gap:?}");
        }
    }

    #[test]
    fn target_matching_handles_exact_files_and_cargo_targets() {
        let spec = regression_spec();
        assert!(targets_allow_path(&spec, "shipping.test.cjs"));
        assert!(targets_allow_path(&spec, "./shipping.test.cjs"));
        assert!(!targets_allow_path(&spec, "other.test.cjs"));

        let cargo = VerificationSpec {
            scope: "targeted".into(),
            targets: vec!["cart:pricing".into()],
            ..Default::default()
        };
        assert!(targets_allow_path(&cargo, "tests/pricing.rs"));
        assert!(!targets_allow_path(&cargo, "tests/other.rs"));

        // Cargo target coverage resolves the real workspace target path from
        // the project root instead of matching arbitrary package path parts.
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        std::fs::write(
            root.join("Cargo.toml"),
            "[workspace]\nresolver = \"2\"\nmembers = [\"cart\"]\n",
        )
        .unwrap();
        let cart = root.join("cart");
        std::fs::create_dir_all(cart.join("src")).unwrap();
        std::fs::create_dir_all(cart.join("tests")).unwrap();
        std::fs::write(
            cart.join("Cargo.toml"),
            "[package]\nname = \"cart\"\nversion = \"0.1.0\"\n",
        )
        .unwrap();
        std::fs::write(cart.join("src").join("lib.rs"), "pub fn ok() {}\n").unwrap();
        std::fs::write(
            cart.join("tests").join("pricing.rs"),
            "#[test]\nfn ok() {}\n",
        )
        .unwrap();
        assert!(target_covers_original_test(
            &cargo,
            root,
            "cart/tests/pricing.rs"
        ));
        assert!(!target_covers_original_test(
            &cargo,
            root,
            "other/tests/pricing.rs"
        ));
        assert!(!target_covers_original_test(
            &cargo,
            root,
            "cart/tests/other.rs"
        ));
    }
}
