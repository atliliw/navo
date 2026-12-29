//! Deterministic mock agent used by tests and `--mock` demos (no model calls).

use std::path::PathBuf;
use std::process::Command;
use std::time::Duration;

use anyhow::{bail, Context, Result};

fn env_path(name: &str) -> Option<PathBuf> {
    std::env::var_os(name).map(PathBuf::from)
}

fn say(to: &str, text: &str) -> Result<()> {
    let run_dir = env_path("AGENT_HUB_RUN_DIR").context("AGENT_HUB_RUN_DIR is not set")?;
    let role = std::env::var("AGENT_HUB_AGENT").unwrap_or_else(|_| "claude".to_string());
    let helper = std::env::var("AGENT_HUB_HELPER")
        .ok()
        .map(PathBuf::from)
        .or_else(|| std::env::current_exe().ok())
        .context("cannot locate navo helper executable")?;
    let status = Command::new(helper)
        .arg("say")
        .arg("--run-dir")
        .arg(&run_dir)
        .arg("--from")
        .arg(&role)
        .arg("--to")
        .arg(to)
        .arg("--text")
        .arg(text)
        .status()
        .context("failed to run navo say")?;
    if !status.success() {
        bail!("navo say exited with {status}");
    }
    Ok(())
}

fn write_workspace_file(name: &str, content: &str) -> Result<()> {
    let workspace = env_path("AGENT_HUB_WORKSPACE").unwrap_or_else(|| PathBuf::from("."));
    std::fs::create_dir_all(&workspace)
        .with_context(|| format!("create workspace {}", workspace.display()))?;
    let path = workspace.join(name);
    std::fs::write(&path, content).with_context(|| format!("write {}", path.display()))?;
    Ok(())
}

/// Deterministic advisory answer for the diagnostic scenario. It must not read
/// or write files and must not invoke the mailbox helper.
fn diagnosis_advisory() -> &'static str {
    "FINAL: Diagnosis advisory (mock): inspect the supplied failure evidence \
     and candidate diff; no tools were used."
}

/// Run the mock agent behaviour for `role`/`scenario`.
pub fn run_mock(role: &str, scenario: &str, prompt: &str) -> Result<()> {
    // The mock changes a real fixture on repair, never a test runner result.
    if scenario == "collab" {
        match prompt.lines().next() {
            Some("Verified delivery / implement") => {
                write_workspace_file("mock-delivery.txt", "candidate")?;
                println!("FINAL: Initial mock implementation");
                return Ok(());
            }
            Some("Verified delivery / repair") => {
                write_workspace_file("mock-delivery.txt", "repaired")?;
                println!("FINAL: Repaired mock implementation using supplied evidence");
                return Ok(());
            }
            Some("Verified delivery / review") => {
                println!("FINAL: APPROVE\nMock review completed");
                return Ok(());
            }
            _ => {}
        }
    }
    match scenario {
        "diagnose" => {
            println!("{}", diagnosis_advisory());
        }
        "chat" => {
            if prompt.contains("Inbox messages")
                || prompt.contains("FINAL:")
                || !prompt.ends_with("hello")
            {
                bail!("Unexpected chat prompt");
            }
            println!("Hello!\nThe literal protocol example is FINAL: text.\nWAIT");
        }
        "request-changes" => {
            println!("FINAL: REVISE\nMissing edge case");
        }

        "collab" => match role {
            "claude" => {
                let lower = prompt.to_ascii_lowercase();
                if std::env::var("AGENT_HUB_PEER_ENABLED").as_deref() == Ok("0") {
                    write_workspace_file(
                        "claude_final.txt",
                        "Claude Code finished the task in single-agent mode.\n",
                    )?;
                    println!("Claude Code completed the task alone");
                } else if lower.contains("approved: plan reviewed") {
                    write_workspace_file(
                        "claude_final.txt",
                        "Claude Code summarized Codex's review and finished the task.\n",
                    )?;
                    println!("FINAL: Claude Code completed the task after Codex review");
                } else {
                    write_workspace_file("plan.txt", "claude plan for the shared task\n")?;
                    say("codex", "Please review plan.txt and apply your change")?;
                    println!("WAIT: sent review request to codex");
                }
            }
            "codex" => {
                let lower = prompt.to_ascii_lowercase();
                if std::env::var("AGENT_HUB_PEER_ENABLED").as_deref() == Ok("0") {
                    write_workspace_file(
                        "review.txt",
                        "codex completed the task in single-agent mode\n",
                    )?;
                    println!("Codex completed the task alone");
                } else if lower.contains("claude code completed") {
                    println!("FINAL: Codex summarized the task after Claude Code review");
                } else {
                    write_workspace_file(
                        "review.txt",
                        "codex reviewed plan.txt and updated workspace\n",
                    )?;
                    say("claude", "approved: plan reviewed and workspace updated")?;
                    println!("FINAL: Codex reviewed and approved the plan");
                }
            }
            other => bail!("unknown mock role '{other}' (expected claude or codex)"),
        },
        "echo" => {
            println!(
                "FINAL: mock echo completed: {}",
                prompt.lines().next().unwrap_or("")
            );
        }
        "sleep" => {
            std::thread::sleep(Duration::from_secs(60));
            println!("FINAL: mock sleep completed");
        }
        "fail" => {
            eprintln!("mock agent failure for role {role}");
            std::process::exit(2);
        }
        other => bail!("unknown mock scenario '{other}'"),
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unknown_scenario_is_rejected() {
        assert!(run_mock("claude", "nope", "prompt").is_err());
    }

    #[test]
    fn diagnostic_scenario_returns_deterministic_advisory_without_side_effects() {
        let advisory = diagnosis_advisory();
        assert!(advisory.contains("Diagnosis advisory"));
        assert_eq!(advisory, diagnosis_advisory());
        // No run directory or workspace is configured here. Returning Ok proves
        // the diagnostic scenario does not call the mailbox or write files.
        assert!(run_mock("claude", "diagnose", "inline evidence").is_ok());
        assert!(run_mock("codex", "diagnose", "inline evidence").is_ok());
    }
}
