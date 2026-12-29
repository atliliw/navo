//! Path safety policy for project-scope parallel coding changes.
//!
//! Defines the extension allowlist, denied directory and basename lists and
//! validates new file paths before any content is written. Existing approved
//! paths share the hidden, dependency and automation checks through
//! `is_safe_source_path`.

use anyhow::{anyhow, bail, Result};

use crate::delivery::api_patch;

/// Source and test extensions allowed in project scope and for new files.
const ALLOWED_SOURCE_EXTENSIONS: &[&str] = &[
    "js", "mjs", "cjs", "jsx", "ts", "tsx", "mts", "cts", "py", "pyi", "rs", "go", "java", "kt",
    "kts", "rb", "php", "cs", "c", "h", "cc", "cpp", "cxx", "hpp", "hh", "swift", "m", "mm",
    "scala", "vue", "svelte", "sql", "html", "htm", "css", "scss", "less",
];

/// Directories that never accept new files even outside hidden components.
const DENIED_DIR_COMPONENTS: &[&str] = &[
    "node_modules",
    "vendor",
    "dist",
    "build",
    "coverage",
    "out",
    "bower_components",
    "site-packages",
    "target",
    "venv",
    "__pycache__",
    "pods",
];

/// Exact file names treated as metadata, dependency manifests or automation.
const DENIED_FILE_NAMES: &[&str] = &[
    "package.json",
    "package-lock.json",
    "npm-shrinkwrap.json",
    "yarn.lock",
    "pnpm-lock.yaml",
    "bun.lock",
    "bun.lockb",
    "cargo.toml",
    "cargo.lock",
    "pyproject.toml",
    "poetry.lock",
    "pipfile",
    "pipfile.lock",
    "uv.lock",
    "setup.py",
    "setup.cfg",
    "go.mod",
    "go.sum",
    "go.work",
    "go.work.sum",
    "gemfile",
    "gemfile.lock",
    "composer.json",
    "composer.lock",
    "pom.xml",
    "build.gradle",
    "build.gradle.kts",
    "settings.gradle",
    "settings.gradle.kts",
    "gradle.properties",
    "gradlew",
    "gradlew.bat",
    "makefile",
    "gnumakefile",
    "cmakelists.txt",
    "meson.build",
    "justfile",
    "build.rs",
    "dockerfile",
    "docker-compose.yml",
    "docker-compose.yaml",
    "compose.yml",
    "compose.yaml",
    "jenkinsfile",
    "azure-pipelines.yml",
    "appveyor.yml",
    "renovate.json",
    "dependabot.yml",
    "tsconfig.json",
    "jsconfig.json",
    "noxfile.py",
    "fabfile.py",
    ".gitignore",
    ".gitattributes",
    ".gitmodules",
    ".editorconfig",
    ".dockerignore",
    ".npmignore",
    ".npmrc",
    ".yarnrc",
    ".yarnrc.yml",
    ".prettierrc",
    ".eslintrc",
    ".babelrc",
];

/// Tool configuration name prefixes rejected as automation or metadata.
const DENIED_CONFIG_PREFIXES: &[&str] = &[
    "eslint.config.",
    "prettier.config.",
    "vite.config.",
    "vitest.config.",
    "vitest.workspace.",
    "jest.config.",
    "webpack.config.",
    "rollup.config.",
    "babel.config.",
    "tailwind.config.",
    "postcss.config.",
    "next.config.",
    "nuxt.config.",
    "svelte.config.",
    "astro.config.",
    "playwright.config.",
    "cypress.config.",
    "karma.conf.",
    "gruntfile.",
    "gulpfile.",
    "esbuild.config.",
    "rsbuild.config.",
    "tsup.config.",
    "unbuild.config.",
];

/// True when `path` has an allowed source or test file extension and does not
/// target hidden, dependency, metadata or automation paths.
pub(in crate::parallel::coding) fn is_safe_source_path(path: &str) -> bool {
    let Some(name) = path.rsplit('/').next() else {
        return false;
    };
    let Some((_, extension)) = name.rsplit_once('.') else {
        return false;
    };
    if !ALLOWED_SOURCE_EXTENSIONS.contains(&extension.to_ascii_lowercase().as_str()) {
        return false;
    }
    if is_denied_basename(name) {
        return false;
    }
    path.split('/').all(|part| {
        !part.starts_with('.')
            && !DENIED_DIR_COMPONENTS.contains(&part.to_ascii_lowercase().as_str())
    })
}

/// Validate a new file path against path safety and policy rules.
pub(super) fn validate_new_path(raw: &str) -> Result<String> {
    let normalized = api_patch::validate_path(raw)
        .map_err(|err| anyhow!("Invalid new file path '{}': {err:#}", clip(raw)))?;
    if normalized != raw {
        bail!("New file path is not normalized: {}", clip(raw));
    }
    for part in normalized.split('/') {
        if part.starts_with('.') {
            bail!(
                "Hidden, metadata or automation paths are not allowed for new files: {}",
                clip(&normalized)
            );
        }
        if part.ends_with('.') || part.ends_with(' ') {
            bail!(
                "New file path contains a trailing dot or space: {}",
                clip(&normalized)
            );
        }
        if part
            .chars()
            .any(|ch| matches!(ch, '<' | '>' | '"' | '|' | '?' | '*' | ':') || ch.is_control())
        {
            bail!(
                "New file path contains unsupported characters: {}",
                clip(&normalized)
            );
        }
        reject_windows_reserved_name(part, &normalized)?;
        let lower = part.to_ascii_lowercase();
        if DENIED_DIR_COMPONENTS.contains(&lower.as_str()) {
            bail!(
                "Dependency or generated directories are not allowed for new files: {}",
                clip(&normalized)
            );
        }
    }
    check_basename_policy(&normalized)?;
    if !is_safe_source_path(&normalized) {
        bail!(
            "New files must be safe source or test files with a supported extension: {}",
            clip(&normalized)
        );
    }
    Ok(normalized)
}

/// Reject Windows device names even when an extension or trailing dot is used.
fn reject_windows_reserved_name(part: &str, path: &str) -> Result<()> {
    let stem = part
        .split('.')
        .next()
        .unwrap_or("")
        .trim_end_matches(['.', ' ']);
    let upper = stem.to_ascii_uppercase();
    let is_numbered = upper.len() == 4
        && (upper.starts_with("COM") || upper.starts_with("LPT"))
        && matches!(upper.as_bytes()[3], b'1'..=b'9');
    if matches!(upper.as_str(), "CON" | "PRN" | "AUX" | "NUL") || is_numbered {
        bail!(
            "New file path uses a reserved Windows device name: {}",
            clip(path)
        );
    }
    Ok(())
}

/// Reject metadata, dependency manifest, automation and tool config names.
fn check_basename_policy(path: &str) -> Result<()> {
    let name = path.rsplit('/').next().unwrap_or(path);
    if is_denied_basename(name) {
        bail!(
            "Metadata, dependency or automation files are not allowed as new files: {}",
            clip(path)
        );
    }
    Ok(())
}

/// True when a file basename is metadata, dependency or automation config.
fn is_denied_basename(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    DENIED_FILE_NAMES.contains(&lower.as_str())
        || DENIED_CONFIG_PREFIXES
            .iter()
            .any(|prefix| lower.starts_with(prefix))
        || (lower.starts_with("requirements")
            && (lower.ends_with(".txt") || lower.ends_with(".in")))
}

/// Case-folded duplicate key on case-insensitive Windows filesystems.
pub(super) fn path_key(path: &str) -> String {
    if cfg!(windows) {
        path.to_lowercase()
    } else {
        path.to_owned()
    }
}

/// True when two normalized keys are equal or one is a directory prefix of
/// the other (a file cannot also be a directory).
pub(super) fn paths_conflict(left: &str, right: &str) -> bool {
    left == right || is_prefix_parent(left, right) || is_prefix_parent(right, left)
}

fn is_prefix_parent(parent: &str, child: &str) -> bool {
    child.len() > parent.len()
        && child.starts_with(parent)
        && child.as_bytes().get(parent.len()) == Some(&b'/')
}

/// Bound paths echoed in error messages.
pub(super) fn clip(text: &str) -> String {
    const MAX_ERROR_PATH_CHARS: usize = 120;
    if text.chars().count() <= MAX_ERROR_PATH_CHARS {
        return text.to_owned();
    }
    let clipped: String = text.chars().take(MAX_ERROR_PATH_CHARS).collect();
    format!("{clipped}...")
}
