//! Verification targets: safe validation and fixed runner arguments.
//!
//! A verification specification never carries arbitrary command-line
//! arguments. Node targets are exact relative test files; Cargo targets are
//! registered workspace packages plus one integration test target. The fixed
//! runner arguments are derived from these validated fields only, without a
//! shell or user-supplied flags.

use std::collections::HashSet;
use std::fs;
use std::path::{Path, PathBuf};

use anyhow::{bail, Context, Result};
use serde::{Deserialize, Serialize};

use super::Suite;

// Cargo workspace and integration-test target resolution lives in a focused
// private submodule because it invokes the trusted project's Cargo metadata
// tool instead of parsing manifests by hand.
#[path = "cargo_targets.rs"]
mod cargo_targets;
pub(crate) use cargo_targets::cargo_target_path;

/// Minimum free space required on a verification volume before starting.
pub(crate) const MIN_FREE_BYTES: u64 = 64 * 1024 * 1024;
const MAX_TARGETS: usize = 64;
const MAX_NODE_TARGET_BYTES: u64 = 512;
const MAX_CARGO_PART_BYTES: usize = 128;
const MAX_TEST_FILE_BYTES: u64 = 4 * 1024 * 1024;
const MAX_MANIFEST_BYTES: u64 = 1024 * 1024;

/// A validated verification policy attached to a plan and its reports.
#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub struct VerificationSpec {
    /// `targeted` runs only listed targets; `suite` runs the whole suite.
    #[serde(default)]
    pub scope: String,
    /// Node: exact relative test files. Cargo: one `package:test` target.
    #[serde(default)]
    pub targets: Vec<String>,
    /// Optional Node regression proof linking one test case to the change.
    #[serde(default)]
    pub regression: Option<RegressionSpec>,
    /// Human-readable reason for the chosen scope and targets.
    #[serde(default)]
    pub reason: String,
}

/// Regression test metadata for the same named test run on base and candidate.
#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub struct RegressionSpec {
    #[serde(default)]
    pub case_id: String,
    #[serde(default)]
    pub worker_id: String,
    #[serde(default)]
    pub expected: String,
    #[serde(default)]
    pub path: String,
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub new_file: bool,
}

impl VerificationSpec {
    /// Validate syntax without accessing the filesystem.
    pub fn validate(&self, suite: super::Suite) -> Result<()> {
        if self.scope != "targeted" && self.scope != "suite" {
            bail!("Verification scope must be \"targeted\" or \"suite\"");
        }
        if self.reason.chars().count() > 2000 {
            bail!("Verification reason is too long");
        }
        if self.reason.contains('\0') {
            bail!("Verification reason contains a null character");
        }
        match suite {
            Suite::Python => {
                if self.scope != "suite" {
                    bail!("Targeted verification is not supported for Python");
                }
                if !self.targets.is_empty() {
                    bail!("Suite verification cannot list targets");
                }
                if self.regression.is_some() {
                    bail!("Regression verification is only supported for Node");
                }
            }
            Suite::Node => {
                if self.scope == "suite" {
                    if !self.targets.is_empty() {
                        bail!("Suite verification cannot list targets");
                    }
                    if self.regression.is_some() {
                        bail!("Regression verification requires targeted scope");
                    }
                    return Ok(());
                }
                if self.targets.is_empty() {
                    bail!("Targeted verification requires at least one Node test file");
                }
                if self.targets.len() > MAX_TARGETS {
                    bail!("Too many verification targets (maximum {MAX_TARGETS})");
                }
                let mut seen = HashSet::new();
                for target in &self.targets {
                    validate_node_target_syntax(target)?;
                    if !seen.insert(path_key(target)) {
                        bail!("Duplicate verification target: {target}");
                    }
                }
                if let Some(regression) = &self.regression {
                    validate_regression(regression)?;
                    if !self.targets.iter().any(|target| target == &regression.path) {
                        bail!(
                            "Verification targets must include the regression test file: {}",
                            regression.path
                        );
                    }
                }
            }
            Suite::Cargo => {
                if self.scope == "suite" {
                    if !self.targets.is_empty() {
                        bail!("Suite verification cannot list targets");
                    }
                    if self.regression.is_some() {
                        bail!("Regression verification is not supported for Cargo");
                    }
                    return Ok(());
                }
                if self.regression.is_some() {
                    bail!("Regression verification is not supported for Cargo; use targeted verification");
                }
                if self.targets.len() != 1 {
                    bail!("Cargo targeted verification requires exactly one package:test target");
                }
                validate_cargo_target_syntax(&self.targets[0])?;
            }
        }
        Ok(())
    }

    /// Validate syntax and filesystem targets.
    ///
    /// When `planning` is true, a missing path is allowed for a declared new
    /// regression test. Disk space is checked in both planning and execution.
    pub fn validate_at(&self, suite: super::Suite, root: &Path, planning: bool) -> Result<()> {
        self.validate(suite)?;
        let root = fs::canonicalize(root).context("Verification project root is unavailable")?;
        let meta =
            fs::symlink_metadata(&root).context("Cannot inspect verification project root")?;
        if crate::workspace::is_link_metadata(&meta) || !meta.is_dir() {
            bail!("Verification project root must be a real directory");
        }
        check_free_space(&root)?;
        match suite {
            Suite::Node => {
                if self.scope != "targeted" {
                    return Ok(());
                }
                for target in &self.targets {
                    let allow_missing = planning
                        && self.regression.as_ref().is_some_and(|regression| {
                            regression.new_file && regression.path == *target
                        });
                    check_node_target_at(&root, target, allow_missing)?;
                }
                Ok(())
            }
            Suite::Cargo => {
                if self.scope == "targeted" {
                    cargo_target_path(&root, &self.targets[0])?;
                    Ok(())
                } else {
                    check_root_manifest(&root)
                }
            }
            Suite::Python => {
                if self.scope != "suite" {
                    bail!("Targeted verification is not supported for Python");
                }
                Ok(())
            }
        }
    }

    /// Return the fixed runner arguments for the validated specification.
    pub fn args(&self, suite: super::Suite) -> Result<Vec<String>> {
        self.validate(suite)?;
        match suite {
            Suite::Node => {
                let mut args = vec!["--test".to_string(), "--test-reporter=tap".to_string()];
                if self.scope == "targeted" {
                    args.extend(self.targets.iter().cloned());
                }
                Ok(args)
            }
            Suite::Cargo => {
                if self.scope == "targeted" {
                    let (package, test) = parse_cargo_target(&self.targets[0])?;
                    Ok(vec![
                        "test".into(),
                        "--locked".into(),
                        "-p".into(),
                        package.to_string(),
                        "--test".into(),
                        test.to_string(),
                        "--color".into(),
                        "never".into(),
                    ])
                } else {
                    Ok(vec![
                        "test".into(),
                        "--workspace".into(),
                        "--color".into(),
                        "never".into(),
                    ])
                }
            }
            Suite::Python => Ok(vec![
                "-m".into(),
                "unittest".into(),
                "discover".into(),
                "-v".into(),
            ]),
        }
    }
}

/// Free bytes available on the volume containing `root`.
///
/// Returns `None` when the volume cannot be determined or the platform has no
/// implementation; callers treat an unknown value as "not measured" rather
/// than blocking verification.
pub fn free_bytes(root: &Path) -> Option<u64> {
    let existing = existing_ancestor(root)?;
    free_bytes_impl(&existing)
}

fn existing_ancestor(root: &Path) -> Option<PathBuf> {
    let canonical = match fs::canonicalize(root) {
        Ok(path) => path,
        Err(_) => {
            let mut current = if root.is_absolute() {
                root.to_path_buf()
            } else {
                std::env::current_dir().ok()?.join(root)
            };
            loop {
                if current.exists() {
                    break current;
                }
                if !current.pop() {
                    return None;
                }
            }
        }
    };
    // On Windows GetDiskFreeSpaceExW needs a regular drive or UNC path.
    Some(crate::workspace::git::git_path(&canonical))
}

#[cfg(windows)]
fn free_bytes_impl(root: &Path) -> Option<u64> {
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::Storage::FileSystem::GetDiskFreeSpaceExW;

    let mut name: Vec<u16> = root.as_os_str().encode_wide().collect();
    if name.is_empty() || name.contains(&0) {
        return None;
    }
    name.push(0);
    let mut available = 0u64;
    let mut total = 0u64;
    let mut free = 0u64;
    // SAFETY: `name` is a NUL-terminated UTF-16 string and all output pointers
    // reference writable u64 values.
    let ok = unsafe { GetDiskFreeSpaceExW(name.as_ptr(), &mut available, &mut total, &mut free) };
    if ok == 0 {
        None
    } else {
        Some(available)
    }
}

#[cfg(not(windows))]
fn free_bytes_impl(_root: &Path) -> Option<u64> {
    // The project has no platform binding crate for Unix filesystem stats.
    // Report the value as unknown instead of guessing a native `statvfs`
    // layout or invoking unsafe foreign functions.
    None
}

fn check_free_space(root: &Path) -> Result<()> {
    if let Some(free) = free_bytes(root) {
        if free < MIN_FREE_BYTES {
            bail!(
                "Not enough disk space for verification: {} bytes available, {} required",
                free,
                MIN_FREE_BYTES
            );
        }
    }
    Ok(())
}

fn path_key(path: &str) -> String {
    if cfg!(windows) {
        path.to_lowercase()
    } else {
        path.to_owned()
    }
}

fn validate_regression(regression: &RegressionSpec) -> Result<()> {
    validate_token("case_id", &regression.case_id)?;
    validate_token("worker_id", &regression.worker_id)?;
    if regression.expected.trim().is_empty()
        || regression.expected.chars().count() > 4000
        || regression.expected.contains('\0')
        || regression
            .expected
            .chars()
            .any(|ch| ch.is_control() && !matches!(ch, '\n' | '\r' | '\t'))
    {
        bail!("Regression expected description is empty or too long");
    }
    validate_node_target_syntax(&regression.path)?;
    if regression.name.trim().is_empty()
        || regression.name.chars().count() > 500
        || regression.name.chars().any(char::is_control)
    {
        bail!("Regression case name is empty or contains unsupported characters");
    }
    Ok(())
}

fn validate_token(label: &str, value: &str) -> Result<()> {
    if value.is_empty() || value.len() > 128 {
        bail!("Regression {label} is missing or too long");
    }
    if !value
        .chars()
        .all(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '_' | '-' | '.'))
    {
        bail!("Regression {label} contains unsupported characters");
    }
    Ok(())
}

fn validate_node_target_syntax(path: &str) -> Result<()> {
    if path.len() as u64 > MAX_NODE_TARGET_BYTES {
        bail!("Node test target path is too long");
    }
    if path.starts_with('-') {
        bail!("Node test target must not start with '-': {path}");
    }
    if path
        .chars()
        .any(|ch| matches!(ch, '*' | '?' | '[' | ']' | '{' | '}'))
    {
        bail!("Node test target must be an exact file path without wildcards: {path}");
    }
    if path.chars().any(char::is_control) {
        bail!("Node test target contains a control character");
    }
    let normalized = crate::delivery::api_patch::validate_path(path)
        .with_context(|| format!("Unsafe Node test target path: {path}"))?;
    if normalized != path {
        bail!("Node test target path must be normalized: {path}");
    }
    if !crate::workspace::patch::is_protected_test_path(path, Suite::Node) {
        bail!("Node test target is not a recognized test file: {path}");
    }
    let extension = path.rsplit('.').next().unwrap_or("");
    if !matches!(extension, "js" | "mjs" | "cjs" | "ts" | "mts" | "cts") {
        bail!("Node test target has an unsupported extension: {path}");
    }
    Ok(())
}

fn validate_cargo_target_syntax(raw: &str) -> Result<()> {
    parse_cargo_target(raw).map(|_| ())
}

fn parse_cargo_target(raw: &str) -> Result<(&str, &str)> {
    let mut parts = raw.split(':');
    let package = parts.next().unwrap_or("");
    let test = parts.next().unwrap_or("");
    if parts.next().is_some() || package.is_empty() || test.is_empty() {
        bail!("Cargo verification target must be \"package:test\" with one colon: {raw}");
    }
    for (label, value) in [("package", package), ("test", test)] {
        if value.len() > MAX_CARGO_PART_BYTES {
            bail!("Cargo {label} name is too long: {value}");
        }
        if value.starts_with('-') {
            bail!("Cargo {label} name must not start with '-': {value}");
        }
        if !value
            .chars()
            .all(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '_' | '-'))
        {
            bail!("Cargo {label} name contains unsupported characters: {value}");
        }
    }
    Ok((package, test))
}

/// Validate one existing project-relative file without following links.
fn check_node_target_at(root: &Path, relative: &str, allow_missing: bool) -> Result<()> {
    let parts: Vec<&str> = relative.split('/').collect();
    let mut cursor = root.to_path_buf();
    for (index, part) in parts.iter().enumerate() {
        cursor.push(part);
        let is_last = index + 1 == parts.len();
        match fs::symlink_metadata(&cursor) {
            Ok(meta) => {
                if crate::workspace::is_link_metadata(&meta) {
                    bail!(
                        "Verification target must not be a symbolic link or junction: {relative}"
                    );
                }
                if is_last {
                    if !meta.is_file() {
                        bail!("Verification target is not a regular file: {relative}");
                    }
                    if meta.len() > MAX_TEST_FILE_BYTES {
                        bail!("Verification target is too large: {relative}");
                    }
                } else if !meta.is_dir() {
                    bail!("Verification target path component is not a directory: {relative}");
                }
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                if allow_missing {
                    return Ok(());
                }
                bail!("Verification target not found: {relative}");
            }
            Err(error) => {
                return Err(error)
                    .with_context(|| format!("Cannot inspect verification target {relative}"))
            }
        }
    }
    let canonical = fs::canonicalize(&cursor)
        .with_context(|| format!("Cannot resolve verification target {relative}"))?;
    let root_canonical =
        fs::canonicalize(root).context("Verification project root is unavailable")?;
    if !canonical.starts_with(&root_canonical) {
        bail!("Verification target resolves outside the project: {relative}");
    }
    Ok(())
}

/// Validate a project-root `Cargo.toml` for suite-level Cargo verification.
fn check_root_manifest(root: &Path) -> Result<()> {
    let manifest = root.join("Cargo.toml");
    let meta = match fs::symlink_metadata(&manifest) {
        Ok(meta) => meta,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            bail!("Cargo.toml is missing from the project root")
        }
        Err(error) => return Err(error).context("Cannot inspect Cargo.toml"),
    };
    if crate::workspace::is_link_metadata(&meta) {
        bail!("Cargo.toml must not be a symbolic link or junction");
    }
    if !meta.is_file() {
        bail!("Cargo.toml is not a regular file");
    }
    if meta.len() > MAX_MANIFEST_BYTES {
        bail!("Cargo.toml is too large");
    }
    let root_canonical = fs::canonicalize(root)?;
    if !fs::canonicalize(&manifest)
        .with_context(|| "Cannot resolve Cargo.toml")?
        .starts_with(&root_canonical)
    {
        bail!("Cargo.toml resolves outside the project");
    }
    Ok(())
}

fn validate_cargo_relative_path(path: &str) -> Result<String> {
    if path.is_empty() || path.contains('\\') || path.starts_with('/') || path.contains(':') {
        bail!("Cargo test target path must be a normalized relative path");
    }
    let mut parts = Vec::new();
    for part in path.split('/') {
        if part.is_empty() || part == "." || part == ".." || part.chars().any(char::is_control) {
            bail!("Cargo test target path contains an unsupported component");
        }
        if part.eq_ignore_ascii_case(".git") {
            bail!("Cargo test target path must not reference Git metadata");
        }
        parts.push(part);
    }
    Ok(parts.join("/"))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn node_spec(
        scope: &str,
        targets: &[&str],
        regression: Option<RegressionSpec>,
    ) -> VerificationSpec {
        VerificationSpec {
            scope: scope.into(),
            targets: targets.iter().map(|value| value.to_string()).collect(),
            regression,
            reason: "Focused verification".into(),
        }
    }

    fn regression(path: &str, new_file: bool) -> RegressionSpec {
        RegressionSpec {
            case_id: "case-1".into(),
            worker_id: "worker-1".into(),
            expected: "Orders of 100 ship free".into(),
            path: path.into(),
            name: "orders of 100 ship free".into(),
            new_file,
        }
    }

    /// Create a minimal valid Cargo package with a library target and tests dir.
    fn write_cargo_package(package: &Path, name: &str, extra_manifest: &str, lib: &str) {
        fs::create_dir_all(package.join("src")).unwrap();
        fs::create_dir_all(package.join("tests")).unwrap();
        let manifest = format!(
            "[package]\nname = \"{name}\"\nversion = \"0.1.0\"\nedition = \"2021\"\n{extra_manifest}"
        );
        fs::write(package.join("Cargo.toml"), manifest).unwrap();
        fs::write(package.join("src").join("lib.rs"), lib).unwrap();
    }

    fn cargo_program() -> PathBuf {
        crate::delivery::executable("cargo").unwrap_or_else(|_| PathBuf::from("cargo"))
    }

    fn hide_console(command: &mut std::process::Command) {
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            command.creation_flags(0x0800_0000);
        }
        #[cfg(not(windows))]
        {
            let _ = command;
        }
    }

    #[test]
    fn node_targets_reject_unsafe_paths_and_accept_exact_test_files() {
        let good = node_spec(
            "targeted",
            &["test/shipping.test.cjs", "lib/calc.test.js"],
            None,
        );
        assert!(good.validate(Suite::Node).is_ok());
        assert_eq!(
            good.args(Suite::Node).unwrap(),
            vec![
                "--test",
                "--test-reporter=tap",
                "test/shipping.test.cjs",
                "lib/calc.test.js"
            ]
        );
        for bad in [
            "",
            "../escape.test.js",
            "/tmp/escape.test.js",
            "test\\a.test.js",
            "C:/escape.test.js",
            "test/*.test.js",
            "-e.test.js",
            "src/app.js",
            "test/.env.test.js",
            "test/a.test.js/",
            "test//a.test.js",
            "node_modules/a.test.js",
        ] {
            let spec = node_spec("targeted", &[bad], None);
            assert!(
                spec.validate(Suite::Node).is_err(),
                "expected rejection: {bad:?}"
            );
        }
        let duplicate = node_spec("targeted", &["a.test.js", "a.test.js"], None);
        assert!(duplicate.validate(Suite::Node).is_err());
        assert!(node_spec("targeted", &[], None)
            .validate(Suite::Node)
            .is_err());
        assert!(node_spec("suite", &["a.test.js"], None)
            .validate(Suite::Node)
            .is_err());
        assert!(node_spec("suite", &[], None).validate(Suite::Node).is_ok());
    }

    #[test]
    fn regression_spec_is_node_only_and_requires_target_membership() {
        let spec = node_spec(
            "targeted",
            &["test/shipping.test.cjs"],
            Some(regression("test/shipping.test.cjs", true)),
        );
        assert!(spec.validate(Suite::Node).is_ok());
        assert!(spec.validate(Suite::Cargo).is_err());
        let missing_target = node_spec(
            "targeted",
            &["test/other.test.cjs"],
            Some(regression("test/shipping.test.cjs", true)),
        );
        assert!(missing_target.validate(Suite::Node).is_err());
        let mut broken = regression("test/shipping.test.cjs", true);
        broken.name = "line\nbreak".into();
        assert!(
            node_spec("targeted", &["test/shipping.test.cjs"], Some(broken))
                .validate(Suite::Node)
                .is_err()
        );
        let mut broken = regression("test/shipping.test.cjs", true);
        broken.worker_id = "worker 1".into();
        assert!(
            node_spec("targeted", &["test/shipping.test.cjs"], Some(broken))
                .validate(Suite::Node)
                .is_err()
        );
    }

    #[test]
    fn cargo_targets_use_fixed_arguments_and_validated_names() {
        let spec = node_spec("targeted", &["shipping:tests_threshold"], None);
        assert!(spec.validate(Suite::Cargo).is_ok());
        assert_eq!(
            spec.args(Suite::Cargo).unwrap(),
            vec![
                "test",
                "--locked",
                "-p",
                "shipping",
                "--test",
                "tests_threshold",
                "--color",
                "never"
            ]
        );
        for bad in [
            "",
            "shipping",
            "shipping:",
            ":test",
            "a:b:c",
            "-p:test",
            "ship ping:test",
            "shipping:t*",
            "shipping:../x",
            "shipping:test;rm",
        ] {
            let spec = node_spec("targeted", &[bad], None);
            assert!(
                spec.validate(Suite::Cargo).is_err(),
                "expected rejection: {bad:?}"
            );
        }
        let two = node_spec("targeted", &["a:b", "c:d"], None);
        assert!(two.validate(Suite::Cargo).is_err());
        let regression_spec = node_spec(
            "targeted",
            &["a:b"],
            Some(regression("test/a.test.js", true)),
        );
        assert!(regression_spec.validate(Suite::Cargo).is_err());
        let suite = node_spec("suite", &[], None);
        assert_eq!(
            suite.args(Suite::Cargo).unwrap(),
            vec!["test", "--workspace", "--color", "never"]
        );
    }

    #[test]
    fn validate_at_allows_future_node_regression_file_only_while_planning() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let spec = node_spec(
            "targeted",
            &["test/shipping.test.cjs"],
            Some(regression("test/shipping.test.cjs", true)),
        );
        assert!(spec.validate_at(Suite::Node, root, true).is_ok());
        assert!(spec.validate_at(Suite::Node, root, false).is_err());
        let parent = root.join("test");
        fs::create_dir_all(&parent).unwrap();
        fs::write(parent.join("shipping.test.cjs"), "test content").unwrap();
        assert!(spec.validate_at(Suite::Node, root, false).is_ok());

        let existing = node_spec(
            "targeted",
            &["test/shipping.test.cjs"],
            Some(regression("test/shipping.test.cjs", false)),
        );
        assert!(existing.validate_at(Suite::Node, root, false).is_ok());
        // A planning request may not declare an existing file as new.
        assert!(existing.validate_at(Suite::Node, root, true).is_ok());
    }

    #[test]
    fn free_bytes_reports_available_space_for_an_existing_directory() {
        let dir = tempfile::tempdir().unwrap();
        let free = free_bytes(dir.path());
        #[cfg(windows)]
        {
            let free = free.expect("volume space should be available");
            assert!(free > 0);
        }
        #[cfg(not(windows))]
        let _ = free;
    }

    #[test]
    fn cargo_workspace_validation_checks_member_package_and_test_target() {
        if !std::process::Command::new("cargo")
            .arg("--version")
            .output()
            .map(|output| output.status.success())
            .unwrap_or(false)
        {
            return;
        }
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        fs::write(
            root.join("Cargo.toml"),
            "[workspace]\nmembers = [\"crates/*\"]\n",
        )
        .unwrap();
        let crate_dir = root.join("crates").join("shipping");
        fs::create_dir_all(crate_dir.join("src")).unwrap();
        fs::create_dir_all(crate_dir.join("tests")).unwrap();
        fs::write(
            crate_dir.join("Cargo.toml"),
            "[package]\nname = \"shipping\"\nversion = \"0.1.0\"\n",
        )
        .unwrap();
        fs::write(
            crate_dir.join("src").join("lib.rs"),
            "pub fn shipping() {}\n",
        )
        .unwrap();
        fs::write(
            crate_dir.join("tests").join("threshold.rs"),
            "#[test] fn ok() {}\n",
        )
        .unwrap();
        let other = root.join("crates").join("billing");
        fs::create_dir_all(other.join("src")).unwrap();
        fs::create_dir_all(other.join("tests")).unwrap();
        fs::write(
            other.join("Cargo.toml"),
            "[package]\nname = \"billing\"\nversion = \"0.1.0\"\n",
        )
        .unwrap();
        fs::write(other.join("src").join("lib.rs"), "pub fn billing() {}\n").unwrap();
        fs::write(
            other.join("tests").join("billing.rs"),
            "#[test] fn ok() {}\n",
        )
        .unwrap();

        let good = node_spec("targeted", &["shipping:threshold"], None);
        assert!(good.validate_at(Suite::Cargo, root, false).is_ok());
        let unregistered = node_spec("targeted", &["ghost:threshold"], None);
        assert!(unregistered.validate_at(Suite::Cargo, root, false).is_err());
        let missing_test = node_spec("targeted", &["shipping:missing"], None);
        assert!(missing_test.validate_at(Suite::Cargo, root, false).is_err());
        let missing_file = node_spec("targeted", &["billing:threshold"], None);
        assert!(missing_file.validate_at(Suite::Cargo, root, false).is_err());

        let explicit_dir = root.join("crates").join("explicit");
        fs::create_dir_all(explicit_dir.join("src")).unwrap();
        fs::create_dir_all(explicit_dir.join("tests")).unwrap();
        fs::write(
            explicit_dir.join("Cargo.toml"),
            "[package]\nname = \"explicit\"\nversion = \"0.1.0\"\nautotests = false\n\n[[test]]\nname = \"custom\"\npath = \"tests/custom_case.rs\"\n",
        )
        .unwrap();
        fs::write(
            explicit_dir.join("src").join("lib.rs"),
            "pub fn explicit() {}\n",
        )
        .unwrap();
        fs::write(
            explicit_dir.join("tests").join("custom_case.rs"),
            "#[test] fn ok() {}\n",
        )
        .unwrap();
        let explicit_ok = node_spec("targeted", &["explicit:custom"], None);
        assert!(explicit_ok.validate_at(Suite::Cargo, root, false).is_ok());
        let auto_disabled = node_spec("targeted", &["explicit:other"], None);
        assert!(auto_disabled
            .validate_at(Suite::Cargo, root, false)
            .is_err());

        assert_eq!(
            cargo_target_path(root, "shipping:threshold").unwrap(),
            "crates/shipping/tests/threshold.rs"
        );
    }

    #[test]
    fn cargo_target_path_rejects_workspace_root_override() {
        let dir = tempfile::tempdir().unwrap();
        let outer = dir.path();
        fs::write(
            outer.join("Cargo.toml"),
            "[workspace]\nresolver = \"2\"\nmembers = [\"inner\"]\n",
        )
        .unwrap();
        let inner = outer.join("inner");
        write_cargo_package(&inner, "inner_pkg", "", "pub fn ok() {}\n");
        fs::write(
            inner.join("tests").join("probe.rs"),
            "#[test]\nfn ok() {}\n",
        )
        .unwrap();
        let error = cargo_target_path(&inner, "inner_pkg:probe").unwrap_err();
        let message = format!("{error:#}");
        assert!(message.contains("workspace"), "unexpected error: {message}");
    }

    #[cfg(unix)]
    #[test]
    fn cargo_target_path_rejects_symlinked_test_sources() {
        use std::os::unix::fs::symlink;

        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        fs::write(
            root.join("Cargo.toml"),
            "[workspace]\nresolver = \"2\"\nmembers = [\"pkg\"]\n",
        )
        .unwrap();
        let package = root.join("pkg");
        write_cargo_package(
            &package,
            "pkg",
            "autotests = false\n\n[[test]]\nname = \"linked\"\npath = \"tests/linked.rs\"\n",
            "pub fn ok() {}\n",
        );
        fs::write(
            package.join("tests").join("real.rs"),
            "#[test]\nfn ok() {}\n",
        )
        .unwrap();
        symlink(
            package.join("tests").join("real.rs"),
            package.join("tests").join("linked.rs"),
        )
        .unwrap();
        let error = cargo_target_path(root, "pkg:linked").unwrap_err();
        let message = format!("{error:#}");
        assert!(
            message.contains("symbolic link"),
            "unexpected error: {message}"
        );
    }

    #[test]
    fn verification_060_cargo_two_packages() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        fs::write(
            root.join("Cargo.toml"),
            "[workspace]\nresolver = \"2\"\nmembers = [\"crates/shipping\", \"crates/billing\"]\n",
        )
        .unwrap();
        let shipping = root.join("crates").join("shipping");
        write_cargo_package(
            &shipping,
            "shipping",
            "",
            "pub fn shipping_fee(total: u32) -> u32 { if total >= 100 { 0 } else { 5 } }\n",
        );
        fs::write(
            shipping.join("tests").join("threshold.rs"),
            "#[test]\nfn free_shipping_threshold() { assert_eq!(shipping::shipping_fee(100), 0); }\n",
        )
        .unwrap();
        let billing = root.join("crates").join("billing");
        write_cargo_package(
            &billing,
            "billing",
            "",
            "pub fn billing_total() -> u32 { 1 }\n",
        );
        // This test must never run; writing a marker makes any accidental
        // execution of the unrelated package detectable.
        fs::write(
            billing.join("tests").join("billing.rs"),
            "#[test]\nfn unrelated_billing_case() {\n    std::fs::write(concat!(env!(\"CARGO_MANIFEST_DIR\"), \"/billing-ran.marker\"), \"ran\").unwrap();\n    panic!(\"unrelated billing test must never run\");\n}\n",
        )
        .unwrap();

        let cargo = cargo_program();
        let isolated = tempfile::Builder::new()
            .prefix("navo-cargo-smoke-target-")
            .tempdir()
            .unwrap();
        // Generate an offline lockfile for the temporary workspace fixture.
        let mut lock = std::process::Command::new(&cargo);
        lock.arg("generate-lockfile")
            .arg("--offline")
            .current_dir(root)
            .env("CARGO_NET_OFFLINE", "true")
            .env("CARGO_TARGET_DIR", isolated.path())
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped());
        hide_console(&mut lock);
        let lock_output = lock
            .output()
            .expect("cannot launch cargo generate-lockfile");
        assert!(
            lock_output.status.success(),
            "cargo generate-lockfile failed: {}",
            String::from_utf8_lossy(&lock_output.stderr)
        );
        assert!(root.join("Cargo.lock").is_file());

        assert_eq!(
            cargo_target_path(root, "shipping:threshold").unwrap(),
            "crates/shipping/tests/threshold.rs"
        );
        assert_eq!(
            cargo_target_path(root, "billing:billing").unwrap(),
            "crates/billing/tests/billing.rs"
        );

        let spec = node_spec("targeted", &["shipping:threshold"], None);
        spec.validate_at(Suite::Cargo, root, false).unwrap();
        let args = spec.args(Suite::Cargo).unwrap();
        assert_eq!(
            args,
            vec![
                "test",
                "--locked",
                "-p",
                "shipping",
                "--test",
                "threshold",
                "--color",
                "never"
            ]
        );

        let mut run = std::process::Command::new(&cargo);
        run.args(&args)
            .current_dir(root)
            .env("CARGO_NET_OFFLINE", "true")
            .env("CARGO_TARGET_DIR", isolated.path())
            .env("CARGO_INCREMENTAL", "0")
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped());
        hide_console(&mut run);
        let output = run.output().expect("cannot launch targeted cargo test");
        assert!(
            output.status.success(),
            "targeted cargo test failed:\nstdout:\n{}\nstderr:\n{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        assert!(
            !billing.join("billing-ran.marker").exists(),
            "unrelated billing test was executed"
        );
    }
}
