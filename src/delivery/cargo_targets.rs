//! Authoritative Cargo workspace and integration-test target resolution.
//!
//! Instead of parsing `Cargo.toml` by hand, this module asks the trusted
//! project's Cargo tool for `cargo metadata --format-version 1 --no-deps
//! --offline` using fixed arguments. The call never runs through a shell,
//! hides any console window on Windows, is bounded by a timeout and output
//! limit, and uses an isolated temporary target directory so the project tree
//! is not mutated. Resolution rejects workspace overrides, ambiguous matches,
//! symbolic links, and paths outside the trusted project root.

use std::fs;
use std::io::Read;
use std::path::{Component, Path, PathBuf};
use std::process::{Command, ExitStatus, Stdio};
use std::time::{Duration, Instant};

use anyhow::{anyhow, bail, Context, Result};
use serde::Deserialize;

/// Upper bound for the offline metadata call before the child is killed.
const METADATA_TIMEOUT: Duration = Duration::from_secs(30);
/// Upper bound for accepted metadata output on each stream.
const MAX_METADATA_BYTES: usize = 8 * 1024 * 1024;
/// Polling interval while waiting for the bounded metadata process.
const POLL_INTERVAL: Duration = Duration::from_millis(20);
/// Windows process creation flag that suppresses a console window.
#[cfg(windows)]
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

#[derive(Debug, Deserialize)]
struct CargoMetadata {
    packages: Vec<MetadataPackage>,
    workspace_members: Vec<String>,
    workspace_root: String,
}

#[derive(Debug, Deserialize)]
struct MetadataPackage {
    id: String,
    name: String,
    manifest_path: String,
    targets: Vec<MetadataTarget>,
}

#[derive(Debug, Deserialize)]
struct MetadataTarget {
    name: String,
    kind: Vec<String>,
    src_path: String,
}

/// Resolve a validated `package:test` target to a repo-relative slash path.
///
/// The package must be an exact workspace member and the test must be a
/// unique integration test target (`kind == ["test"]`). The reported source
/// file must exist inside `root` without symbolic links or junctions and its
/// canonical path must match the metadata path.
pub(crate) fn cargo_target_path(root: &Path, target: &str) -> Result<String> {
    let (package_name, test_name) = super::parse_cargo_target(target)?;
    let root_canonical = fs::canonicalize(root).context("Cargo project root is unavailable")?;
    let root_meta =
        fs::symlink_metadata(&root_canonical).context("Cannot inspect Cargo project root")?;
    if crate::workspace::is_link_metadata(&root_meta) || !root_meta.is_dir() {
        bail!("Cargo project root must be a real directory");
    }
    let manifest = root_canonical.join("Cargo.toml");
    let manifest_meta = match fs::symlink_metadata(&manifest) {
        Ok(meta) => meta,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            bail!("Cargo.toml is missing from the project root")
        }
        Err(error) => return Err(error).context("Cannot inspect Cargo.toml"),
    };
    if crate::workspace::is_link_metadata(&manifest_meta) || !manifest_meta.is_file() {
        bail!("Cargo.toml must be a regular file, not a symbolic link");
    }
    let metadata = load_metadata(&root_canonical, &manifest)?;
    let workspace_root = fs::canonicalize(&metadata.workspace_root)
        .context("Cannot resolve the Cargo workspace root")?;
    if workspace_root != root_canonical {
        bail!(
            "Cargo project belongs to a different workspace root; workspace overrides are rejected"
        );
    }
    let package = select_package(&metadata, package_name)?;
    check_metadata_file(&root_canonical, Path::new(&package.manifest_path))
        .with_context(|| format!("Cargo package \"{package_name}\" manifest is unsafe"))?;
    let test_target = select_test_target(package, test_name)?;
    let reported = fs::canonicalize(&test_target.src_path)
        .with_context(|| format!("Cargo test target {package_name}:{test_name} is unavailable"))?;
    if !reported.starts_with(&root_canonical) {
        bail!("Cargo test target {package_name}:{test_name} resolves outside the project");
    }
    // Walk the reported path itself (not only its canonical form) so a
    // symbolic link in any component is rejected instead of silently followed.
    check_no_links_to_root(&root_canonical, Path::new(&test_target.src_path))?;
    let relative = reported.strip_prefix(&root_canonical).map_err(|_| {
        anyhow!("Cargo test target {package_name}:{test_name} resolves outside the project")
    })?;
    let segments = relative
        .components()
        .map(|component| match component {
            Component::Normal(part) => part
                .to_str()
                .map(str::to_owned)
                .ok_or_else(|| anyhow!("Cargo test target path is not valid UTF-8")),
            _ => Err(anyhow!(
                "Cargo test target path must be a normalized relative path"
            )),
        })
        .collect::<Result<Vec<_>>>()?;
    let normalized = super::validate_cargo_relative_path(&segments.join("/"))
        .with_context(|| format!("Unsafe path for Cargo test target {package_name}:{test_name}"))?;
    let from_relative = fs::canonicalize(root_canonical.join(&normalized))
        .with_context(|| format!("Cargo test target {package_name}:{test_name} is unavailable"))?;
    if from_relative != reported {
        bail!(
            "Cargo test target {package_name}:{test_name} canonical source does not match its metadata path"
        );
    }
    super::check_node_target_at(&root_canonical, &normalized, false)
        .with_context(|| format!("Cargo test target {package_name}:{test_name} is unavailable"))?;
    Ok(normalized)
}

/// Choose the single workspace member whose package name matches exactly.
fn select_package<'a>(metadata: &'a CargoMetadata, name: &str) -> Result<&'a MetadataPackage> {
    let mut found: Option<&MetadataPackage> = None;
    for package in &metadata.packages {
        if package.name != name {
            continue;
        }
        if !metadata
            .workspace_members
            .iter()
            .any(|id| id == &package.id)
        {
            continue;
        }
        if found.is_some() {
            bail!("Cargo workspace contains multiple packages named \"{name}\"");
        }
        found = Some(package);
    }
    found.ok_or_else(|| anyhow!("Cargo package \"{name}\" is not a registered workspace member"))
}

/// Choose the single integration test target (`kind == ["test"]`) by name.
fn select_test_target<'a>(package: &'a MetadataPackage, name: &str) -> Result<&'a MetadataTarget> {
    let mut found: Option<&MetadataTarget> = None;
    for target in &package.targets {
        if target.name != name || target.kind.as_slice() != ["test"] {
            continue;
        }
        if found.is_some() {
            bail!(
                "Cargo package \"{}\" declares integration test target \"{name}\" more than once",
                package.name
            );
        }
        found = Some(target);
    }
    found.ok_or_else(|| {
        anyhow!(
            "Cargo package \"{}\" has no integration test target named \"{name}\"",
            package.name
        )
    })
}

/// Confirm a metadata path is a real file inside `root` with no links.
fn check_metadata_file(root: &Path, path: &Path) -> Result<()> {
    let canonical = fs::canonicalize(path).context("Cannot resolve metadata path")?;
    if !canonical.starts_with(root) {
        bail!("Metadata path resolves outside the project root");
    }
    check_no_links_to_root(root, path)
}

/// Walk from `path` up to `root`, rejecting any symbolic link component.
fn check_no_links_to_root(root: &Path, path: &Path) -> Result<()> {
    let mut cursor = path.to_path_buf();
    loop {
        let meta = fs::symlink_metadata(&cursor)
            .with_context(|| format!("Cannot inspect metadata path {}", cursor.display()))?;
        if crate::workspace::is_link_metadata(&meta) {
            bail!(
                "Metadata path must not contain symbolic links or junctions: {}",
                path.display()
            );
        }
        if fs::canonicalize(&cursor).is_ok_and(|resolved| resolved == root) {
            return Ok(());
        }
        match cursor.parent() {
            Some(parent) if parent != cursor => cursor = parent.to_path_buf(),
            _ => bail!(
                "Metadata path resolves outside the project root: {}",
                path.display()
            ),
        }
    }
}

/// Run the fixed offline metadata command and parse its JSON output.
fn load_metadata(root: &Path, manifest: &Path) -> Result<CargoMetadata> {
    let program = crate::delivery::executable("cargo").unwrap_or_else(|_| PathBuf::from("cargo"));
    // Keep any incidental Cargo output away from the project directory.
    let isolated = tempfile::Builder::new()
        .prefix("navo-cargo-metadata-")
        .tempdir()
        .context("Cannot create isolated Cargo metadata directory")?;
    let mut command = Command::new(&program);
    command
        .arg("metadata")
        .arg("--format-version")
        .arg("1")
        .arg("--no-deps")
        .arg("--offline")
        .arg("--manifest-path")
        .arg(crate::workspace::git::git_path(manifest))
        .current_dir(crate::workspace::git::git_path(root))
        .env("CARGO_NET_OFFLINE", "true")
        .env("CARGO_TERM_COLOR", "never")
        .env("CARGO_TARGET_DIR", isolated.path())
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        command.creation_flags(CREATE_NO_WINDOW);
    }
    let (status, stdout, stderr, overflow) = run_bounded(command, METADATA_TIMEOUT)?;
    if overflow {
        bail!("cargo metadata produced too much output");
    }
    if !status.success() {
        let detail = String::from_utf8_lossy(&stderr);
        let detail: String = detail
            .trim()
            .chars()
            .rev()
            .take(2000)
            .collect::<String>()
            .chars()
            .rev()
            .collect();
        bail!("cargo metadata failed for the trusted project: {detail}");
    }
    serde_json::from_slice(&stdout).context("cargo metadata returned invalid JSON")
}

/// Spawn `command` with a hard deadline and bounded captured output.
fn run_bounded(
    mut command: Command,
    timeout: Duration,
) -> Result<(ExitStatus, Vec<u8>, Vec<u8>, bool)> {
    let mut child = command.spawn().context("Cannot launch cargo metadata")?;
    let stdout = child
        .stdout
        .take()
        .ok_or_else(|| anyhow!("Missing cargo metadata stdout pipe"))?;
    let stderr = child
        .stderr
        .take()
        .ok_or_else(|| anyhow!("Missing cargo metadata stderr pipe"))?;
    let stdout_reader = spawn_limited_reader(stdout);
    let stderr_reader = spawn_limited_reader(stderr);
    let started = Instant::now();
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) => {
                if started.elapsed() >= timeout {
                    let _ = child.kill();
                    let _ = child.wait();
                    let _ = stdout_reader.join();
                    let _ = stderr_reader.join();
                    bail!(
                        "cargo metadata timed out after {} seconds",
                        timeout.as_secs()
                    );
                }
                std::thread::sleep(POLL_INTERVAL);
            }
            Err(error) => {
                let _ = child.kill();
                let _ = child.wait();
                let _ = stdout_reader.join();
                let _ = stderr_reader.join();
                return Err(error).context("Cannot wait for cargo metadata");
            }
        }
    };
    let (stdout, stdout_overflow) = stdout_reader
        .join()
        .map_err(|_| anyhow!("cargo metadata stdout reader failed"))??;
    let (stderr, stderr_overflow) = stderr_reader
        .join()
        .map_err(|_| anyhow!("cargo metadata stderr reader failed"))??;
    Ok((status, stdout, stderr, stdout_overflow || stderr_overflow))
}

/// Drain a pipe on a helper thread while retaining at most the byte limit.
fn spawn_limited_reader<R: Read + Send + 'static>(
    mut reader: R,
) -> std::thread::JoinHandle<std::io::Result<(Vec<u8>, bool)>> {
    std::thread::spawn(move || {
        let mut collected = Vec::new();
        let mut overflow = false;
        let mut buffer = [0u8; 16 * 1024];
        loop {
            let read = reader.read(&mut buffer)?;
            if read == 0 {
                break;
            }
            let remaining = MAX_METADATA_BYTES.saturating_sub(collected.len());
            if read > remaining {
                overflow = true;
                collected.extend_from_slice(&buffer[..remaining]);
            } else {
                collected.extend_from_slice(&buffer[..read]);
            }
        }
        Ok((collected, overflow))
    })
}
