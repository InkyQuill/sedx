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
