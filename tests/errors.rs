//! Tests for exit codes and error-message surface.

mod common;

use common::{sedx, sedx_isolated, write_file};
use predicates::prelude::*;
use tempfile::TempDir;

#[test]
fn file_json_preserves_script_context_on_startup_failure() {
    const READ_MISSING: &str = "Failed to read script file: missing.sed";
    const PARSE: &str = "Failed to parse expression";
    const WRITE: &str = "w side";
    const MULTILINE: &str = "# é \" \\\n# second line\n";
    let cases: &[(&[&str], &str, &str)] = &[
        (&["s/a/"], "s/a/", PARSE),
        (&["-e", "s/a/"], "s/a/", PARSE),
        (&["s/[z-a]/b/"], "s/[z-a]/b/", "Invalid range end"),
        (&["w parent/side"], "w parent/side", "parent"),
        (&["-e", WRITE, "-f", "invalid.sed"], "w side\ns/a/", PARSE),
        (&["-f", "missing.sed"], "", READ_MISSING),
        (&["-f", "missing.sed", "-e", WRITE], "", READ_MISSING),
        (
            &["-e", "s/a/b/", "-f", "missing.sed"],
            "s/a/b/",
            READ_MISSING,
        ),
        (
            &["-f", "write.sed", "-f", "missing.sed"],
            "w side\n",
            READ_MISSING,
        ),
        (
            &[
                "-e",
                WRITE,
                "-f",
                "multiline.sed",
                "-e",
                "",
                "-f",
                "write.sed",
                "-f",
                "missing.sed",
                "-e",
                "p",
                "-f",
                "later.sed",
            ],
            concat!("w side\n", "# é \" \\\n# second line\n", "\n\nw side\n"),
            READ_MISSING,
        ),
        (
            &["-e", WRITE, "-f", "bytes.sed"],
            WRITE,
            "Failed to read script file: bytes.sed",
        ),
    ];
    let modes: &[(&[&str], &[&str])] = &[
        (&[], &["f"]),
        (&["--streaming"], &["f", "g"]),
        (&["--no-streaming"], &["f"]),
        (&["--streaming", "--dry-run"], &["f"]),
        (&["--no-streaming", "--dry-run"], &["f", "g"]),
        (&["--streaming", "--interactive"], &["f", "g"]),
        (&["--no-streaming", "--interactive"], &["f"]),
    ];

    for (script, expression, diagnostic) in cases {
        for (backup, jobs) in
            [&[][..], &["--no-backup", "--force"]]
                .into_iter()
                .flat_map(|backup| {
                    [&[][..], &["--jobs", "1"], &["--jobs", "2"]].map(|jobs| (backup, jobs))
                })
        {
            for (flags, inputs) in modes {
                let root = TempDir::new().unwrap();
                let dir = root.path();
                for name in *inputs {
                    write_file(dir, name, "a\n");
                }
                write_file(dir, "side", "preserve\n");
                write_file(dir, "parent", "not a directory");
                write_file(dir, "invalid.sed", "s/a/");
                write_file(dir, "write.sed", "w side\n");
                write_file(dir, "multiline.sed", MULTILINE);
                std::fs::write(dir.join("bytes.sed"), b"\xff").unwrap();
                let home = dir.join("home");
                let result = sedx_isolated(&home)
                    .current_dir(dir)
                    .env("LC_ALL", "C")
                    .args(["-B", "--json"])
                    .args(backup)
                    .args(jobs)
                    .args(*flags)
                    .args(*script)
                    .args(*inputs)
                    .write_stdin("y\n")
                    .timeout(std::time::Duration::from_secs(5))
                    .assert()
                    .code(1)
                    .stderr(predicate::str::contains(*diagnostic))
                    .stderr(predicate::str::contains("[y/N]").not());
                let stdout = &result.get_output().stdout;
                let report: serde_json::Value =
                    serde_json::from_slice(stdout).unwrap_or_else(|error| {
                        panic!("{script:?} {jobs:?} {flags:?}: {error}: {stdout:?}")
                    });
                assert_eq!(
                    report,
                    serde_json::json!({"expression": expression, "files": []})
                );
                for name in *inputs {
                    assert_eq!(std::fs::read(dir.join(name)).unwrap(), b"a\n");
                }
                assert_eq!(std::fs::read(dir.join("side")).unwrap(), b"preserve\n");
                assert_eq!(
                    std::fs::read(dir.join("parent")).unwrap(),
                    b"not a directory"
                );
                assert_eq!(std::fs::read_dir(dir).unwrap().count(), inputs.len() + 6);
                assert!(!home.exists());
            }
        }
    }
}

#[test]
#[cfg(unix)]
fn file_json_preserves_one_report_on_apply_failure() {
    for mode in ["--streaming", "--no-streaming"] {
        for dialect in ["-B", "-E"] {
            for jobs in [&[][..], &["--jobs", "2"]] {
                for interactive in [false, true] {
                    for write_side in [false, true] {
                        let root = TempDir::new().unwrap();
                        let dir = root.path();
                        write_file(dir, "f", "a\n");
                        write_file(dir, "side", "old\n");
                        write_file(dir, "blocked", "not a directory");
                        let script = if write_side {
                            "s/a/b/\nw side"
                        } else {
                            "s/a/b/"
                        };
                        let mut command = sedx_isolated(&dir.join("home"));
                        command
                            .current_dir(dir)
                            .env("LC_ALL", "C")
                            .args([dialect, mode, "--json", "--backup-dir", "blocked/backups"])
                            .args(jobs);
                        if interactive {
                            command.arg("--interactive");
                        }
                        let result = command
                            .args(["-e", script, "f"])
                            .write_stdin("y\n")
                            .timeout(std::time::Duration::from_secs(5))
                            .assert()
                            .code(1)
                            .stderr(predicate::str::contains("blocked"))
                            .stderr(
                                predicate::str::contains("[y/N]").count(usize::from(interactive)),
                            );
                        let report: serde_json::Value =
                            serde_json::from_slice(&result.get_output().stdout).unwrap();
                        assert_eq!(report["expression"], script);
                        assert_eq!(
                            report["files"].as_array().unwrap().len(),
                            usize::from(interactive),
                        );
                        assert_eq!(std::fs::read(dir.join("f")).unwrap(), b"a\n");
                        let side = if write_side && jobs.is_empty() && !interactive {
                            b"b\n".as_slice()
                        } else {
                            b"old\n"
                        };
                        assert_eq!(std::fs::read(dir.join("side")).unwrap(), side);
                        assert_eq!(
                            std::fs::read(dir.join("blocked")).unwrap(),
                            b"not a directory",
                        );
                    }
                }
            }
        }
    }
}

#[test]
fn file_json_reports_configuration_and_script_validation_failures() {
    let root = TempDir::new().unwrap();
    let dir = root.path();
    let input = write_file(dir, "f", "a\n");
    let config_dir = dir.join(".sedx");
    std::fs::create_dir(&config_dir).unwrap();
    let config = write_file(&config_dir, "config.toml", "[");
    let result = sedx_isolated(dir)
        .args(["--json", "s/a/b/"])
        .arg(&input)
        .assert()
        .code(1)
        .stderr(predicate::str::contains("config.toml"));
    let report: serde_json::Value = serde_json::from_slice(&result.get_output().stdout).unwrap();
    assert_eq!(
        report,
        serde_json::json!({"expression": "s/a/b/", "files": []})
    );
    assert_eq!(std::fs::read(&config).unwrap(), b"[");
    std::fs::remove_file(config).unwrap();

    write_file(dir, "parent", "not a directory");
    let result = sedx_isolated(dir)
        .current_dir(dir)
        .args(["--json", "--dry-run", "w parent/side", "f"])
        .assert()
        .code(1)
        .stderr(predicate::str::contains("parent"));
    let report: serde_json::Value = serde_json::from_slice(&result.get_output().stdout).unwrap();
    assert_eq!(
        report,
        serde_json::json!({"expression": "w parent/side", "files": []})
    );
    assert_eq!(std::fs::read(input).unwrap(), b"a\n");
    assert_eq!(std::fs::read_dir(config_dir).unwrap().count(), 0);
    assert_eq!(
        std::fs::read(dir.join("parent")).unwrap(),
        b"not a directory"
    );
}

#[test]
fn file_json_reports_invalid_input_operands_before_writes() {
    let root = TempDir::new().unwrap();
    let dir = root.path();
    let home = dir.join("home");
    let f = write_file(dir, "f", "a\n");
    let side = write_file(dir, "side", "keep\n");
    std::fs::create_dir(dir.join("directory")).unwrap();
    let expression = "s/a/b/w side";
    for dialect in ["-B", "-E"] {
        for processor in ["--streaming", "--no-streaming"] {
            for jobs in [&[][..], &["--jobs", "1"], &["--jobs", "2"]] {
                for mode in [&[][..], &["--dry-run"], &["--interactive"]] {
                    for inputs in [&["directory"][..], &["f", "directory"]] {
                        let result = sedx_isolated(&home)
                            .current_dir(dir)
                            .env("LC_ALL", "C")
                            .args([dialect, processor, "--json"])
                            .args(jobs)
                            .args(mode)
                            .arg(expression)
                            .args(inputs)
                            .write_stdin("y\n")
                            .timeout(std::time::Duration::from_secs(5))
                            .assert()
                            .code(1)
                            .stderr(predicate::str::contains("directory"))
                            .stderr(predicate::str::contains("[y/N]").not());
                        let report: serde_json::Value =
                            serde_json::from_slice(&result.get_output().stdout).unwrap();
                        assert_eq!(
                            report,
                            serde_json::json!({"expression": expression, "files": []})
                        );
                        assert_eq!(std::fs::read(&f).unwrap(), b"a\n");
                        assert_eq!(std::fs::read(&side).unwrap(), b"keep\n");
                        assert!(!home.exists());
                    }
                }
            }
        }
    }
}

#[cfg(unix)]
#[test]
fn file_json_leaves_earlier_outputs_untouched_until_preparation_succeeds() {
    use std::{fs, os::unix::fs::PermissionsExt, time::Duration};

    for dialect in ["-B", "-E"] {
        for processor in ["--streaming", "--no-streaming"] {
            for (write, expected) in [
                ("w side", b"a\n"),
                ("W side", b"a\n"),
                ("s/a/b/w side", b"b\n"),
            ] {
                for existing in [false, true] {
                    let root = TempDir::new().unwrap();
                    let dir = root.path();
                    let home = dir.join("home");
                    let f = write_file(dir, "f", "a\n");
                    let side = dir.join("side");
                    if existing {
                        fs::write(&side, b"keep\n").unwrap();
                    }
                    let readonly = write_file(dir, "readonly", "old\n");
                    fs::set_permissions(&readonly, fs::Permissions::from_mode(0o444)).unwrap();
                    fs::create_dir(dir.join("directory")).unwrap();
                    let command = || {
                        let mut cmd = sedx_isolated(&home);
                        cmd.current_dir(dir)
                            .env("LC_ALL", "C")
                            .args([dialect, processor, "--json"])
                            .timeout(Duration::from_secs(5));
                        cmd
                    };

                    // Privileged runs can still exercise the rejected-input case.
                    let second_write = if write.starts_with('s') {
                        "s/a/b/w readonly"
                    } else {
                        "w readonly"
                    };
                    let cases: &[(&[&str], &str)] = &[
                        (&["-e", write, "-e", second_write, "f"], "readonly"),
                        (&["-e", "2q", "-e", write, "f", "directory"], "directory"),
                    ];
                    for &(args, diagnostic) in cases {
                        if diagnostic == "readonly"
                            && fs::OpenOptions::new().write(true).open(&readonly).is_ok()
                        {
                            continue;
                        }
                        let result = command()
                            .args(args)
                            .assert()
                            .code(1)
                            .stderr(predicate::str::contains(diagnostic))
                            .stderr(predicate::str::contains("[y/N]").not());
                        let json: serde_json::Value =
                            serde_json::from_slice(&result.get_output().stdout).unwrap();
                        assert_eq!(
                            json,
                            serde_json::json!({
                                "expression": format!("{}\n{}", args[1], args[3]),
                                "files": [],
                            }),
                        );
                        assert_eq!(fs::read(&f).unwrap(), b"a\n");
                        assert_eq!(fs::read(&readonly).unwrap(), b"old\n");
                        if existing {
                            assert_eq!(fs::read(&side).unwrap(), b"keep\n");
                        } else {
                            assert!(!side.exists());
                        }
                        assert!(!home.exists());
                    }

                    let result = command()
                        .args(["-e", write, "-e", "1q5", "f", "directory"])
                        .assert()
                        .code(5)
                        .stderr(predicate::str::is_empty());
                    let report: serde_json::Value =
                        serde_json::from_slice(&result.get_output().stdout).unwrap();
                    assert_eq!(report["files"].as_array().unwrap().len(), 1);
                    assert_eq!(fs::read(&side).unwrap(), expected);
                    let expected_input = if write.starts_with('s') {
                        expected
                    } else {
                        b"a\n"
                    };
                    assert_eq!(fs::read(&f).unwrap(), expected_input);
                }
            }
        }
    }
}

#[cfg(unix)]
#[test]
fn file_json_config_creation_failure_leaves_script_outputs_untouched() {
    use std::fs;
    use std::io::ErrorKind;
    use std::os::unix::fs::PermissionsExt;

    let root = TempDir::new().unwrap();
    let dir = root.path();
    let home = dir.join("home");
    fs::create_dir(&home).unwrap();
    fs::set_permissions(&home, fs::Permissions::from_mode(0o555)).unwrap();
    match fs::create_dir(home.join("probe")) {
        Ok(()) => {
            eprintln!("skipping: the process can write to a mode-0555 directory");
            return;
        }
        Err(error) => assert_eq!(error.kind(), ErrorKind::PermissionDenied),
    }
    let f = write_file(dir, "f", "a\n");
    let side = dir.join("side");
    for expression in ["w side", "W side", "s/a/b/w side"] {
        for processor in ["--streaming", "--no-streaming"] {
            for jobs in [&[][..], &["--jobs", "1"], &["--jobs", "2"]] {
                for mode in [&[][..], &["--dry-run"], &["--interactive"]] {
                    for existing in [false, true] {
                        if existing {
                            fs::write(&side, b"keep\n").unwrap();
                        }
                        let result = sedx_isolated(&home)
                            .current_dir(dir)
                            .env("LC_ALL", "C")
                            .args(["-B", processor, "--json", "--no-backup", "--force"])
                            .args(jobs)
                            .args(mode)
                            .args([expression, "f"])
                            .write_stdin("y\n")
                            .timeout(std::time::Duration::from_secs(5))
                            .assert()
                            .code(1)
                            .stderr(predicate::str::contains("Permission denied"))
                            .stderr(predicate::str::contains("[y/N]").not());
                        let report: serde_json::Value =
                            serde_json::from_slice(&result.get_output().stdout).unwrap();
                        assert_eq!(
                            report,
                            serde_json::json!({"expression": expression, "files": []})
                        );
                        assert_eq!(fs::read(&f).unwrap(), b"a\n");
                        if existing {
                            assert_eq!(fs::read(&side).unwrap(), b"keep\n");
                            fs::remove_file(&side).unwrap();
                        } else {
                            assert!(!side.exists());
                        }
                        assert_eq!(fs::read_dir(&home).unwrap().count(), 0);
                    }
                }
            }
        }
    }
}

#[test]
fn startup_failures_keep_text_only_for_stdin_and_without_json() {
    let root = TempDir::new().unwrap();
    write_file(root.path(), "f", "a\n");
    for (options, files) in [(&["--json"][..], &[][..]), (&[], &["f"][..])] {
        for (script, diagnostic) in [
            (&["s/a/"][..], "Failed to parse expression"),
            (
                &["-e", "p", "-f", "missing.sed"][..],
                "Failed to read script file",
            ),
        ] {
            sedx_isolated(root.path())
                .current_dir(root.path())
                .args(options)
                .args(script)
                .args(files)
                .write_stdin("a\n")
                .assert()
                .code(1)
                .stdout(predicate::str::is_empty())
                .stderr(predicate::str::contains(diagnostic));
        }
    }
}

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

#[cfg(target_os = "linux")]
#[test]
fn script_write_errors_identify_the_destination() {
    // With first = b"x\n" and an empty box, GNU sed 4.10
    // LC_ALL=C sed -s 's/x/y/
    // w box/side/.' first
    // exits 4 with empty stdout and names box/side/. in stderr.
    for (destination, reason) in [
        ("box/missing/side", "No such file or directory"),
        ("box/side/", "Is a directory"),
        ("box/side/.", "No such file or directory"),
        ("box", "Expected a regular file"),
    ] {
        for command in ["w", "W"] {
            for mode in ["--streaming", "--no-streaming"] {
                for json in [true, false] {
                    let temp = TempDir::new().unwrap();
                    let dir = temp.path();
                    let input = write_file(dir, "first", "x\n");
                    std::fs::create_dir(dir.join("box")).unwrap();
                    let expression = format!("s/x/y/\n{command} {destination}");
                    let mut cmd = sedx_isolated(&dir.join("home"));
                    cmd.current_dir(dir).env("LC_ALL", "C").args([
                        "-B",
                        mode,
                        "--force",
                        "--no-backup",
                    ]);
                    if json {
                        cmd.arg("--json");
                    }
                    let result = cmd
                        .args([&expression, "first"])
                        .assert()
                        .code(1)
                        .stderr(predicate::str::contains(format!(
                            "Cannot prepare script output {destination}:"
                        )))
                        .stderr(predicate::str::contains(reason))
                        .stderr(predicate::str::contains("File not found:").not());
                    let stdout = &result.get_output().stdout;
                    if json {
                        let report: serde_json::Value = serde_json::from_slice(stdout).unwrap();
                        assert_eq!(report["files"], serde_json::json!([]));
                    } else {
                        assert!(stdout.is_empty());
                    }
                    assert_eq!(std::fs::read(input).unwrap(), b"x\n");
                    assert!(dir.join("box").read_dir().unwrap().next().is_none());
                }
            }
        }
    }
}

#[cfg(target_os = "linux")]
#[test]
fn script_output_flush_failure_reports_empty_result() {
    assert_script_output_size_failure(2048, "Cannot finish script output box/side");
}

#[cfg(target_os = "linux")]
#[test]
fn script_output_write_failure_reports_empty_result() {
    assert_script_output_size_failure(16384, "Cannot write to script output box/side");
}

#[cfg(target_os = "linux")]
fn assert_script_output_size_failure(line_len: usize, diagnostic: &str) {
    use std::{fs, io, os::unix::process::CommandExt, process::Command};

    const LIMIT: libc::rlim_t = 1024;
    let original = format!("{}\n", "x".repeat(line_len));
    for command in ["w", "W"] {
        let expression = format!("{command} box/side");
        for mode in ["--streaming", "--no-streaming"] {
            for json in [true, false] {
                let temp = TempDir::new().unwrap();
                let dir = temp.path();
                let home = dir.join("home");
                fs::create_dir_all(home.join(".sedx")).unwrap();
                fs::write(home.join(".sedx/config.toml"), b"").unwrap();
                fs::create_dir(dir.join("box")).unwrap();
                let input = write_file(dir, "first", &original);

                let mut cmd = Command::new(env!("CARGO_BIN_EXE_sedx"));
                cmd.current_dir(dir)
                    .env("LC_ALL", "C")
                    .env("NO_COLOR", "1")
                    .env("SEDX_HOME", &home)
                    .args(["-B", mode, "--force", "--no-backup"]);
                if json {
                    cmd.arg("--json");
                }
                cmd.args([&expression, "first"]);
                // SAFETY: The child hook only invokes async-signal-safe operations.
                unsafe {
                    cmd.pre_exec(|| {
                        let limit = libc::rlimit {
                            rlim_cur: LIMIT,
                            rlim_max: LIMIT,
                        };
                        if libc::signal(libc::SIGXFSZ, libc::SIG_IGN) == libc::SIG_ERR
                            || libc::setrlimit(libc::RLIMIT_FSIZE, &limit) != 0
                        {
                            return Err(io::Error::last_os_error());
                        }
                        Ok(())
                    });
                }
                let result = assert_cmd::Command::from_std(cmd)
                    .assert()
                    .code(1)
                    .stderr(predicate::str::contains(diagnostic))
                    .stderr(predicate::str::contains("File too large"));
                let stdout = &result.get_output().stdout;
                let case = format!("{expression} {mode}, json={json}, line_len={line_len}");
                if json {
                    let report: serde_json::Value = serde_json::from_slice(stdout)
                        .unwrap_or_else(|error| panic!("{case}: {error}, stdout={stdout:?}"));
                    assert_eq!(
                        report,
                        serde_json::json!({"expression": expression, "files": []}),
                        "{case}"
                    );
                } else {
                    assert!(stdout.is_empty(), "{case}: stdout={stdout:?}");
                }
                assert_eq!(fs::read(input).unwrap(), original.as_bytes(), "{case}");
                // In file JSON mode the size limit is hit on staged output
                // during preparation, before the destination is published.
                if json {
                    assert!(!dir.join("box/side").exists(), "{case}");
                } else {
                    assert_eq!(
                        fs::read(dir.join("box/side")).unwrap(),
                        "x".repeat(LIMIT as usize).as_bytes(),
                        "{case}"
                    );
                }
                assert_eq!(fs::read_dir(dir).unwrap().count(), 3, "{case}");
                assert_eq!(
                    fs::read_dir(dir.join("box")).unwrap().count(),
                    usize::from(!json),
                    "{case}"
                );
                assert_eq!(
                    fs::read_dir(home.join(".sedx")).unwrap().count(),
                    1,
                    "{case}"
                );
            }
        }
    }
}

#[test]
fn missing_input_reports_partial_result_and_exits_two() {
    // LC_ALL=C sed -s 's/old_name/new_name/g' a.rs missing b.rs
    // returns 2 and prints b"new_name new_name\nkeep\nnew_name".
    // With only missing as input, GNU sed returns 2 with empty stdout.
    let expression = "s/old_name/new_name/g";
    let fixtures = [
        ("a.rs", "old_name old_name\n", "new_name new_name\n"),
        ("b.rs", "keep\nold_name", "keep\nnew_name"),
    ];

    for mode in ["--streaming", "--no-streaming"] {
        for dry_run in [false, true] {
            for json in [false, true] {
                for operands in [&["missing"][..], &["a.rs", "missing", "b.rs"][..]] {
                    let temp = TempDir::new().unwrap();
                    let dir = temp.path();
                    let paths = fixtures.map(|(name, original, _)| write_file(dir, name, original));
                    let mut cmd = sedx_isolated(&dir.join("home"));
                    cmd.current_dir(dir).env("LC_ALL", "C").args([
                        "-B",
                        mode,
                        "--no-backup",
                        "--force",
                    ]);
                    if dry_run {
                        cmd.arg("--dry-run");
                    }
                    if json {
                        cmd.arg("--json");
                    }
                    let mixed = operands.len() > 1;
                    let result = cmd.args([expression]).args(operands).assert();
                    let output = result.get_output();
                    assert_eq!(
                        output.status.code(),
                        Some(2),
                        "{mode}, dry_run={dry_run}, json={json}, operands={operands:?}"
                    );
                    let stderr = String::from_utf8_lossy(&output.stderr);
                    assert!(stderr.contains("File not found: 'missing'"), "{stderr}");
                    assert!(
                        stderr.contains("Check the file path is correct"),
                        "{stderr}"
                    );

                    let canonical_paths = paths.map(|path| path.canonicalize().unwrap());
                    let expected_paths: Vec<_> = if mixed {
                        canonical_paths
                            .iter()
                            .map(|path| path.to_str().unwrap())
                            .collect()
                    } else {
                        Vec::new()
                    };
                    if json {
                        let report: serde_json::Value =
                            serde_json::from_slice(&output.stdout).unwrap();
                        let files = report["files"].as_array().unwrap();
                        let reported_paths: Vec<_> = files
                            .iter()
                            .map(|file| {
                                assert_eq!(file["is_streaming"], mode == "--streaming");
                                file["path"].as_str().unwrap()
                            })
                            .collect();
                        assert_eq!(reported_paths, expected_paths);
                    } else {
                        let stdout = String::from_utf8_lossy(&output.stdout);
                        assert!(!stdout.contains("missing"), "{stdout}");
                        let reported_paths: Vec<_> = stdout
                            .lines()
                            .filter(|line| {
                                canonical_paths
                                    .iter()
                                    .any(|path| path.to_str() == Some(*line))
                            })
                            .collect();
                        assert_eq!(reported_paths, expected_paths);
                    }

                    for (name, original, updated) in fixtures {
                        let expected = if mixed && !dry_run { updated } else { original };
                        assert_eq!(std::fs::read(dir.join(name)).unwrap(), expected.as_bytes());
                    }
                    assert!(!dir.join("missing").exists());
                }
            }
        }
    }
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

#[test]
fn branch_ranges_reject_invalid_addresses_and_undefined_labels_before_editing() {
    let dir = TempDir::new().unwrap();
    let input = "x\nend\nx";
    for (script, diagnostic) in [
        (
            "/start/,/[/b;s/x/X/",
            "pattern address is missing closing '/'",
        ),
        ("s/x/X/;/start/,/end/b absent", "Undefined label: absent"),
        ("s/x/X/;/start/,/end/t absent", "Undefined label: absent"),
        ("s/x/X/;/start/,/end/T absent", "Undefined label: absent"),
    ] {
        for dialect in ["-B", "-E"] {
            sedx_isolated(dir.path())
                .env("LC_ALL", "C")
                .args([dialect, "-e", script])
                .write_stdin(input)
                .assert()
                .code(1)
                .stdout(predicate::str::is_empty())
                .stderr(predicate::str::contains(diagnostic));

            for mode in ["--streaming", "--no-streaming"] {
                let file = write_file(dir.path(), "input.txt", input);
                sedx_isolated(dir.path())
                    .env("LC_ALL", "C")
                    .args([dialect, mode, "--force", "--no-backup", "-e", script])
                    .arg(&file)
                    .assert()
                    .code(1)
                    .stderr(predicate::str::contains(diagnostic));
                assert_eq!(std::fs::read(file).unwrap(), input.as_bytes(), "{script}");
            }
        }
    }
}

#[cfg(target_os = "linux")]
#[test]
fn file_json_stages_many_script_outputs_with_one_descriptor_each() -> anyhow::Result<()> {
    use std::{
        fs, io,
        os::unix::{fs::PermissionsExt, process::CommandExt},
        process::Command,
    };

    for (count, limit) in [(15, 32), (520, 1024)] {
        for mode in ["--streaming", "--no-streaming"] {
            for dialect in ["-B", "-E"] {
                for (existing, mask) in [false, true].into_iter().flat_map(|existing| {
                    [0o0200, 0o0400, 0o0600, 0o0077].map(move |mask| (existing, mask))
                }) {
                    let temp = TempDir::new()?;
                    let root = temp.path();
                    fs::write(root.join("f"), b"a\n")?;
                    let mut script = String::new();
                    for i in 0..count {
                        // Exercise all three ways to write a script output.
                        let template = match i % 3 {
                            0 => "w",
                            1 => "W",
                            _ => "s/a/a/w",
                        };
                        script.push_str(&format!("{template} out{i}\n"));
                        if existing {
                            let path = root.join(format!("out{i}"));
                            fs::write(&path, b"old\n")?;
                            fs::set_permissions(path, fs::Permissions::from_mode(0o600))?;
                        }
                    }
                    fs::write(root.join("outputs.sed"), &script)?;
                    let mut command = Command::new(env!("CARGO_BIN_EXE_sedx"));
                    command
                        .current_dir(root)
                        .env("LC_ALL", "C")
                        .env("SEDX_HOME", root.join("state"))
                        .env("TMPDIR", root)
                        .args([dialect, mode, "--json", "-f", "outputs.sed", "f"]);
                    // SAFETY: These calls affect only the forked child before exec.
                    unsafe {
                        command.pre_exec(move || {
                            libc::umask(mask);
                            let limit = libc::rlimit {
                                rlim_cur: limit,
                                rlim_max: limit,
                            };
                            if libc::setrlimit(libc::RLIMIT_NOFILE, &limit) == 0 {
                                Ok(())
                            } else {
                                Err(io::Error::last_os_error())
                            }
                        });
                    }
                    let output = command.output()?;
                    assert!(
                        output.status.success(),
                        "{count} {mode} {dialect} {existing} umask {mask:04o}: {output:?}"
                    );
                    assert!(output.stderr.is_empty(), "{output:?}");
                    let report: serde_json::Value = serde_json::from_slice(&output.stdout)?;
                    assert_eq!(report["expression"], script);
                    assert_eq!(report["files"].as_array().unwrap().len(), 1);
                    for i in 0..count {
                        let path = root.join(format!("out{i}"));
                        let expected_mode = if existing { 0o600 } else { 0o666 & !mask };
                        assert_eq!(
                            fs::metadata(&path)?.permissions().mode() & 0o777,
                            expected_mode
                        );
                        // The child umask can remove owner read access from a new output.
                        fs::set_permissions(&path, fs::Permissions::from_mode(0o600))?;
                        assert_eq!(fs::read(path)?, b"a\n");
                    }
                    assert_eq!(fs::read(root.join("f"))?, b"a\n");
                    assert!(!fs::read_dir(root)?.any(|entry| {
                        entry
                            .unwrap()
                            .file_name()
                            .to_string_lossy()
                            .starts_with(".sedx-")
                    }));
                }
            }
        }
    }
    Ok(())
}
