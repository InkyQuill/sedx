//! Tests for exit codes and error-message surface.

mod common;

use common::{sedx, sedx_isolated, write_file};
use predicates::prelude::*;
use tempfile::TempDir;

#[test]
fn unparseable_expression_exits_nonzero_with_hint() {
    sedx()
        .arg("s/unclosed") // missing trailing delimiter
        .write_stdin("anything\n")
        .assert()
        .failure()
        .stderr(predicate::str::contains("Failed to parse expression"))
        .stderr(predicate::str::contains("missing closing delimiter"));
}

#[test]
fn invalid_regex_in_streaming_file_exits_nonzero() {
    assert_invalid_file_regex("--streaming", "éz\nbz\n", "s/[é/X/", "Regex Error");
}

#[test]
fn invalid_regex_in_in_memory_file_exits_nonzero() {
    assert_invalid_file_regex("--no-streaming", "éz\nbz\n", "s/[é/X/", "Regex Error");
}

#[test]
fn invalid_regex_in_empty_streaming_file_exits_nonzero() {
    assert_invalid_file_regex("--streaming", "", "s/[é/X/", "Regex Error");
}

#[test]
fn invalid_regex_in_empty_in_memory_file_exits_nonzero() {
    assert_invalid_file_regex("--no-streaming", "", "s/[é/X/", "Regex Error");
}

#[test]
fn invalid_regex_address_in_streaming_file_exits_nonzero() {
    assert_invalid_file_regex(
        "--streaming",
        "éz\nbz\n",
        "/[é/s/z/X/",
        "Invalid regex address",
    );
}

#[test]
fn invalid_regex_address_in_in_memory_file_exits_nonzero() {
    assert_invalid_file_regex(
        "--no-streaming",
        "éz\nbz\n",
        "/[é/s/z/X/",
        "Invalid regex address",
    );
}

#[test]
fn invalid_regex_address_in_empty_streaming_file_exits_nonzero() {
    assert_invalid_file_regex("--streaming", "", "/[é/s/z/X/", "Invalid regex address");
}

#[test]
fn invalid_regex_address_in_empty_in_memory_file_exits_nonzero() {
    assert_invalid_file_regex("--no-streaming", "", "/[é/s/z/X/", "Invalid regex address");
}

fn assert_invalid_file_regex(mode: &str, original: &str, expression: &str, diagnostic: &str) {
    let home = TempDir::new().unwrap();
    let file = write_file(home.path(), "input.txt", original);

    let result = sedx_isolated(home.path())
        .args([mode, "--json", expression])
        .arg(&file)
        .assert()
        .failure()
        .stderr(predicate::str::contains(diagnostic))
        .stderr(predicate::str::contains("[é"));

    let json: serde_json::Value = serde_json::from_slice(&result.get_output().stdout).unwrap();
    assert_eq!(json["files"], serde_json::json!([]));
    assert_eq!(std::fs::read(&file).unwrap(), original.as_bytes());
}

#[test]
fn missing_input_file_emits_warning_to_stderr() {
    // Current behavior (codified, not asserted as correct): missing files
    // produce a stderr warning and exit 0 with "No changes would be made."
    // If that policy is tightened to exit non-zero, update this test.
    //
    // The OS error message varies by platform:
    //   Unix:    "No such file or directory"
    //   Windows: "The system cannot find the path specified."
    // We accept either phrasing — the assertion is that the missing-file
    // error is surfaced in stderr, not that any one OS's wording is used.
    let home = TempDir::new().unwrap();
    sedx_isolated(home.path())
        .args(["s/foo/bar/", "/nonexistent/definitely/missing.txt"])
        .assert()
        .success()
        .stderr(predicate::str::contains("File not found"))
        .stderr(
            predicate::str::contains("No such file")
                .or(predicate::str::contains("cannot find the path"))
                .or(predicate::str::contains("Check the file path is correct")),
        );
}

#[test]
fn missing_input_file_includes_possible_fixes() {
    let home = TempDir::new().unwrap();
    sedx_isolated(home.path())
        .args(["s/foo/bar/", "/nonexistent/definitely/missing.txt"])
        .assert()
        .success()
        .stderr(predicate::str::contains("Possible fixes"))
        .stderr(predicate::str::contains("Check the file path is correct"));
}

#[cfg(unix)]
#[test]
fn unreadable_input_file_surfaces_permission_error() {
    use std::os::unix::fs::PermissionsExt;

    // Running as root bypasses Unix mode bits, which makes this test
    // unreachable. Skip cleanly in that case. `USER`/`LOGNAME` are the
    // portable, std-only signals (no need for an FFI uid call).
    let is_root = std::env::var("USER").as_deref() == Ok("root")
        || std::env::var("LOGNAME").as_deref() == Ok("root");
    if is_root {
        eprintln!("skipping: running as root, permission denied is unreachable");
        return;
    }

    let home = TempDir::new().unwrap();
    let file = write_file(home.path(), "in.txt", "foo\n");
    std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o000)).unwrap();

    let result = sedx_isolated(home.path())
        .args(["s/foo/bar/", file.to_str().unwrap()])
        .assert();

    // Restore perms so TempDir can clean up, regardless of assertion outcome.
    std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o644)).ok();

    result.stderr(
        predicate::str::contains("Error processing")
            .or(predicate::str::contains("Permission denied"))
            .or(predicate::str::contains("denied")),
    );
}

#[cfg(unix)]
#[test]
fn unreadable_input_with_script_writes_reports_json_before_any_write() {
    use std::fs;
    use std::io::ErrorKind;
    use std::os::unix::fs::PermissionsExt;

    let temp = TempDir::new().unwrap();
    let dir = temp.path();
    let home = dir.join("home");
    let first = write_file(dir, "first", "1\n2\n");
    let denied = write_file(dir, "denied", "1\n3\n");
    let out = write_file(dir, "out", "old\n");
    fs::set_permissions(&denied, fs::Permissions::from_mode(0o000)).unwrap();
    match fs::File::open(&denied) {
        Ok(_) => {
            eprintln!("skipping: the process can read a mode-000 file");
            return;
        }
        Err(error) => assert_eq!(error.kind(), ErrorKind::PermissionDenied),
    }

    for mode in ["--streaming", "--no-streaming"] {
        for dialect in ["-B", "-E"] {
            for script in ["1w out", "9w out", "1,2W out", "9,10W out", "1{\nW out\n}"] {
                for inputs in [&["denied"][..], &["first", "denied"][..]] {
                    for preview in [&[][..], &["--dry-run"][..]] {
                        let result = sedx_isolated(&home)
                            .current_dir(dir)
                            .env("LC_ALL", "C")
                            .args([mode, dialect, "--json", "-e", "s/1/X/", "-e", script])
                            .args(preview)
                            .args(inputs)
                            .assert()
                            .code(1)
                            .stderr(predicate::str::contains("Permission denied"))
                            .stderr(predicate::str::contains("denied"));
                        let report: serde_json::Value =
                            serde_json::from_slice(&result.get_output().stdout).unwrap();
                        assert_eq!(report["files"], serde_json::json!([]));
                        assert_eq!(fs::read(&first).unwrap(), b"1\n2\n");
                        assert_eq!(fs::read(&out).unwrap(), b"old\n");
                        assert_eq!(
                            fs::metadata(&denied).unwrap().permissions().mode() & 0o777,
                            0
                        );
                        assert!(!home.join(".sedx/backups").exists());
                    }
                }
            }
        }
    }
    fs::set_permissions(&denied, fs::Permissions::from_mode(0o600)).unwrap();
    assert_eq!(fs::read(&denied).unwrap(), b"1\n3\n");
}

#[test]
fn invalid_substitution_flags_fail_before_any_edits() {
    let home = TempDir::new().unwrap();
    for (flags, diagnostic) in [
        ("z", "unknown substitution flag 'z'"),
        ("q", "unknown substitution flag 'q'"),
        ("🦀", "unknown substitution flag '🦀'"),
        ("2g3", "duplicate numeric substitution flag"),
        (
            "99999999999999999999999999999999999999",
            "numeric substitution flag is too large",
        ),
    ] {
        let script = format!("s/a/b/;s/b/X/{flags}");
        sedx_isolated(home.path())
            .arg(&script)
            .write_stdin("aaa\n")
            .assert()
            .failure()
            .stdout("")
            .stderr(predicate::str::contains("Failed to parse expression"))
            .stderr(predicate::str::contains(diagnostic));
        for mode in ["--streaming", "--no-streaming"] {
            let empty = write_file(home.path(), "empty", "");
            let file = write_file(home.path(), "input", "aaa\n");
            sedx_isolated(home.path())
                .args([mode, &script])
                .arg(&file)
                .arg(&empty)
                .assert()
                .failure()
                .stderr(predicate::str::contains(diagnostic));
            assert_eq!(std::fs::read(&file).unwrap(), b"aaa\n");
            assert!(std::fs::read(&empty).unwrap().is_empty());
        }
    }
}

#[test]
fn invalid_addresses_fail_before_any_input_is_processed() {
    let home = TempDir::new().unwrap();
    for expression in [
        "/[é/s/foo/bar/",
        "1,/[é/p",
        "999,/[é/p",
        "p; { 999{ 2,/[é/!p; }; }",
        "{ /[é/,/x/!p; }",
        "1~2,/[é/p",
    ] {
        for input in ["", "foo\n"] {
            sedx_isolated(home.path())
                .arg(expression)
                .write_stdin(input)
                .assert()
                .failure()
                .stdout("")
                .stderr(predicate::str::contains("Invalid regex address"));
            for mode in ["--streaming", "--no-streaming"] {
                assert_invalid_file_regex(mode, input, expression, "Invalid regex address");
            }
        }
    }
}

#[test]
fn invalid_late_bre_patterns_prevent_edits() {
    let dir = TempDir::new().unwrap();
    let input = "ab\ncd\nkeep\n";
    // GNU sed rejects both the unclosed group and the reference without a group.
    for (script, diagnostic) in [
        (r"s/a/X/; /\(b/d", "Invalid regex address"),
        (r"s/a/X/; s/b/\1/", "Regex Error"),
        (r"s/a/X/; /[\x61\c\]$/d", "Invalid regex address"),
        (r"s/a/X/; //Id", "Invalid regex address"),
        (r"s/a/X/; s/\1/Z/", "Regex Error"),
    ] {
        sedx_isolated(dir.path())
            .args(["-B", script])
            .write_stdin(input)
            .assert()
            .code(1)
            .stdout("")
            .stderr(predicate::str::contains(diagnostic));
        for mode in ["--streaming", "--no-streaming"] {
            let file = write_file(dir.path(), "input.txt", input);
            let result = sedx_isolated(dir.path())
                .args(["-B", mode, "--json", script])
                .arg(&file)
                .assert()
                .code(1)
                .stderr(predicate::str::contains(diagnostic));
            let report: serde_json::Value =
                serde_json::from_slice(&result.get_output().stdout).unwrap();
            assert_eq!(report["files"], serde_json::json!([]));
            assert_eq!(std::fs::read(file).unwrap(), input.as_bytes());
        }
    }
}
