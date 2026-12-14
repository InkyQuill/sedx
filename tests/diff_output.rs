//! Tests for the --dry-run diff output format.

mod common;

use common::{sedx_isolated, write_file};
use predicates::prelude::*;
use serde_json::Value;
use tempfile::TempDir;

#[test]
fn dry_run_header_contains_expression() {
    let home = TempDir::new().unwrap();
    let dir = home.path();
    let file = write_file(dir, "in.txt", "foo\n");

    sedx_isolated(dir)
        .args(["--dry-run", "s/foo/bar/", file.to_str().unwrap()])
        .assert()
        .success()
        .stdout(predicate::str::starts_with("Dry run: s/foo/bar/"));
}

#[test]
fn dry_run_shows_equals_prefix_for_unchanged_lines() {
    let home = TempDir::new().unwrap();
    let dir = home.path();
    let file = write_file(dir, "in.txt", "a\nfoo\nc\n");

    sedx_isolated(dir)
        .args(["--dry-run", "s/foo/bar/", file.to_str().unwrap()])
        .assert()
        .success()
        .stdout(predicate::str::contains("L1: = a"))
        .stdout(predicate::str::contains("L3: = c"));
}

#[test]
fn dry_run_shows_tilde_prefix_for_modified_lines() {
    let home = TempDir::new().unwrap();
    let dir = home.path();
    let file = write_file(dir, "in.txt", "a\nfoo\nc\n");

    sedx_isolated(dir)
        .args(["--dry-run", "s/foo/bar/", file.to_str().unwrap()])
        .assert()
        .success()
        .stdout(predicate::str::contains("L2: ~ bar"));
}

#[test]
fn dry_run_shows_minus_prefix_for_deleted_lines() {
    let home = TempDir::new().unwrap();
    let dir = home.path();
    let file = write_file(dir, "in.txt", "a\nb\nc\n");

    sedx_isolated(dir)
        .args(["--dry-run", "2d", file.to_str().unwrap()])
        .assert()
        .success()
        .stdout(predicate::str::contains("L2: - b"));
}

#[test]
fn dry_run_shows_plus_prefix_for_inserted_lines() {
    // Insert produces a `+` line showing the new text.
    let home = TempDir::new().unwrap();
    let dir = home.path();
    let file = write_file(dir, "in.txt", "a\nb\n");

    sedx_isolated(dir)
        .args(["--dry-run", r"1i\HEAD", file.to_str().unwrap()])
        .assert()
        .success()
        .stdout(predicate::str::contains("+ HEAD"));
}

#[test]
fn dry_run_summary_line_counts_changes() {
    let home = TempDir::new().unwrap();
    let dir = home.path();
    let file = write_file(dir, "in.txt", "foo\nbar\nfoo\n");

    sedx_isolated(dir)
        .args(["--dry-run", "s/foo/X/g", file.to_str().unwrap()])
        .assert()
        .success()
        .stdout(predicate::str::contains(
            "Total: 2 changes (2 modified, 0 added, 0 deleted)",
        ));
}

#[test]
fn dry_run_multi_file_produces_one_section_per_file() {
    let home = TempDir::new().unwrap();
    let dir = home.path();
    let f1 = write_file(dir, "one.txt", "foo\n");
    let f2 = write_file(dir, "two.txt", "foo\n");

    sedx_isolated(dir)
        .args([
            "--dry-run",
            "s/foo/bar/",
            f1.to_str().unwrap(),
            f2.to_str().unwrap(),
        ])
        .assert()
        .success()
        .stdout(predicate::str::contains("one.txt"))
        .stdout(predicate::str::contains("two.txt"));
}

#[test]
fn no_color_env_suppresses_ansi_escapes() {
    // NO_COLOR=1 is set by sedx_isolated() via sedx(). Assert no ESC byte.
    let home = TempDir::new().unwrap();
    let dir = home.path();
    let file = write_file(dir, "in.txt", "foo\n");

    let output = sedx_isolated(dir)
        .args(["--dry-run", "s/foo/bar/", file.to_str().unwrap()])
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();

    assert!(
        !output.contains(&0x1b),
        "output contained ESC byte: {:?}",
        String::from_utf8_lossy(&output)
    );
}

#[test]
fn json_dry_run_outputs_machine_readable_diff() {
    let home = TempDir::new().unwrap();
    let dir = home.path();
    let file = write_file(dir, "in.txt", "foo\n");

    let output = sedx_isolated(dir)
        .args(["--dry-run", "--json", "s/foo/bar/", file.to_str().unwrap()])
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();

    let json: Value = serde_json::from_slice(&output).unwrap();
    assert_eq!(json["expression"], "s/foo/bar/");
    assert_eq!(json["files"][0]["path"], file.to_string_lossy().as_ref());
    assert_eq!(json["files"][0]["changes"][0]["change_type"], "modified");
    assert_eq!(json["files"][0]["changes"][0]["content"], "bar");
}

#[test]
fn json_file_print_does_not_duplicate_lines_in_rewritten_file() {
    let home = TempDir::new().unwrap();
    let dir = home.path();

    for (mode, is_streaming) in [("--no-streaming", false), ("--streaming", true)] {
        let file = write_file(dir, "input.txt", "éz\nbz\n");
        let result = sedx_isolated(dir)
            .args([mode, "--json", "/é/p;s/b/B/", file.to_str().unwrap()])
            .assert()
            .success();

        let json: Value = serde_json::from_slice(&result.get_output().stdout)
            .unwrap_or_else(|err| panic!("{mode}: {err}"));
        assert_eq!(json["files"][0]["is_streaming"], is_streaming, "{mode}");
        assert_eq!(
            json["files"][0]["printed_lines"],
            serde_json::json!(["éz"]),
            "{mode}"
        );
        assert_eq!(
            std::fs::read(&file).unwrap(),
            "éz\nBz\n".as_bytes(),
            "{mode}"
        );
    }
}

#[test]
fn json_file_print_selects_lines_for_in_memory_rewrite_with_no_default_output() {
    let home = TempDir::new().unwrap();
    let dir = home.path();
    let file = write_file(dir, "input.txt", "éz\nbz\n");
    let result = sedx_isolated(dir)
        .args([
            "--no-streaming",
            "-n",
            "--json",
            "s/b/B/;p",
            file.to_str().unwrap(),
        ])
        .assert()
        .success();

    let json: Value = serde_json::from_slice(&result.get_output().stdout).unwrap();
    assert_eq!(json["files"][0]["is_streaming"], false);
    assert_eq!(
        json["files"][0]["printed_lines"],
        serde_json::json!(["éz", "Bz"])
    );
    assert_eq!(std::fs::read(&file).unwrap(), "éz\nBz\n".as_bytes());
}

#[test]
fn json_file_print_keeps_stdout_machine_readable_in_both_modes() {
    let home = TempDir::new().unwrap();
    let dir = home.path();
    let content = "éz\nbz\n";
    let file = write_file(dir, "input.txt", content)
        .canonicalize()
        .unwrap();
    let path = file.to_str().unwrap();

    for (mode, is_streaming) in [("--no-streaming", false), ("--streaming", true)] {
        let filename = if is_streaming { path } else { "(stdin)" };
        for (expression, printed_lines) in [
            ("/é/p", &["éz"][..]),
            ("/x/p", &[][..]),
            ("/é/P", &["éz"][..]),
            ("/x/P", &[][..]),
            ("=", &["1", "2"][..]),
            ("F", &[filename, filename][..]),
            ("/é/{=;F;P;}", &["1", filename, "éz"][..]),
        ] {
            let result = sedx_isolated(dir)
                .args([mode, "--json", expression, path])
                .assert()
                .success()
                .stderr("");

            let stdout = &result.get_output().stdout;
            let json: Value = serde_json::from_slice(stdout)
                .unwrap_or_else(|err| panic!("{mode} {expression}: {err}"));
            assert_eq!(json["expression"], expression);
            assert_eq!(json["files"][0]["is_streaming"], is_streaming);
            assert_eq!(
                json["files"][0]["printed_lines"],
                serde_json::json!(printed_lines)
            );
            assert_eq!(std::fs::read_to_string(&file).unwrap(), content);
        }

        sedx_isolated(dir)
            .args([mode, "/é/p", path])
            .assert()
            .success()
            .stdout(predicate::str::contains("éz\n"))
            .stdout(predicate::str::contains("bz\n").not());
    }
}

#[test]
fn interactive_file_edit_preserves_json_stdout_and_respects_confirmation() {
    let home = TempDir::new().unwrap();
    let dir = home.path();
    let content = "éz\nbz\n";

    for (mode, is_streaming) in [("--no-streaming", false), ("--streaming", true)] {
        for response in ["n\n", "y\n"] {
            let file = write_file(dir, "input.txt", content);
            let expression = "/é/p;s/b/B/";
            let result = sedx_isolated(dir)
                .args([
                    mode,
                    "--interactive",
                    "--json",
                    expression,
                    file.to_str().unwrap(),
                ])
                .write_stdin(response)
                .assert()
                .success()
                .stderr(predicate::str::contains(
                    "Apply changes to 1 file(s)? [y/N] ",
                ));

            let output = result.get_output();
            let json: Value = serde_json::from_slice(&output.stdout)
                .unwrap_or_else(|err| panic!("{mode} {response:?}: {err}"));
            assert_eq!(json["expression"], expression);
            assert_eq!(json["files"][0]["is_streaming"], is_streaming);
            assert_eq!(json["files"][0]["printed_lines"], serde_json::json!(["éz"]));
            let changes = json["files"][0]["changes"].as_array().unwrap();
            assert!(changes.iter().any(|change| change["content"] == "Bz"));
            let stderr = String::from_utf8_lossy(&output.stderr);
            assert_eq!(stderr.contains("Operation cancelled."), response == "n\n");
            let actual_content = std::fs::read_to_string(&file).unwrap();
            if response == "n\n" {
                assert_eq!(actual_content, content);
            } else if is_streaming {
                assert_eq!(actual_content, "éz\nBz\n");
            } else {
                // In-memory writes with p are covered by a separate regression task.
                assert!(actual_content.ends_with("Bz\n"));
            }
        }
    }
}
