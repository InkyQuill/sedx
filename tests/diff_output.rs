//! Tests for the --dry-run diff output format.

mod common;

use common::{read_file, sedx_isolated, write_file};
use predicates::prelude::*;
use sedx::{Command, FileProcessor, RegexFlavor};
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
    assert_eq!(
        json["files"][0]["path"],
        file.canonicalize().unwrap().to_string_lossy().as_ref()
    );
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
fn json_streaming_print_selects_lines_for_rewrite_with_no_default_output() {
    let home = TempDir::new().unwrap();
    let dir = home.path();

    for (expression, expected_file, expected_prints) in [
        ("s/b/B/;p", "éz\nBz\n", &["éz", "Bz"][..]),
        ("/é/p", "éz\n", &["éz"][..]),
        ("0,/é/p", "éz\n", &["éz"][..]),
        ("/b/,$p", "bz\n", &["bz"][..]),
        ("1,+1p", "éz\nbz\n", &["éz", "bz"][..]),
        ("2!p", "éz\n", &["éz"][..]),
        ("/b/!p", "éz\n", &["éz"][..]),
        ("{{2!p}}", "éz\n", &["éz"][..]),
        ("/x/p", "", &[][..]),
        ("p", "éz\nbz\n", &["éz", "bz"][..]),
        ("p;p", "éz\néz\nbz\nbz\n", &["éz", "éz", "bz", "bz"][..]),
        (
            "p;s/b/B/;p",
            "éz\néz\nbz\nBz\n",
            &["éz", "éz", "bz", "Bz"][..],
        ),
        ("s/b/B/;/B/p", "Bz\n", &["Bz"][..]),
        ("2{p;s/b/B/;p;}", "bz\nBz\n", &["bz", "Bz"][..]),
        ("1{1{p}}", "éz\n", &["éz"][..]),
        ("1{z;p};2p", "\nbz\n", &["", "bz"][..]),
        ("1{z;/^$/p};2p", "\nbz\n", &["", "bz"][..]),
        (
            "{p;{/é/z};p}",
            "éz\n\nbz\nbz\n",
            &["éz", "", "bz", "bz"][..],
        ),
        (
            "2{p;s/b/B/;2{2{p}};p}",
            "bz\nBz\nBz\n",
            &["bz", "Bz", "Bz"][..],
        ),
        ("1{2{p};p}", "éz\n", &["éz"][..]),
        ("1{p;1{d};p};p", "éz\nbz\n", &["éz", "bz"][..]),
        ("1d;p", "bz\n", &["bz"][..]),
        ("p;1q;p", "éz\n", &["éz"][..]),
        ("p;1{d;p;};p", "éz\nbz\nbz\n", &["éz", "bz", "bz"][..]),
        ("1{p;q;p;};p", "éz\n", &["éz"][..]),
        ("1c\\X\np", "X\nbz\n", &["bz"][..]),
        ("p;1c\\X\np", "éz\nX\nbz\nbz\n", &["éz", "bz", "bz"][..]),
        ("1{1c\\X\n};p", "X\nbz\n", &["bz"][..]),
        ("1,2c\\X\np", "X\n", &[][..]),
        ("1c\\X\nn;p", "X\n", &[][..]),
        ("p;2{n;};p", "éz\néz\nbz\n", &["éz", "éz", "bz"][..]),
        ("p;2{N;};p", "éz\néz\nbz\n", &["éz", "éz", "bz"][..]),
        ("1{n;};p", "bz\n", &["bz"][..]),
        ("1{N;};p", "éz\nbz\n", &["éz\nbz"][..]),
    ] {
        let file = write_file(dir, "input.txt", "éz\nbz\n");
        let result = sedx_isolated(dir)
            .args(["--streaming", "-n", "--json", expression])
            .arg(&file)
            .assert()
            .success()
            .stderr("");

        let json: Value = serde_json::from_slice(&result.get_output().stdout)
            .unwrap_or_else(|err| panic!("{expression}: {err}"));
        assert_eq!(json["expression"], expression);
        assert_eq!(json["files"][0]["is_streaming"], true);
        assert_eq!(
            json["files"][0]["printed_lines"],
            serde_json::json!(expected_prints),
            "{expression}"
        );
        assert_eq!(
            std::fs::read(&file).unwrap(),
            expected_file.as_bytes(),
            "{expression}"
        );
    }
}

#[test]
fn streaming_reports_substitution_prints_in_command_order() {
    let home = TempDir::new().unwrap();
    let dir = home.path();
    let input = "éz\nbz\n";

    // GNU sed 4.10 (LC_ALL=C.UTF-8, -n -i) writes every print in order.
    for (expression, expected_prints) in [
        ("s/b/B/p;s/B/C/;p", &["éz", "Bz", "Cz"][..]),
        ("{s/b/B/p;s/B/C/;p;}", &["éz", "Bz", "Cz"]),
        (
            "p;s/b/B/p;{s/B/C/p;};p",
            &["éz", "éz", "bz", "Bz", "Cz", "Cz"],
        ),
        ("s/b/B/p", &["Bz"]),
    ] {
        let file = write_file(dir, "input.txt", input);
        for dry_run in [true, false] {
            let mut command = sedx_isolated(dir);
            command
                .env("LC_ALL", "C.UTF-8")
                .args(["-B", "--streaming", "-n", "--json"]);
            if dry_run {
                command.arg("--dry-run");
            }
            let result = command
                .arg(expression)
                .arg(&file)
                .assert()
                .success()
                .stderr("");
            let json: Value = serde_json::from_slice(&result.get_output().stdout)
                .unwrap_or_else(|err| panic!("{expression}, dry_run={dry_run}: {err}"));
            assert_eq!(json["files"][0]["is_streaming"], true);
            assert_eq!(
                json["files"][0]["printed_lines"],
                serde_json::json!(expected_prints),
                "{expression}, dry_run={dry_run}"
            );
            let rewritten = format!("{}\n", expected_prints.join("\n"));
            let expected_file = if dry_run { input } else { &rewritten };
            assert_eq!(
                std::fs::read(&file).unwrap(),
                expected_file.as_bytes(),
                "{expression}, dry_run={dry_run}"
            );
        }
    }
}

#[test]
fn streaming_quiet_print_keeps_command_ranges_independent() {
    let home = TempDir::new().unwrap();
    let dir = home.path();

    for (expression, expected_file, expected_prints) in [
        ("1,/b/p", "a\nb\n", &["a", "b"][..]),
        ("0,/b/p", "a\nb\n", &["a", "b"][..]),
        ("0,/a/p", "a\n", &["a"][..]),
        ("0,/z/p", "a\nb\nc\nd\ne\n", &["a", "b", "c", "d", "e"][..]),
        ("1,/a/p", "a\nb\nc\nd\ne\n", &["a", "b", "c", "d", "e"][..]),
        ("/b/,2p", "b\n", &["b"][..]),
        ("/b/,1p", "b\n", &["b"][..]),
        ("/b|c/,2p", "b\nc\n", &["b", "c"][..]),
        (
            "{1,/b/p;2,/d/p;}",
            "a\nb\nb\nc\nd\n",
            &["a", "b", "b", "c", "d"][..],
        ),
        ("/c/,$p", "c\nd\ne\n", &["c", "d", "e"][..]),
        ("/z/,$p", "", &[][..]),
        ("2,+2p", "b\nc\nd\n", &["b", "c", "d"][..]),
        ("2,+0p", "b\n", &["b"][..]),
        (
            "{2,+1p;/c/,$p;}",
            "b\nc\nc\nd\ne\n",
            &["b", "c", "c", "d", "e"][..],
        ),
        (
            "{/a/,2p;/d/,5p;}",
            "a\nb\nd\ne\n",
            &["a", "b", "d", "e"][..],
        ),
        ("/a/,4{/b/,3p;}", "b\nc\n", &["b", "c"][..]),
        (
            "{/a/,3p;/b/,4p;}",
            "a\nb\nb\nc\nc\nd\n",
            &["a", "b", "b", "c", "c", "d"][..],
        ),
        (
            "{/a/,/c/p;/a/,/c/p;}",
            "a\na\nb\nb\nc\nc\n",
            &["a", "a", "b", "b", "c", "c"][..],
        ),
        (
            "/a/,/c/p;/a/,/c/p",
            "a\na\nb\nb\nc\nc\n",
            &["a", "a", "b", "b", "c", "c"][..],
        ),
        ("/a/,/c/{/a/,/c/p;}", "a\nb\nc\n", &["a", "b", "c"][..]),
        (
            "{{/a/,/c/p};{/a/,/c/p}}",
            "a\na\nb\nb\nc\nc\n",
            &["a", "a", "b", "b", "c", "c"][..],
        ),
    ] {
        let file = write_file(dir, "input.txt", "a\nb\nc\nd\ne\n");
        let result = sedx_isolated(dir)
            .args(["--streaming", "-n", "--json", expression])
            .arg(&file)
            .assert()
            .success()
            .stderr("");

        let json: Value = serde_json::from_slice(&result.get_output().stdout).unwrap();
        assert_eq!(json["files"][0]["is_streaming"], true);
        assert_eq!(
            json["files"][0]["printed_lines"],
            serde_json::json!(expected_prints),
            "{expression}"
        );
        assert_eq!(
            std::fs::read(&file).unwrap(),
            expected_file.as_bytes(),
            "{expression}"
        );
    }
}

#[test]
fn streaming_quiet_print_selects_negated_and_last_line_ranges() {
    let home = TempDir::new().unwrap();
    let dir = home.path();

    for (expression, expected_file, expected_prints) in [
        ("1,2!p", "c\nd\n", &["c", "d"][..]),
        ("/b/,/c/!p", "a\nd\n", &["a", "d"][..]),
        ("{/b/,/d/!p;3p;}", "a\nc\n", &["a", "c"][..]),
        ("$,/a/p", "d\n", &["d"][..]),
        ("$,2p", "d\n", &["d"][..]),
        ("$,/a/!p", "a\nb\nc\n", &["a", "b", "c"][..]),
    ] {
        let file = write_file(dir, "input.txt", "a\nb\nc\nd\n");
        let result = sedx_isolated(dir)
            .args(["--streaming", "-n", "--json", expression])
            .arg(&file)
            .assert()
            .success()
            .stderr("");

        let json: Value = serde_json::from_slice(&result.get_output().stdout).unwrap();
        assert_eq!(json["files"][0]["is_streaming"], true);
        assert_eq!(
            json["files"][0]["printed_lines"],
            serde_json::json!(expected_prints),
            "{expression}"
        );
        assert_eq!(
            std::fs::read(&file).unwrap(),
            expected_file.as_bytes(),
            "{expression}"
        );
    }
}

#[test]
fn streaming_quiet_print_distinguishes_single_patterns_from_equal_range_endpoints() {
    let home = TempDir::new().unwrap();
    let dir = home.path();

    for (expression, expected_file, expected_prints) in [
        ("/b/p", "b\nb\n", &["b", "b"][..]),
        ("/b/!p", "a\nc\nd\n", &["a", "c", "d"][..]),
        ("/[b,]/p", "b\nb\n", &["b", "b"][..]),
        ("/[b,]/,/[b,]/p", "b\nc\nb\n", &["b", "c", "b"][..]),
        ("/b/,/b/p", "b\nc\nb\n", &["b", "c", "b"][..]),
        ("/b/,/b/!p", "a\nd\n", &["a", "d"][..]),
        ("/b/,/b/{p}", "b\nc\nb\n", &["b", "c", "b"][..]),
    ] {
        let file = write_file(dir, "input.txt", "a\nb\nc\nb\nd\n");
        let result = sedx_isolated(dir)
            .args(["--streaming", "-n", "--json", expression])
            .arg(&file)
            .assert()
            .success()
            .stderr("");

        let json: Value = serde_json::from_slice(&result.get_output().stdout).unwrap();
        assert_eq!(json["files"][0]["is_streaming"], true);
        assert_eq!(
            json["files"][0]["printed_lines"],
            serde_json::json!(expected_prints),
            "{expression}"
        );
        assert_eq!(
            std::fs::read(&file).unwrap(),
            expected_file.as_bytes(),
            "{expression}"
        );
    }
}

#[test]
fn streaming_quiet_print_keeps_relative_range_end_fixed() {
    let home = TempDir::new().unwrap();
    let dir = home.path();

    for (input, expression, expected_file, expected_prints) in [
        ("b\nb\nc\nd\n", "/b/,+1p", "b\nb\n", &["b", "b"][..]),
        (
            "b\nb\nb\nc\nd\nb\n",
            "/b/,+1p",
            "b\nb\nb\nc\nb\n",
            &["b", "b", "b", "c", "b"][..],
        ),
        ("b\nb\nc\nd\n", "/b/,+0p", "b\nb\n", &["b", "b"][..]),
    ] {
        let file = write_file(dir, "input.txt", input);
        let result = sedx_isolated(dir)
            .args(["--streaming", "-n", "--json", expression])
            .arg(&file)
            .assert()
            .success()
            .stderr("");

        let json: Value = serde_json::from_slice(&result.get_output().stdout).unwrap();
        assert_eq!(json["files"][0]["is_streaming"], true);
        assert_eq!(
            json["files"][0]["printed_lines"],
            serde_json::json!(expected_prints)
        );
        assert_eq!(std::fs::read(&file).unwrap(), expected_file.as_bytes());
    }
}

#[test]
fn streaming_quiet_print_preview_reports_the_file_rewrite() {
    let home = TempDir::new().unwrap();
    let dir = home.path();
    let original = "éz\nbz\n";

    for (expression, selected, deleted) in [
        ("/é/p", &["éz"][..], &[(2, "bz")][..]),
        ("/x/p", &[][..], &[(1, "éz"), (2, "bz")][..]),
    ] {
        let file = write_file(dir, "input.txt", original);
        let result = sedx_isolated(dir)
            .args(["--streaming", "-n", "--dry-run", "--json", expression])
            .arg(&file)
            .assert()
            .success()
            .stderr("");
        let json: Value = serde_json::from_slice(&result.get_output().stdout).unwrap();
        let report = &json["files"][0];
        assert_eq!(report["printed_lines"], serde_json::json!(selected));
        assert_eq!(report["summary"]["deleted"], deleted.len());
        let changes = report["changes"].as_array().unwrap();
        assert_eq!(changes.len(), deleted.len());
        for (change, &(line_number, content)) in changes.iter().zip(deleted) {
            assert_eq!(change["change_type"], "deleted");
            assert_eq!(change["line_number"], line_number);
            assert_eq!(change["content"], content);
        }
        assert_eq!(std::fs::read(&file).unwrap(), original.as_bytes());

        sedx_isolated(dir)
            .args(["--streaming", "-n", "--dry-run", expression])
            .arg(&file)
            .assert()
            .success()
            .stdout(predicate::str::contains("L2: - bz"))
            .stdout(predicate::str::contains(format!(
                "{} deleted",
                deleted.len()
            )));
        assert_eq!(std::fs::read(&file).unwrap(), original.as_bytes());

        sedx_isolated(dir)
            .args(["--streaming", "-n", "--interactive", expression])
            .arg(&file)
            .write_stdin("n\n")
            .assert()
            .success()
            .stdout(predicate::str::contains("L2: - bz"))
            .stdout(predicate::str::contains("Apply changes to 1 file(s)?"))
            .stdout(predicate::str::contains("Operation cancelled."));
        assert_eq!(std::fs::read(&file).unwrap(), original.as_bytes());

        sedx_isolated(dir)
            .args(["--streaming", "-n", "--interactive", expression])
            .arg(&file)
            .write_stdin("y\n")
            .assert()
            .success()
            .stdout(predicate::str::contains("L2: - bz"));
        let expected: String = selected.iter().map(|line| format!("{line}\n")).collect();
        assert_eq!(std::fs::read(&file).unwrap(), expected.as_bytes());
    }
}

#[test]
fn streaming_quiet_print_preview_keeps_source_line_numbers() {
    let home = TempDir::new().unwrap();
    let dir = home.path();

    // GNU sed 4.10 under C.utf8: sed -n '/bz/p' prints exactly b"bz\n"
    // for both inputs. The preview should report only the unselected rows.
    for (original, deleted) in [
        ("éz\nbz\n", &[(1, "éz")][..]),
        ("éz\nbz\ncz\n", &[(1, "éz"), (3, "cz")][..]),
    ] {
        let file = write_file(dir, "input.txt", original);
        let result = sedx_isolated(dir)
            .args(["--streaming", "-n", "--dry-run", "/bz/p"])
            .arg(&file)
            .assert()
            .success()
            .stderr("");
        let output = std::str::from_utf8(&result.get_output().stdout).unwrap();
        let rows: Vec<_> = output
            .lines()
            .filter(|line| line.starts_with('L'))
            .collect();
        let expected_rows: Vec<_> = deleted
            .iter()
            .map(|(line_number, content)| format!("L{line_number}: - {content}"))
            .collect();
        let count = deleted.len();
        assert_eq!(rows, expected_rows, "{original:?}");
        assert!(
            output.lines().any(|line| line
                == format!("Total: {count} changes (0 modified, 0 added, {count} deleted)"))
        );
        assert_eq!(std::fs::read(&file).unwrap(), original.as_bytes());

        let result = sedx_isolated(dir)
            .args(["--streaming", "-n", "--dry-run", "--json", "/bz/p"])
            .arg(&file)
            .assert()
            .success()
            .stderr("");
        let json: Value = serde_json::from_slice(&result.get_output().stdout).unwrap();
        let report = &json["files"][0];
        assert_eq!(report["is_streaming"], true);
        assert_eq!(report["printed_lines"], serde_json::json!(["bz"]));
        assert_eq!(
            report["summary"],
            serde_json::json!({"total": count, "modified": 0, "added": 0, "deleted": count})
        );
        let changes = report["changes"].as_array().unwrap();
        assert_eq!(changes.len(), count);
        for (change, &(line_number, content)) in changes.iter().zip(deleted) {
            assert_eq!(change["change_type"], "deleted");
            assert_eq!(change["line_number"], line_number);
            assert_eq!(change["content"], content);
        }
        assert_eq!(std::fs::read(&file).unwrap(), original.as_bytes());
    }
}

#[test]
fn streaming_quiet_print_applies_once_for_aliases_of_the_same_path() {
    let home = TempDir::new().unwrap();
    let dir = home.path();
    let file = write_file(dir, "input.txt", "éz\nbz\n");

    let result = sedx_isolated(dir)
        .current_dir(dir)
        .args([
            "--streaming",
            "-n",
            "--interactive",
            "--json",
            "2p",
            "input.txt",
            "./input.txt",
        ])
        .write_stdin("y\n")
        .assert()
        .success()
        .stderr(predicate::str::contains("Apply changes to 1 file(s)?"));

    let json: Value = serde_json::from_slice(&result.get_output().stdout).unwrap();
    let files = json["files"].as_array().unwrap();
    assert_eq!(files.len(), 1);
    assert_eq!(files[0]["printed_lines"], serde_json::json!(["bz"]));
    assert_eq!(std::fs::read(&file).unwrap(), b"bz\n");
}

#[test]
fn streaming_quiet_print_rejects_changes_made_while_confirming() {
    use std::io::{BufRead, BufReader, Write};
    use std::process::{Command, Stdio};

    for edited in ["new paragraph\na\nb\nc\n", "a\nx\nc\n"] {
        let home = TempDir::new().unwrap();
        let dir = home.path();
        let first = write_file(dir, "first.txt", "d\ne\nf\n");
        let second = write_file(dir, "second.txt", "a\nb\nc\n");
        let backups = dir.join("backups");
        let mut child = Command::new(env!("CARGO_BIN_EXE_sedx"))
            .env("SEDX_HOME", dir)
            .env("NO_COLOR", "1")
            .args([
                "--streaming",
                "-n",
                "--interactive",
                "--json",
                "--backup-dir",
            ])
            .arg(&backups)
            .arg("2p")
            .args([&first, &second])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();

        let mut stderr = BufReader::new(child.stderr.take().unwrap());
        let mut prompt = Vec::new();
        stderr.read_until(b']', &mut prompt).unwrap();
        assert!(String::from_utf8_lossy(&prompt).contains("Apply changes to 2 file(s)? [y/N]"));
        std::fs::write(&second, edited).unwrap();
        child.stdin.take().unwrap().write_all(b"y\n").unwrap();

        let output = child.wait_with_output().unwrap();
        assert_eq!(output.status.code(), Some(1));
        let mut error = String::new();
        std::io::Read::read_to_string(&mut stderr, &mut error).unwrap();
        assert!(error.contains("second.txt changed after preview"));
        let report: Value = serde_json::from_slice(&output.stdout).unwrap();
        assert_eq!(
            report["files"][0]["printed_lines"],
            serde_json::json!(["e"])
        );
        assert_eq!(
            report["files"][1]["printed_lines"],
            serde_json::json!(["b"])
        );
        assert_eq!(std::fs::read(&first).unwrap(), b"d\ne\nf\n");
        assert_eq!(std::fs::read(&second).unwrap(), edited.as_bytes());
        assert!(!backups.exists());
    }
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
        for (expression, printed_lines) in [
            ("/é/p", &["éz"][..]),
            ("/x/p", &[][..]),
            ("/é/P", &["éz"][..]),
            ("/x/P", &[][..]),
            ("=", &["1", "2"][..]),
            ("F", &[path, path][..]),
            ("/é/{=;F;P;}", &["1", path, "éz"][..]),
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
fn json_filename_print_reports_each_operand_spelling_in_memory_mode() {
    let home = TempDir::new().unwrap();
    let dir = home.path();
    let content = "a\nb\n";
    let first = write_file(dir, "input.txt", content);
    let second = write_file(dir, "other.txt", content);

    for (args, paths) in [
        (&["input.txt"][..], &[&first][..]),
        (&["input.txt", "other.txt"][..], &[&first, &second][..]),
    ] {
        let result = sedx_isolated(dir)
            .current_dir(dir)
            .args(["--no-streaming", "--json", "F"])
            .args(args)
            .assert()
            .success();

        let json: Value = serde_json::from_slice(&result.get_output().stdout).unwrap();
        let files = json["files"].as_array().unwrap();
        assert_eq!(files.len(), paths.len());
        for ((file, path), operand) in files.iter().zip(paths).zip(args) {
            assert_eq!(
                file["path"],
                path.canonicalize().unwrap().to_string_lossy().as_ref()
            );
            assert_eq!(file["is_streaming"], false);
            assert_eq!(file["printed_lines"], serde_json::json!([operand, operand]));
            assert_eq!(read_file(path), content);
        }
    }
}

#[test]
fn json_filename_print_keeps_paths_out_of_file_rewrites() {
    let home = TempDir::new().unwrap();
    let dir = home.path();
    let path = write_file(dir, "input.txt", "(stdin)\n");

    for (args, expected, printed_text) in [
        (&["-n", "s/a/z/;F"][..], "(stdin)\n", None),
        (&["s/stdin/input/;F;q"][..], "(input)\n", None),
        (
            &["-n", "s/input/result/;F;p"][..],
            "(result)\n",
            Some("(result)"),
        ),
        (&["s/result/final/;F;p"][..], "(final)\n", Some("(final)")),
    ] {
        let result = sedx_isolated(dir)
            .current_dir(dir)
            .args(["--no-streaming", "--json"])
            .args(args)
            .arg("input.txt")
            .assert()
            .success();

        let json: Value = serde_json::from_slice(&result.get_output().stdout).unwrap();
        let file = &json["files"][0];
        let expected_prints = match printed_text {
            Some(line) => serde_json::json!(["input.txt", line]),
            None => serde_json::json!(["input.txt"]),
        };
        assert_eq!(file["printed_lines"], expected_prints);
        if expected == "(stdin)\n" {
            assert_eq!(file["changes"], serde_json::json!([]));
        }
        assert_eq!(read_file(&path), expected);
    }
}

#[test]
fn filename_print_reports_stdin_for_piped_input() {
    let home = TempDir::new().unwrap();

    sedx_isolated(home.path())
        .args(["--no-streaming", "-n", "F"])
        .write_stdin("a\nb\n")
        .assert()
        .success()
        .stdout("-\n-\n");
}

#[test]
fn cycle_based_library_api_defaults_to_stdin() {
    let mut processor = FileProcessor::with_regex_flavor(
        vec![Command::PrintFilename { range: None }],
        RegexFlavor::PCRE,
    );
    processor.set_no_default_output(true);

    let lines = processor
        .apply_cycle_based(vec!["input".to_owned()])
        .unwrap();

    assert_eq!(lines, ["(stdin)"]);
    assert_eq!(processor.apply_stdin_bytes(b"a\n").unwrap(), b"(stdin)\n");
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

#[test]
fn file_rewrite_matrix_is_independent_of_context_and_operand_aliases() {
    struct Case {
        script: &'static str,
        quiet: bool,
        original: &'static str,
        neighbor: Option<&'static str>,
        expected: &'static str,
        text_change: Option<&'static str>,
        prints: &'static [&'static str],
    }

    let cases = [
        Case {
            script: "s/z/X/",
            quiet: true,
            original: "aa\n",
            neighbor: None,
            expected: "",
            text_change: Some("L1: - aa"),
            prints: &[],
        },
        Case {
            script: "s/z/X/p",
            quiet: false,
            original: "aa",
            neighbor: None,
            expected: "aa",
            text_change: None,
            prints: &[],
        },
        Case {
            script: "s/a/X/",
            quiet: false,
            original: "a\n",
            neighbor: Some("bb\r\n"),
            expected: "X\n",
            text_change: Some("L1: ~ X"),
            prints: &[],
        },
        Case {
            script: "s/a/X/",
            quiet: false,
            original: "a\n",
            neighbor: Some(""),
            expected: "X\n",
            text_change: Some("L1: ~ X"),
            prints: &[],
        },
        Case {
            script: "s/a/X/p",
            quiet: true,
            original: "a\n",
            neighbor: None,
            expected: "X\n",
            text_change: Some("L1: ~ X"),
            prints: &["X"],
        },
        Case {
            script: "s/a/aa/",
            quiet: false,
            original: "a\n",
            neighbor: None,
            expected: "aa\n",
            text_change: Some("L1: ~ aa"),
            prints: &[],
        },
        Case {
            script: "s/a//p",
            quiet: true,
            original: "a\n",
            neighbor: None,
            expected: "\n",
            text_change: Some("L1: ~ "),
            prints: &[""],
        },
        Case {
            script: r"s/$/\r/",
            quiet: false,
            original: "a\n",
            neighbor: None,
            expected: "a\r\n",
            text_change: Some("L1: ~ a\r"),
            prints: &[],
        },
        Case {
            script: r"s/$/\r/p",
            quiet: true,
            original: "a\n",
            neighbor: None,
            expected: "a\r\n",
            text_change: Some("L1: ~ a\r"),
            prints: &["a\r"],
        },
        Case {
            script: r"s/a\r$/A\r/p",
            quiet: true,
            original: "a\r\n",
            neighbor: None,
            expected: "A\r\n",
            text_change: Some("L1: ~ A\r"),
            prints: &["A\r"],
        },
        Case {
            script: r"s/$/\r/",
            quiet: false,
            original: "a\r",
            neighbor: None,
            expected: "a\r\r",
            text_change: Some("L1: ~ a\r\r"),
            prints: &[],
        },
        Case {
            script: r"s/\r*$/\r/",
            quiet: false,
            original: "a\r\n",
            neighbor: None,
            expected: "a\r\n",
            text_change: None,
            prints: &[],
        },
        Case {
            script: r"s/\r*$/\r/p",
            quiet: true,
            original: "a\r\n",
            neighbor: None,
            expected: "a\r\n",
            text_change: None,
            prints: &["a\r"],
        },
        Case {
            script: r"s/\r*$/\r/",
            quiet: false,
            original: "a\r\nb\n",
            neighbor: Some("c\r\n"),
            expected: "a\r\nb\r\n",
            text_change: Some("L2: ~ b\r"),
            prints: &[],
        },
        Case {
            script: r"s/\r*$/\r/p",
            quiet: true,
            original: "a\r\nb\n",
            neighbor: Some("c\r\n"),
            expected: "a\r\nb\r\n",
            text_change: Some("L2: ~ b\r"),
            prints: &["a\r", "b\r"],
        },
    ];

    for mode in ["--streaming", "--no-streaming"] {
        for context in ["--context=0", "--context=3", "--no-context"] {
            for case in &cases {
                for json in [true, false] {
                    for (operation, answer, apply) in [
                        ("--dry-run", "", false),
                        ("--interactive", "n\n", false),
                        ("--interactive", "y\n", true),
                        ("--force", "", true),
                    ] {
                        let home = TempDir::new().unwrap();
                        let dir = home.path();
                        let input = write_file(dir, "input", case.original);
                        let neighbor = case
                            .neighbor
                            .map(|bytes| write_file(dir, "neighbor", bytes));
                        let mut command = sedx_isolated(dir);
                        command
                            .current_dir(dir)
                            .args([mode, context, "--force", "--no-backup"]);
                        if operation != "--force" {
                            command.arg(operation);
                        }
                        command.args(json.then_some("--json"));
                        command.args(case.quiet.then_some("-n"));
                        command.args([case.script, "input", "./input"]);
                        command.args(neighbor.as_ref());
                        let result = command.write_stdin(answer).assert().success();
                        let output = result.get_output();
                        let stdout = std::str::from_utf8(&output.stdout).unwrap();
                        let changed = case.text_change.is_some();

                        if json {
                            let report: Value = serde_json::from_str(stdout).unwrap();
                            let files = report["files"].as_array().unwrap();
                            assert_eq!(files.len(), 1 + usize::from(neighbor.is_some()));
                            assert_eq!(files[0]["is_streaming"], mode == "--streaming");
                            assert_eq!(
                                files[0]["summary"]["total"],
                                usize::from(changed),
                                "{mode} {context} {} {operation}",
                                case.script
                            );
                            assert_eq!(files[0]["printed_lines"], serde_json::json!(case.prints));
                            if let Some((line, content)) = case
                                .text_change
                                .and_then(|change| change.split_once(": ~ "))
                            {
                                let line: usize = line.strip_prefix('L').unwrap().parse().unwrap();
                                let change = files[0]["changes"]
                                    .as_array()
                                    .unwrap()
                                    .iter()
                                    .find(|change| change["change_type"] == "modified")
                                    .unwrap();
                                assert_eq!(
                                    change["line_number"], line,
                                    "{mode} {context} {} {operation}: {stdout}",
                                    case.script
                                );
                                assert_eq!(change["content"], content);
                            }
                            if neighbor.is_some() {
                                assert_eq!(files[1]["summary"]["total"], 0);
                            }
                        } else {
                            let path = input.canonicalize().unwrap();
                            assert_eq!(
                                stdout
                                    .lines()
                                    .filter(|line| *line == path.to_string_lossy())
                                    .count(),
                                1
                            );
                            if let Some(change) = case.text_change
                                && (operation != "--force" || case.prints.is_empty())
                            {
                                assert!(stdout.contains(&change.replace('\r', r"\r")), "{stdout}");
                            }
                            if case.original.contains("\r\nb\n") {
                                assert!(!stdout.contains("L1: ~"), "{stdout}");
                            }
                            if case.prints == ["X"] {
                                assert_eq!(stdout.lines().filter(|line| *line == "X").count(), 1);
                            }
                        }

                        let prompt_output = if json {
                            std::str::from_utf8(&output.stderr).unwrap()
                        } else {
                            stdout
                        };
                        assert_eq!(
                            prompt_output.contains("Apply changes to"),
                            changed && operation == "--interactive",
                        );
                        if changed && operation == "--interactive" {
                            assert!(prompt_output.contains("Apply changes to 1 file(s)?"));
                        }
                        assert_eq!(
                            std::fs::read(&input).unwrap(),
                            if apply { case.expected } else { case.original }.as_bytes(),
                            "{mode} {context} {} {operation}",
                            case.script
                        );
                        if let Some(neighbor) = neighbor {
                            assert_eq!(
                                std::fs::read(neighbor).unwrap(),
                                case.neighbor.unwrap().as_bytes()
                            );
                        }
                    }
                }
            }
        }
    }
}

#[test]
fn backup_contains_only_unique_changed_inputs() {
    for mode in ["--streaming", "--no-streaming"] {
        let home = TempDir::new().unwrap();
        let dir = home.path();
        let input = write_file(dir, "input", "a\n");
        let neighbor = write_file(dir, "neighbor", "bb\r\n");
        let backups = dir.join("backups");
        sedx_isolated(dir)
            .current_dir(dir)
            .args([mode, "--json", "--backup-dir"])
            .arg(&backups)
            .args(["s/z/X/", "input", "./input", "neighbor"])
            .assert()
            .success();
        assert!(!backups.exists());

        sedx_isolated(dir)
            .current_dir(dir)
            .args([mode, "--json", "--backup-dir"])
            .arg(&backups)
            .args(["s/a/aa/", "input", "./input", "neighbor"])
            .assert()
            .success();

        let entries: Vec<_> = std::fs::read_dir(backups)
            .unwrap()
            .filter(|entry| entry.as_ref().unwrap().path().is_dir())
            .collect();
        assert_eq!(entries.len(), 1);
        let operation = entries.into_iter().next().unwrap().unwrap().path();
        let metadata: Value =
            serde_json::from_slice(&std::fs::read(operation.join("operation.json")).unwrap())
                .unwrap();
        let files = metadata["files"].as_array().unwrap();
        assert_eq!(files.len(), 1);
        assert_eq!(
            files[0]["original_path"],
            input.canonicalize().unwrap().to_string_lossy().as_ref()
        );
        assert_eq!(std::fs::read(input).unwrap(), b"aa\n");
        assert_eq!(std::fs::read(neighbor).unwrap(), b"bb\r\n");
    }
}

#[test]
fn restored_crlf_is_neither_rewritten_nor_backed_up() {
    use std::fs::{File, FileTimes};
    use std::time::{Duration, UNIX_EPOCH};

    for mode in ["--streaming", "--no-streaming"] {
        for quiet in [false, true] {
            let home = TempDir::new().unwrap();
            let dir = home.path();
            let input = write_file(dir, "input", "a\n");
            let neighbor = write_file(dir, "neighbor", "b\r\n");
            let backups = dir.join("backups");
            File::open(&neighbor)
                .unwrap()
                .set_times(
                    FileTimes::new().set_modified(UNIX_EPOCH + Duration::from_secs(946_684_800)),
                )
                .unwrap();
            let modified = neighbor.metadata().unwrap().modified().unwrap();
            let script = if quiet { r"s/\r*$/\r/p" } else { r"s/\r*$/\r/" };

            for change_input in [false, true] {
                let mut command = sedx_isolated(dir);
                command
                    .current_dir(dir)
                    .args([mode, "--json", "--interactive", "--backup-dir"])
                    .arg(&backups)
                    .args(quiet.then_some("-n"))
                    .arg(script)
                    .args(change_input.then_some("input"))
                    .arg("neighbor");
                let result = command.write_stdin("y\n").assert().success();
                let stderr = std::str::from_utf8(&result.get_output().stderr).unwrap();
                assert_eq!(stderr.contains("Apply changes to"), change_input);
                assert_eq!(stderr.contains("Apply changes to 1 file(s)?"), change_input);
                assert_eq!(std::fs::read(&neighbor).unwrap(), b"b\r\n");
                assert_eq!(neighbor.metadata().unwrap().modified().unwrap(), modified);
                assert_eq!(backups.exists(), change_input);
            }

            let entries: Vec<_> = std::fs::read_dir(backups)
                .unwrap()
                .filter(|entry| entry.as_ref().unwrap().path().is_dir())
                .collect();
            assert_eq!(entries.len(), 1);
            let operation = entries.into_iter().next().unwrap().unwrap().path();
            let metadata: Value =
                serde_json::from_slice(&std::fs::read(operation.join("operation.json")).unwrap())
                    .unwrap();
            let files = metadata["files"].as_array().unwrap();
            assert_eq!(files.len(), 1);
            assert_eq!(
                files[0]["original_path"],
                input.canonicalize().unwrap().to_string_lossy().as_ref()
            );
            assert_eq!(std::fs::read(input).unwrap(), b"a\r\n");
        }
    }
}

#[test]
fn in_memory_preview_keeps_positions_after_deleting_repeated_text() {
    let home = TempDir::new().unwrap();
    let dir = home.path();
    let input = "a\na\na\na\na";
    let file = write_file(dir, "repeated.txt", input);

    // GNU sed 4.10 under C: delete input row 2, replace row 4 with b,
    // and replace the last row with c without appending a newline.
    // sed '2d;4s/a/b/;$s/a/c/' yields b"a\na\nb\nc".
    let result = sedx_isolated(dir)
        .env("LC_ALL", "C")
        .args([
            "-B",
            "--no-streaming",
            "--dry-run",
            "--json",
            "2d;4s/a/b/;$s/a/c/",
        ])
        .arg(&file)
        .assert()
        .success()
        .stderr("");
    let json: Value = serde_json::from_slice(&result.get_output().stdout).unwrap();
    let report = &json["files"][0];
    assert_eq!(report["is_streaming"], false);
    assert_eq!(
        report["changes"],
        serde_json::json!([
            {"line_number": 2, "change_type": "deleted", "content": "a", "old_content": null},
            {"line_number": 3, "change_type": "modified", "content": "b", "old_content": "a"},
            {"line_number": 4, "change_type": "modified", "content": "c", "old_content": "a"},
        ])
    );
    assert_eq!(std::fs::read(&file).unwrap(), input.as_bytes());
}
