//! Tests for stdin→stdout pipeline behavior, exit codes, and -e composition.

mod common;

use common::sedx;
use predicates::prelude::*;

#[test]
fn stdin_to_stdout_roundtrip() {
    sedx()
        .arg("s/foo/bar/")
        .write_stdin("foo\n")
        .assert()
        .success()
        .stdout("bar\n");
}

#[test]
fn stdin_mode_exits_zero_on_success() {
    sedx().arg("s/./X/").write_stdin("a\n").assert().code(0);
}

#[test]
fn stdin_mode_exits_nonzero_on_parse_error() {
    sedx()
        .arg("s/unclosed") // no closing delimiter
        .write_stdin("a\n")
        .assert()
        .failure()
        .stderr(predicate::str::contains("Failed to parse expression"));
}

#[test]
fn multiple_e_flags_compose_left_to_right() {
    // Two -e expressions: the second runs after the first.
    sedx()
        .args(["-e", "s/foo/X/", "-e", "s/X/Y/"])
        .write_stdin("foo\n")
        .assert()
        .success()
        .stdout("Y\n");
}

#[test]
fn stdin_output_is_backup_and_diff_free() {
    // In pipeline mode stdout must be only the transformed text. Exact-match
    // predicate implicitly rules out any "Backup created:", "Total:", or
    // "Rollback with:" lines that sedx prints in file mode.
    sedx()
        .arg("s/foo/bar/")
        .write_stdin("foo\nbaz\n")
        .assert()
        .success()
        .stdout("bar\nbaz\n");
}

#[cfg(unix)]
#[test]
fn shell_file_redirection_keeps_filter_output_and_source_separate() {
    use std::{fs, time::Duration};

    let dir = tempfile::tempdir().unwrap();
    let input = common::write_file(dir.path(), "input", "foo\nkeep");
    let output = common::write_file(dir.path(), "output", "old contents\n");
    let cases = [
        (
            "exec \"$1\" -B 's/foo/bar/' < input > output 2> diagnostics",
            "bar\nkeep",
        ),
        (
            "exec \"$1\" -B 's/foo/bar/' < input >> output 2> diagnostics",
            "old contents\nbar\nkeep",
        ),
    ];

    for (command, expected) in cases {
        fs::write(&output, "old contents\n").unwrap();
        assert_cmd::Command::new("sh")
            .args(["-c", command, "sh", env!("CARGO_BIN_EXE_sedx")])
            .current_dir(dir.path())
            .env("LC_ALL", "C")
            .env("NO_COLOR", "1")
            .env("SEDX_HOME", dir.path().join("state"))
            .timeout(Duration::from_secs(10))
            .assert()
            .success()
            .stdout("")
            .stderr("");
        assert_eq!(fs::read(&output).unwrap(), expected.as_bytes());
        assert_eq!(fs::read(&input).unwrap(), b"foo\nkeep");
        assert_eq!(fs::read(dir.path().join("diagnostics")).unwrap(), b"");
        assert!(!dir.path().join("state/.sedx/backups").exists());
    }
}
