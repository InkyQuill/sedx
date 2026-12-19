mod common;

use common::{read_file, sedx_isolated, write_file};
use serde_json::Value;
use tempfile::TempDir;

#[test]
fn substitution_write_matches_gnu_sed_records_on_stdin() {
    // Expected stdout and side-file bytes from GNU sed 4.10 under LC_ALL=C.
    for (script, input, quiet, stdout, side) in [
        (
            "s/you/YoU/w side",
            "Who you are\n",
            false,
            "Who YoU are\n",
            "Who YoU are\n",
        ),
        (
            "s/you/YoU/gw side",
            "you you\nno\nyou",
            false,
            "YoU YoU\nno\nYoU",
            "YoU YoU\nYoU",
        ),
        ("s/you/you/w side", "you\n", false, "you\n", "you\n"),
        ("s/you/YoU/w side", "no\n", false, "no\n", ""),
        ("2s/you/YoU/w side", "", false, "", ""),
        (
            "s/you/YoU/2w side",
            "you you\n",
            false,
            "you YoU\n",
            "you YoU\n",
        ),
        ("s/you/YoU/w side", "you\n", true, "", "YoU\n"),
        ("s/you/YoU/ p w side", "you\n", true, "YoU\n", "YoU\n"),
        (
            "N;s/you/YoU/w side",
            "you\nhello",
            false,
            "YoU\nhello",
            "YoU\nhello",
        ),
        (
            "w side\ns/you/YoU/w side\ns/YoU/me/",
            "you\n",
            false,
            "me\n",
            "you\nYoU\n",
        ),
    ] {
        let dir = TempDir::new().unwrap();
        let output = write_file(dir.path(), "side", "obsolete\n");
        let mut cmd = sedx_isolated(dir.path());
        if quiet {
            cmd.arg("-n");
        }
        cmd.current_dir(dir.path())
            .env("LC_ALL", "C")
            .args(["-B", "-e", script])
            .write_stdin(input)
            .assert()
            .success()
            .stdout(stdout)
            .stderr("");
        assert_eq!(read_file(&output), side, "{script:?}");
    }
}

#[test]
fn substitution_write_reads_the_filename_to_the_physical_script_boundary() {
    let dir = TempDir::new().unwrap();
    let script = write_file(
        dir.path(),
        "script.sed",
        "1,2!{s@you@YoU@w spaced ;#} name \n}\n",
    );
    sedx_isolated(dir.path())
        .current_dir(dir.path())
        .args(["-E", "-f"])
        .arg(script)
        .args(["-e", "s/YoU/me/"])
        .write_stdin("you\nyou\nyou\n")
        .assert()
        .success()
        .stdout("you\nyou\nme\n")
        .stderr("");
    assert_eq!(read_file(&dir.path().join("spaced ;#} name ")), "YoU\n");
}

#[cfg(unix)]
#[test]
fn standalone_and_substitution_writes_share_the_exact_filename() {
    // GNU sed 4.10 preserves the suffix on all three forms of write.
    for dialect in ["-B", "-E"] {
        for command in ["w", "W"] {
            for suffix in ["", " ", "\t", ";p", "}", "\\", "\r", "#p"] {
                for (mode, jobs) in [
                    (None, false),
                    (Some("--streaming"), false),
                    (Some("--no-streaming"), false),
                    (Some("--streaming"), true),
                    (Some("--no-streaming"), true),
                ] {
                    let dir = TempDir::new().unwrap();
                    let name = format!("side{suffix}");
                    let neighbor = write_file(dir.path(), "side", "old\n");
                    let script = format!("{{\n{command}\t {name}\ns/a/b/w {name}\n}}");
                    let mut cmd = sedx_isolated(dir.path());
                    cmd.current_dir(dir.path()).args([dialect, "-e", &script]);
                    if let Some(mode) = mode {
                        let input = write_file(dir.path(), "input", "a\n");
                        cmd.args([mode, "--force", "--no-backup"]).arg(&input);
                        if jobs {
                            let control = write_file(dir.path(), "control", "");
                            cmd.arg("--jobs=2").arg(control);
                        }
                        cmd.assert().success().stderr("");
                        assert_eq!(read_file(&input), "b\n");
                    } else {
                        cmd.write_stdin("a\n")
                            .assert()
                            .success()
                            .stdout("b\n")
                            .stderr("");
                    }
                    assert_eq!(read_file(&dir.path().join(name)), "a\nb\n");
                    if !suffix.is_empty() {
                        assert_eq!(read_file(&neighbor), "old\n");
                    }
                }
            }
        }
    }
}

#[test]
fn substitution_write_flushes_aliased_names_in_reverse_open_order() {
    // GNU sed 4.10 opens distinct names separately. When the shorter first
    // write flushes last, the longer second write leaves a suffix on disk.
    for (name, replacement, expected) in [
        ("side", "ccc", "b\nccc\n"),
        ("./side", "c", "b\n"),
        ("./side", "ccc", "b\nc\n"),
        ("alias", "c", "b\n"),
        ("alias", "ccc", "b\nc\n"),
    ] {
        for (mode, jobs) in [
            (None, None),
            (Some("--streaming"), None),
            (Some("--no-streaming"), None),
            (Some("--streaming"), Some("--jobs=2")),
            (Some("--no-streaming"), Some("--jobs=2")),
        ] {
            let dir = TempDir::new().unwrap();
            let side = write_file(dir.path(), "side", "old\n");
            let alias = dir.path().join(name);
            if name == "alias" {
                std::fs::hard_link(&side, &alias).unwrap();
            }
            let script = format!("s/a/b/w side\ns/b/{replacement}/w {name}");
            let rewritten = format!("{replacement}\n");
            let mut cmd = sedx_isolated(dir.path());
            cmd.current_dir(dir.path()).args(["-B", "-e", &script]);
            if let Some(mode) = mode {
                let input = write_file(dir.path(), "input", "a\n");
                let control = write_file(dir.path(), "control", "zzz\n");
                cmd.args(jobs)
                    .args([mode, "--force", "--no-backup", "--json"])
                    .args([&input, &control]);
                let result = cmd.assert().success().stderr("");
                let report: Value = serde_json::from_slice(&result.get_output().stdout).unwrap();
                assert_eq!(report["files"][0]["is_streaming"], mode == "--streaming");
                assert_eq!(read_file(&input), rewritten);
                assert_eq!(read_file(&control), "zzz\n");
            } else {
                cmd.write_stdin("a\n")
                    .assert()
                    .success()
                    .stdout(rewritten)
                    .stderr("");
            }
            assert_eq!(read_file(&side), expected, "{script:?}, {mode:?}, {jobs:?}");
            assert_eq!(read_file(&alias), expected);
        }
    }
}

#[test]
fn substitution_write_uses_both_file_processors_and_preserves_backup() {
    for mode in ["--streaming", "--no-streaming"] {
        let dir = TempDir::new().unwrap();
        let input = write_file(dir.path(), "input", "you\n");
        let side = write_file(dir.path(), "side", "obsolete\n");
        let script = "s/you/YoU/pw side\ns/YoU/me/";
        let run = |dry_run: bool| {
            let mut cmd = sedx_isolated(dir.path());
            if dry_run {
                cmd.arg("--dry-run");
            }
            let result = cmd
                .current_dir(dir.path())
                .args([mode, "--json", "-e", script])
                .arg(&input)
                .assert()
                .success()
                .stderr("");
            let report: Value = serde_json::from_slice(&result.get_output().stdout).unwrap();
            assert_eq!(report["files"][0]["is_streaming"], mode == "--streaming");
            assert_eq!(
                report["files"][0]["printed_lines"],
                serde_json::json!(["YoU"])
            );
        };

        run(true);
        assert_eq!(read_file(&input), "you\n");
        assert_eq!(read_file(&side), "obsolete\n");

        run(false);
        assert_eq!(read_file(&input), "me\n");
        assert_eq!(read_file(&side), "YoU\n");

        sedx_isolated(dir.path()).arg("rollback").assert().success();
        assert_eq!(read_file(&input), "you\n");
        assert_eq!(read_file(&side), "YoU\n");
    }
}

#[test]
fn shared_substitution_output_keeps_file_order_with_jobs() {
    for mode in ["--streaming", "--no-streaming"] {
        for jobs in [None, Some("--jobs=2")] {
            let dir = TempDir::new().unwrap();
            write_file(dir.path(), "first", "you 1\n");
            write_file(dir.path(), "second", "you 2");
            let mut cmd = sedx_isolated(dir.path());
            cmd.args(jobs);
            cmd.current_dir(dir.path())
                .args([
                    mode,
                    "--force",
                    "--no-backup",
                    "--json",
                    "-B",
                    "s/you/YoU/w side",
                    "first",
                    "second",
                ])
                .assert()
                .success()
                .stderr("");
            assert_eq!(read_file(&dir.path().join("side")), "YoU 1\nYoU 2");
            assert_eq!(read_file(&dir.path().join("first")), "YoU 1\n");
            assert_eq!(read_file(&dir.path().join("second")), "YoU 2");
        }
    }
}

#[test]
fn substitution_write_rejects_missing_names_and_unavailable_output() {
    let dir = TempDir::new().unwrap();
    for (script, diagnostic) in [
        ("s/you/YoU/w \t", "requires a filename"),
        ("s/you/YoU/w missing/side", "script output"),
    ] {
        sedx_isolated(dir.path())
            .current_dir(dir.path())
            .args(["-B", "-e", script])
            .write_stdin("you\n")
            .assert()
            .failure()
            .stdout("")
            .stderr(predicates::str::contains(diagnostic));
    }
}

#[cfg(unix)]
#[test]
fn substitution_write_protects_all_input_operands_and_aliases() {
    for mode in ["--streaming", "--no-streaming"] {
        let dir = TempDir::new().unwrap();
        let first = write_file(dir.path(), "first", "you\n");
        let second = write_file(dir.path(), "second", "original\n");
        for (alias, target) in [("hard", &first), ("other-hard", &second)] {
            std::fs::hard_link(target, dir.path().join(alias)).unwrap();
        }
        std::os::unix::fs::symlink(&second, dir.path().join("symbolic")).unwrap();
        for output in ["first", "second", "hard", "other-hard", "symbolic"] {
            let result = sedx_isolated(dir.path())
                .current_dir(dir.path())
                .args([mode, "--force", "--no-backup", "--json", "-B", "-e"])
                .arg(format!("s/you/YoU/w {output}"))
                .args(["first", "second"])
                .assert()
                .failure();
            assert!(serde_json::from_slice::<Value>(&result.get_output().stdout).is_ok());
            assert_eq!(read_file(&first), "you\n");
            assert_eq!(read_file(&second), "original\n");
        }
    }
}

#[test]
fn streaming_library_preview_leaves_side_file_absent() {
    use sedx::{Parser, RegexFlavor, StreamProcessor};

    let dir = TempDir::new().unwrap();
    let input = write_file(dir.path(), "input", "you\n");
    let side = dir.path().join("side");
    let commands = Parser::new(RegexFlavor::BRE)
        .parse(&format!("s/you/YoU/w {}", side.display()))
        .unwrap();
    let mut processor = StreamProcessor::with_regex_flavor(commands, RegexFlavor::BRE);
    let (_, changed) = processor.preview_file_rewrite(&input).unwrap();
    assert!(changed);
    assert_eq!(read_file(&input), "you\n");
    assert!(!side.exists());
}

#[test]
fn interactive_writes_publish_only_on_approval() {
    // Side-file expectations from GNU sed 4.10 under LC_ALL=C.
    for mode in ["--streaming", "--no-streaming"] {
        for jobs in [None, Some("--jobs=1"), Some("--jobs=2")] {
            for (script, edited, written, can_stream) in [
                ("N;w side", "a\nx\n", "a\nx\n", false),
                ("N;W side", "a\nx\n", "a\n", false),
                ("s/a/b/w side", "b\nx\n", "b\n", true),
                ("s/z/b/w side", "a\nx\n", "", true),
            ] {
                for original in [None, Some("keep\n")] {
                    for (answer, approved) in [
                        ("n\n", false),
                        ("\n", false),
                        ("", false),
                        ("y\n", true),
                        ("Y\n", true),
                    ] {
                        let dir = TempDir::new().unwrap();
                        let input = write_file(dir.path(), "input", "a\nx\n");
                        let side = dir.path().join("side");
                        if let Some(original) = original {
                            std::fs::write(&side, original).unwrap();
                        }
                        let backups = dir.path().join("backups");
                        let prompt = if edited == "a\nx\n" {
                            "Write script output files? [y/N]"
                        } else {
                            "Apply changes to 1 file(s)? [y/N]"
                        };
                        let result = sedx_isolated(dir.path())
                            .current_dir(dir.path())
                            .env("LC_ALL", "C")
                            .args(jobs)
                            .args([mode, "-B", "--interactive", "--json", "--backup-dir"])
                            .arg(&backups)
                            .args(["-e", script])
                            .arg(&input)
                            .timeout(std::time::Duration::from_secs(5))
                            .write_stdin(answer)
                            .assert()
                            .success();
                        let output = result.get_output();
                        let report: Value = serde_json::from_slice(&output.stdout).unwrap();
                        assert_eq!(
                            report["files"][0]["is_streaming"],
                            can_stream && mode == "--streaming"
                        );
                        let stderr = String::from_utf8_lossy(&output.stderr);
                        assert_eq!(stderr.matches("[y/N]").count(), 1, "{script}: {stderr}");
                        assert!(stderr.contains(prompt), "{script}: {stderr}");
                        assert_eq!(stderr.contains("Operation cancelled."), !approved);
                        assert_eq!(read_file(&input), if approved { edited } else { "a\nx\n" });
                        let expected = if approved { Some(written) } else { original };
                        if let Some(expected) = expected {
                            assert_eq!(read_file(&side), expected, "{script}, {mode}, {jobs:?}");
                        } else {
                            assert!(!side.exists(), "{script}, {mode}, {jobs:?}");
                        }
                        assert_eq!(backups.exists(), approved && edited != "a\nx\n");
                    }
                }
            }
        }
    }
}

#[test]
fn interactive_writes_are_discarded_on_preview_or_failed_preparation() {
    for mode in ["--streaming", "--no-streaming"] {
        for jobs in [None, Some("--jobs=1"), Some("--jobs=2")] {
            for script in ["w side", "W side", "s/a/b/w side"] {
                for dry_run in [false, true] {
                    let dir = TempDir::new().unwrap();
                    let first = write_file(dir.path(), "first", "a\n");
                    let second = dir.path().join("second");
                    let side = write_file(dir.path(), "side", "keep\n");
                    let backups = dir.path().join("backups");
                    // Modern mode rejects malformed UTF-8. BRE/ERE preserve these bytes.
                    let second_bytes: &[u8] = if dry_run { b"a\n" } else { b"\xff\n" };
                    std::fs::write(&second, second_bytes).unwrap();
                    let mut cmd = sedx_isolated(dir.path());
                    cmd.current_dir(dir.path())
                        .env("LC_ALL", "C")
                        .args(jobs)
                        .args([mode, "--interactive", "--json", "--backup-dir"])
                        .arg(&backups)
                        .args(["-e", script])
                        .args([&first, &second])
                        .timeout(std::time::Duration::from_secs(5))
                        .write_stdin("y\n");
                    if dry_run {
                        cmd.arg("--dry-run");
                    }
                    let result = cmd.assert().code(i32::from(!dry_run));
                    let output = result.get_output();
                    let report: Value = serde_json::from_slice(&output.stdout).unwrap();
                    let stderr = String::from_utf8_lossy(&output.stderr);
                    assert!(!stderr.contains("[y/N]"), "{stderr}");
                    if dry_run {
                        assert_eq!(report["files"].as_array().unwrap().len(), 2);
                    } else {
                        assert_eq!(report["files"].as_array().unwrap().len(), 0);
                        assert!(stderr.contains("second"), "{stderr}");
                    }
                    assert_eq!(read_file(&first), "a\n");
                    assert_eq!(std::fs::read(&second).unwrap(), second_bytes);
                    assert_eq!(read_file(&side), "keep\n");
                    assert!(!backups.exists());
                }
            }
        }
    }
}

#[test]
fn interactive_writes_keep_record_and_operand_order() {
    for mode in ["--streaming", "--no-streaming"] {
        for jobs in [None, Some("--jobs=1"), Some("--jobs=2")] {
            let dir = TempDir::new().unwrap();
            let first = write_file(dir.path(), "first", "a\nx\n");
            let second = write_file(dir.path(), "second", "a\n");
            let side = write_file(dir.path(), "side", "keep\n");
            sedx_isolated(dir.path())
                .current_dir(dir.path())
                .args(jobs)
                .args([mode, "-E", "--interactive", "-e"])
                .arg("s/a/b/w side\ns/b/c/w side")
                .args([&first, &second])
                .timeout(std::time::Duration::from_secs(5))
                .write_stdin("y\n")
                .assert()
                .success();
            assert_eq!(read_file(&side), "b\nc\nb\nc\n");
            assert_eq!(read_file(&first), "c\nx\n");
            assert_eq!(read_file(&second), "c\n");
        }
    }
}

#[test]
fn ordinary_unmatched_write_still_truncates_its_destination() {
    for mode in ["--streaming", "--no-streaming"] {
        let dir = TempDir::new().unwrap();
        let input = write_file(dir.path(), "input", "a\n");
        let side = write_file(dir.path(), "side", "keep\n");
        sedx_isolated(dir.path())
            .current_dir(dir.path())
            .env("LC_ALL", "C")
            .args([mode, "-B", "-e", "s/z/b/w side"])
            .arg(&input)
            .assert()
            .success();
        assert_eq!(read_file(&input), "a\n");
        assert_eq!(read_file(&side), "");
    }
}
