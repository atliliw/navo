//! Focused unit tests for the searchable catalog, search pages and line reads.

use super::*;

use std::fs;
use std::path::Path;

fn write_file(root: &Path, relative: &str, content: &str) {
    let path = root.join(relative);
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).unwrap();
    }
    fs::write(path, content).unwrap();
}

fn write_bytes(root: &Path, relative: &str, bytes: &[u8]) {
    let path = root.join(relative);
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).unwrap();
    }
    fs::write(path, bytes).unwrap();
}

fn catalog(paths: &[&str]) -> Catalog {
    Catalog::new(paths.iter().map(|path| (*path).to_string()).collect())
}

#[test]
fn search_is_case_insensitive_literal_and_prioritizes_path_matches() {
    let repo = tempfile::tempdir().unwrap();
    write_file(repo.path(), "src/NeedleFeature.rs", "const value = 1;\n");
    write_file(
        repo.path(),
        "src/other.rs",
        "const needle = 'literal .* value';\nconst plain = 2;\n",
    );
    let catalog = catalog(&["src/other.rs", "src/NeedleFeature.rs"]);

    let output = catalog.search(repo.path(), "NEEDLE", "", 0).unwrap();
    let path_at = output.find("src/NeedleFeature.rs").expect("path hit");
    let code_at = output.find("src/other.rs:1:").expect("code hit");
    assert!(path_at < code_at, "path hits must come first:\n{output}");

    let literal = catalog.search(repo.path(), ".*", "", 0).unwrap();
    assert!(literal.contains("literal .* value"), "{literal}");
    assert!(
        !literal.contains("const plain"),
        "a literal query must not behave like a regular expression:\n{literal}"
    );
}

#[test]
fn search_paginates_deterministically_and_resumes_with_offset() {
    let repo = tempfile::tempdir().unwrap();
    let mut content = String::new();
    for number in 1..=25 {
        content.push_str(&format!("let Needle = {number};\n"));
    }
    write_file(repo.path(), "src/many.rs", &content);
    let catalog = catalog(&["src/many.rs"]);

    let (first, first_count) = catalog.search_page(repo.path(), "needle", "", 0).unwrap();
    let (first_again, first_count_again) =
        catalog.search_page(repo.path(), "needle", "", 0).unwrap();
    assert_eq!(first, first_again);
    assert_eq!(first_count, 20);
    assert_eq!(first_count, first_count_again);
    assert_eq!(
        first
            .lines()
            .filter(|line| line.starts_with("src/"))
            .count(),
        20
    );
    assert!(first.contains("src/many.rs:1:"), "{first}");
    assert!(first.contains("src/many.rs:20:"), "{first}");
    assert!(!first.contains("src/many.rs:21:"), "{first}");
    assert!(first.contains("Next offset: 20"), "{first}");

    let (second, second_count) = catalog.search_page(repo.path(), "needle", "", 20).unwrap();
    assert_eq!(second_count, 5);
    assert_eq!(
        second
            .lines()
            .filter(|line| line.starts_with("src/"))
            .count(),
        5
    );
    assert!(second.contains("src/many.rs:21:"), "{second}");
    assert!(second.contains("src/many.rs:25:"), "{second}");
    assert!(!second.contains("src/many.rs:20:"), "{second}");
    assert!(!second.contains("Next offset:"), "{second}");

    let (beyond, beyond_count) = catalog.search_page(repo.path(), "needle", "", 100).unwrap();
    assert_eq!(beyond_count, 0);
    assert!(beyond.contains("No matches"), "{beyond}");
    assert!(!beyond.contains("Next offset:"), "{beyond}");
}

#[test]
fn search_and_read_exclude_credentials_binary_unsafe_and_filtered_paths() {
    let repo = tempfile::tempdir().unwrap();
    let secret = "const api_key = \"sk-secretvalue1234567890\";\nconst LEAK_NEEDLE = 1;\n";
    write_file(repo.path(), "src/secret.rs", secret);
    write_file(repo.path(), "src/good.rs", "const GOOD_NEEDLE = 1;\n");
    write_bytes(
        repo.path(),
        "src/binary.rs",
        b"binary\0BINARY_NEEDLE\0content",
    );
    write_file(repo.path(), "src/normal.rs", "export const normal = 1;\n");
    write_file(
        repo.path(),
        "node_modules/pkg/index.js",
        "const DEP_NEEDLE = 1;\n",
    );
    write_file(repo.path(), ".env", "TOKEN=secret\n");
    write_file(repo.path(), "package.json", "{\"name\":\"demo\"}\n");

    let catalog = Catalog::new(vec![
        "src/secret.rs".into(),
        "src/good.rs".into(),
        "src/binary.rs".into(),
        "src/normal.rs".into(),
        "../outside.rs".into(),
        "node_modules/pkg/index.js".into(),
        ".env".into(),
        "package.json".into(),
    ]);
    assert!(catalog.contains("src/good.rs"));
    assert!(catalog.contains("src/secret.rs"));
    for unsafe_path in [
        "../outside.rs",
        "node_modules/pkg/index.js",
        ".env",
        "package.json",
    ] {
        assert!(
            !catalog.contains(unsafe_path),
            "unsafe path must not enter the catalog: {unsafe_path}"
        );
    }

    let good = catalog.search(repo.path(), "GOOD_NEEDLE", "", 0).unwrap();
    assert!(good.contains("src/good.rs:1:"), "{good}");

    for query in [
        "LEAK_NEEDLE",
        "secret",
        "BINARY_NEEDLE",
        "OUTSIDE_NEEDLE",
        "DEP_NEEDLE",
    ] {
        let output = catalog.search(repo.path(), query, "", 0).unwrap();
        assert!(!output.contains("src/secret.rs"), "{output}");
        assert!(!output.contains("src/binary.rs"), "{output}");
        assert!(!output.contains("outside.rs"), "{output}");
        assert!(!output.contains("node_modules"), "{output}");
        assert!(!output.contains("sk-secretvalue"), "{output}");
    }

    let error = catalog
        .read(repo.path(), "src/secret.rs", 1, 2)
        .unwrap_err()
        .to_string();
    assert_eq!(error, "Requested file is not available");
    assert!(!error.contains("secretvalue"));

    let unsafe_read = catalog
        .read(repo.path(), ".env", 1, 2)
        .unwrap_err()
        .to_string();
    assert_eq!(unsafe_read, "Requested file is not available");
}

#[test]
fn catalog_searches_paths_beyond_the_initial_manifest_limit() {
    let repo = tempfile::tempdir().unwrap();
    // The 1501st safe tracked path is outside the 1500-path initial manifest.
    let mut paths = Vec::new();
    for number in 0..1501 {
        let path = format!("src/bulk/f_{number:04}.rs");
        let content = if number == 1500 {
            "export const value = 1500;\nconst LATE_BEYOND_MANIFEST_MARKER = 1;\n".to_string()
        } else {
            format!("export const value = {number};\n")
        };
        write_file(repo.path(), &path, &content);
        paths.push(path);
    }
    paths.reverse();
    let catalog = Catalog::new(paths);

    let output = catalog
        .search(repo.path(), "late_beyond_manifest_marker", "", 0)
        .unwrap();
    assert!(output.contains("src/bulk/f_1500.rs:2:"), "{output}");
    assert!(output.contains("LATE_BEYOND_MANIFEST_MARKER"), "{output}");
}

#[test]
fn search_filters_by_prefix_and_clips_long_lines() {
    let repo = tempfile::tempdir().unwrap();
    write_file(repo.path(), "src/app.rs", "const PREFIX_TARGET = 1;\n");
    write_file(repo.path(), "src2/app.rs", "const PREFIX_TARGET = 2;\n");
    write_file(repo.path(), "lib/app.rs", "const PREFIX_TARGET = 3;\n");
    let long_line = format!("{}LONG_TARGET{}", "a".repeat(300), "b".repeat(300));
    write_file(repo.path(), "src/long.rs", &format!("{long_line}\n"));
    let catalog = catalog(&["src/app.rs", "src2/app.rs", "lib/app.rs", "src/long.rs"]);

    let output = catalog
        .search(repo.path(), "prefix_target", "src", 0)
        .unwrap();
    assert!(output.contains("src/app.rs:1:"), "{output}");
    assert!(!output.contains("src2/app.rs"), "{output}");
    assert!(!output.contains("lib/app.rs"), "{output}");

    let case_prefix = catalog
        .search(repo.path(), "prefix_target", "SRC/", 0)
        .unwrap();
    assert!(case_prefix.contains("src/app.rs:1:"), "{case_prefix}");
    assert!(!case_prefix.contains("src2/app.rs"), "{case_prefix}");

    let clipped = catalog
        .search(repo.path(), "long_target", "src", 0)
        .unwrap();
    let hit_line = clipped
        .lines()
        .find(|line| line.starts_with("src/long.rs:1:"))
        .expect("long line hit");
    let excerpt = hit_line
        .strip_prefix("src/long.rs:1: ")
        .expect("excerpt prefix");
    assert!(excerpt.contains("LONG_TARGET"), "{excerpt}");
    assert!(
        excerpt.chars().count() <= MAX_EXCERPT_CHARS + 6,
        "excerpt must be bounded: {} chars",
        excerpt.chars().count()
    );
}

#[test]
fn read_returns_bounded_one_based_inclusive_line_ranges() {
    let repo = tempfile::tempdir().unwrap();
    let mut content = String::new();
    for number in 1..=250 {
        content.push_str(&format!("line-{number}\n"));
    }
    write_file(repo.path(), "src/lines.rs", &content);
    let catalog = catalog(&["src/lines.rs"]);

    let middle = catalog.read(repo.path(), "src/lines.rs", 2, 4).unwrap();
    assert!(middle.contains("lines 2-4 of 250"), "{middle}");
    assert!(middle.contains("2: line-2"), "{middle}");
    assert!(middle.contains("3: line-3"), "{middle}");
    assert!(middle.contains("4: line-4"), "{middle}");
    assert!(!middle.contains("1: line-1"), "{middle}");
    assert!(!middle.contains("5: line-5"), "{middle}");

    let default_window = catalog.read(repo.path(), "src/lines.rs", 2, 0).unwrap();
    assert!(
        default_window.contains("lines 2-81 of 250"),
        "{default_window}"
    );
    assert!(default_window.contains("2: line-2"), "{default_window}");
    assert!(default_window.contains("81: line-81"), "{default_window}");
    assert!(!default_window.contains("82: line-82"), "{default_window}");

    let capped = catalog.read(repo.path(), "src/lines.rs", 1, 500).unwrap();
    assert!(capped.contains("lines 1-200 of 250"), "{capped}");
    assert!(capped.contains("200: line-200"), "{capped}");
    assert!(!capped.contains("201: line-201"), "{capped}");
    assert!(capped.contains("range limited to 200 lines"), "{capped}");

    let tail = catalog.read(repo.path(), "src/lines.rs", 250, 500).unwrap();
    assert!(tail.contains("lines 250-250 of 250"), "{tail}");
    assert!(tail.contains("250: line-250"), "{tail}");

    let beyond = catalog.read(repo.path(), "src/lines.rs", 251, 0).unwrap();
    assert!(beyond.contains("no lines in requested range"), "{beyond}");

    assert!(catalog.read(repo.path(), "src/lines.rs", 0, 2).is_err());
    assert!(catalog.read(repo.path(), "src/lines.rs", 5, 4).is_err());
    let missing = catalog
        .read(repo.path(), "src/missing.rs", 1, 2)
        .unwrap_err()
        .to_string();
    assert_eq!(missing, "Requested file is not available");
}

#[test]
fn search_rejects_invalid_inputs_without_echoing_them() {
    let repo = tempfile::tempdir().unwrap();
    write_file(repo.path(), "src/app.rs", "const app = 1;\n");
    let catalog = catalog(&["src/app.rs"]);

    let long_query = "q".repeat(MAX_QUERY_BYTES + 1);
    let repeated = "q".repeat(MAX_QUERY_BYTES);
    for (query, prefix) in [
        ("   ", ""),
        (long_query.as_str(), ""),
        ("line\nbreak", ""),
        ("app", "../src"),
        ("app", "/absolute"),
    ] {
        let error = catalog
            .search(repo.path(), query, prefix, 0)
            .unwrap_err()
            .to_string();
        assert!(!error.contains(repeated.as_str()), "{error}");
        assert!(!error.contains("line\nbreak"), "{error}");
        assert!(!error.contains("../src"), "{error}");
        assert!(!error.contains("/absolute"), "{error}");
    }

    let missing_root = tempfile::tempdir().unwrap();
    let uncreated = missing_root.path().join("does-not-exist");
    let error = catalog
        .search(&uncreated, "app", "", 0)
        .unwrap_err()
        .to_string();
    assert_eq!(error, "Project workspace is unavailable");
    assert!(!error.contains("does-not-exist"), "{error}");
}
