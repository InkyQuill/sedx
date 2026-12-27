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

mod live_stdin {
    use std::io::{BufReader, Read, Write};
    use std::path::Path;
    use std::process::{Child, Command, ExitStatus, Stdio};
    use std::sync::mpsc::{self, Receiver};
    use std::thread;
    use std::time::{Duration, Instant};

    const TIMEOUT: Duration = Duration::from_secs(2);

    struct Pipeline {
        child: Child,
        stdout: Receiver<u8>,
        stderr: Receiver<Vec<u8>>,
    }

    impl Pipeline {
        fn start(home: &Path, args: &[&str]) -> Self {
            let mut child = Command::new(env!("CARGO_BIN_EXE_sedx"))
                .args(args)
                .current_dir(home)
                .env("LC_ALL", "C")
                .env("SEDX_HOME", home)
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .stderr(Stdio::piped())
                .spawn()
                .unwrap();
            let stdout = BufReader::new(child.stdout.take().unwrap());
            let (send, receive) = mpsc::channel();
            thread::spawn(move || {
                for byte in stdout.bytes() {
                    if send.send(byte.unwrap()).is_err() {
                        break;
                    }
                }
            });
            // A diagnostic with a backtrace can fill the pipe before exit.
            // Drain it while stdin stays open, just as we do for stdout.
            let mut errors = child.stderr.take().unwrap();
            let (send_errors, stderr) = mpsc::channel();
            thread::spawn(move || {
                let mut bytes = Vec::new();
                errors.read_to_end(&mut bytes).unwrap();
                let _ = send_errors.send(bytes);
            });
            Self {
                child,
                stdout: receive,
                stderr,
            }
        }

        fn send(&mut self, data: &[u8]) {
            self.child.stdin.as_mut().unwrap().write_all(data).unwrap();
        }

        fn expect_output(&self, expected: &[u8]) {
            for byte in expected {
                assert_eq!(self.stdout.recv_timeout(TIMEOUT), Ok(*byte));
            }
        }

        fn wait(&mut self) -> ExitStatus {
            let deadline = Instant::now() + TIMEOUT;
            loop {
                if let Some(status) = self.child.try_wait().unwrap() {
                    return status;
                }
                assert!(Instant::now() < deadline, "sedx is still waiting for input");
                thread::sleep(Duration::from_millis(5));
            }
        }

        fn check_exit(&mut self, code: i32) {
            assert_eq!(self.wait().code(), Some(code));
            assert_eq!(
                self.stdout.recv_timeout(TIMEOUT),
                Err(mpsc::RecvTimeoutError::Disconnected)
            );
            let errors = self.stderr.recv_timeout(TIMEOUT).unwrap();
            assert!(errors.is_empty(), "{errors:?}");
        }
    }

    impl Drop for Pipeline {
        fn drop(&mut self) {
            let _ = self.child.kill();
            let _ = self.child.wait();
        }
    }

    #[test]
    fn compatible_quit_exits_while_writer_remains_open() {
        let home = tempfile::tempdir().unwrap();
        for count in [1, 2048] {
            for (flags, script, output, status) in [
                (&["-B"][..], "1q", &b"a\n"[..], 0),
                (&["-B"][..], "1q7", &b"a\n"[..], 7),
                (&["-B"][..], "1Q9", &b""[..], 9),
                (&["-B", "-n"][..], "1q", &b""[..], 0),
                (&["-B", "-n"][..], "1{p;q};$p", &b"a\n"[..], 0),
            ] {
                let args: Vec<_> = flags.iter().copied().chain([script]).collect();
                let mut pipeline = Pipeline::start(home.path(), &args);
                pipeline.send(&b"a\n".repeat(count));
                pipeline.expect_output(output);
                pipeline.check_exit(status);
            }
        }
    }

    #[test]
    fn prints_complete_cycles_and_explicit_output_before_eof() {
        let home = tempfile::tempdir().unwrap();
        let mut pipeline = Pipeline::start(home.path(), &["-E", "s/(a)/X/p"]);
        pipeline.send(b"a\n");
        pipeline.expect_output(b"X\nX\n");
        pipeline.send(b"b\na");
        pipeline.expect_output(b"b\n");
        assert!(pipeline.child.try_wait().unwrap().is_none());
        pipeline.send(b"\n");
        pipeline.expect_output(b"X\nX\n");
        pipeline.child.stdin.take();
        pipeline.check_exit(0);
    }

    #[test]
    fn publishes_script_output_on_quit_while_writer_remains_open() {
        let home = tempfile::tempdir().unwrap();
        let output = super::common::write_file(home.path(), "out", "old\n");
        let mut pipeline = Pipeline::start(home.path(), &["-B", "-e", "s/a/X/w out", "-e", "2q7"]);
        pipeline.send(b"a\n");
        pipeline.expect_output(b"X\n");
        assert_eq!(std::fs::read(&output).unwrap(), b"old\n");

        pipeline.send(b"a\n");
        pipeline.expect_output(b"X\n");
        pipeline.check_exit(7);
        assert_eq!(std::fs::read(output).unwrap(), b"X\nX\n");
    }

    #[test]
    fn lookahead_checks_for_a_byte_and_only_when_the_address_is_reached() {
        let home = tempfile::tempdir().unwrap();
        let mut pipeline = Pipeline::start(home.path(), &["-B", "2,$s/a/X/"]);
        pipeline.send(b"a\n");
        pipeline.expect_output(b"a\n");
        pipeline.send(b"a\na");
        pipeline.expect_output(b"X\n");
        pipeline.child.stdin.take();
        pipeline.expect_output(b"X");
        pipeline.check_exit(0);
    }

    #[test]
    fn next_flushes_queued_text_before_waiting_for_more_input() {
        let home = tempfile::tempdir().unwrap();
        let mut pipeline = Pipeline::start(home.path(), &["-B", "aX\nn"]);
        pipeline.send(b"a\n");
        pipeline.expect_output(b"a\nX\n");
        pipeline.child.stdin.take();
        pipeline.check_exit(0);
    }

    #[test]
    fn buffered_routes_wait_for_eof_and_keep_the_first_line() {
        let home = tempfile::tempdir().unwrap();
        for args in [
            &["-B", "--no-streaming", "1q"][..],
            &["-B", "--streaming", "b end;d;:end;1q"][..],
        ] {
            let mut pipeline = Pipeline::start(home.path(), args);
            pipeline.send(b"a\nb\n");
            assert_eq!(
                pipeline.stdout.recv_timeout(Duration::from_millis(100)),
                Err(mpsc::RecvTimeoutError::Timeout)
            );
            pipeline.child.stdin.take();
            pipeline.expect_output(b"a\n");
            pipeline.check_exit(0);
        }
    }

    #[test]
    fn invalid_fallback_script_exits_before_reading_input() {
        let home = tempfile::tempdir().unwrap();
        let mut pipeline = Pipeline::start(home.path(), &["-B", "b missing"]);
        assert_eq!(pipeline.wait().code(), Some(1));
        let error = String::from_utf8(pipeline.stderr.recv_timeout(TIMEOUT).unwrap()).unwrap();
        assert!(error.contains("Undefined label: missing"), "{error}");
    }
}

#[test]
fn stdin_streaming_matches_buffered_output_and_fallback() {
    let home = tempfile::tempdir().unwrap();
    let cases: &[(&str, &[u8], &[u8])] = &[
        (
            "p;=;F;l",
            b"a\r\n\xff",
            b"a\r\n1\n-\na\\r$\na\r\n\xff\n2\n-\n\\377$\n\xff",
        ),
        ("s/a/A/;s//X/p", b"aa\r\n\na", b"AX\r\nAX\r\n\nA"),
        ("N;P;D", b"a\nb\nc", b"a\nb\nc"),
        ("aX\nN", b"a\nb", b"X\na\nb"),
        ("aX\nN", b"a", b"a\nX\n"),
        ("h;g;p", b"a\r\nb", b"a\r\na\r\nb\nb"),
        ("1{p;q};$p", b"a", b"a\na\n"),
        ("b end;d;:end;p", b"a\n", b"a\na\n"),
    ];
    for mode in ["--streaming", "--no-streaming"] {
        for &(script, input, expected) in cases {
            common::sedx_isolated(home.path())
                .env("LC_ALL", "C")
                .args(["-B", mode, script])
                .write_stdin(input)
                .assert()
                .success()
                .stdout(expected)
                .stderr("");
        }
    }
}

#[test]
fn stdin_script_writes_preserve_order_quit_and_dry_run() {
    let home = tempfile::tempdir().unwrap();
    let dir = tempfile::tempdir().unwrap();
    for mode in ["--streaming", "--no-streaming"] {
        for dry_run in [false, true] {
            let output = common::write_file(dir.path(), "out", "old");
            let mut command = common::sedx_isolated(home.path());
            command.current_dir(dir.path()).env("LC_ALL", "C");
            if dry_run {
                command.arg("--dry-run");
            }
            command
                .args([
                    "-B",
                    mode,
                    "-e",
                    "s/a/X/w out",
                    "-e",
                    "s/X/Y/w out",
                    "-e",
                    "1q",
                ])
                .write_stdin("a\na\n")
                .assert()
                .success()
                .stdout("Y\n")
                .stderr("");
            assert_eq!(
                std::fs::read(output).unwrap(),
                if dry_run { &b"old"[..] } else { &b"X\nY\n"[..] }
            );
        }
    }
}

#[test]
fn streaming_stdin_read_failure_preserves_existing_and_missing_outputs() {
    let home = tempfile::tempdir().unwrap();
    for (input, stdout) in [(&b"\xff\n"[..], &b""[..]), (&b"a\n\xff\n"[..], &b"Y\n"[..])] {
        let dir = tempfile::tempdir().unwrap();
        let existing = common::write_file(dir.path(), "existing", "old\n");
        common::sedx_isolated(home.path())
            .current_dir(dir.path())
            .env("LC_ALL", "C")
            .args(["-e", "s/a/X/w existing", "-e", "s/X/Y/w missing"])
            .write_stdin(input)
            .assert()
            .code(1)
            .stdout(stdout)
            .stderr(predicate::str::contains("UTF-8"));
        assert_eq!(std::fs::read(existing).unwrap(), b"old\n");
        assert!(!dir.path().join("missing").exists());
    }
}

#[cfg(target_os = "linux")]
#[test]
fn streaming_stdin_io_failure_preserves_outputs_in_bre() {
    let dir = tempfile::tempdir().unwrap();
    let output = common::write_file(dir.path(), "out", "old\n");
    let directory_input = std::fs::File::open(dir.path()).unwrap();
    let result = std::process::Command::new(env!("CARGO_BIN_EXE_sedx"))
        .current_dir(dir.path())
        .env("SEDX_HOME", dir.path())
        .env("LC_ALL", "C")
        .args(["-B", "s/a/X/w out"])
        .stdin(directory_input)
        .output()
        .unwrap();
    assert_eq!(result.status.code(), Some(1));
    assert!(result.stdout.is_empty());
    assert!(String::from_utf8_lossy(&result.stderr).contains("Failed to read line"));
    assert_eq!(std::fs::read(output).unwrap(), b"old\n");
}

#[cfg(target_os = "linux")]
#[test]
fn streaming_stdin_stdout_failure_publishes_auxiliary_outputs_on_eof_or_quit() {
    use std::fs::{File, read};
    use std::process::Command;

    type Case<'a> = (&'a [&'a str], &'a [u8], &'a [u8], i32);
    let cases: &[Case<'_>] = &[
        (&["-B", "s/a/X/w out"], b"X\nX\n", b"", 1),
        (&["-B", "s/z/X/w out"], b"", b"", 1),
        (
            &[
                "-B",
                "-n",
                "-e",
                "s/a/X/w out",
                "-e",
                "s/X/Y/pw other",
                "-e",
                "1q7",
            ],
            b"X\n",
            b"Y\n",
            1,
        ),
        (&["-B", "-n", "s/a/X/w out"], b"X\nX\n", b"", 0),
    ];
    for existing in [false, true] {
        for &(args, expected, other, code) in cases {
            let dir = tempfile::tempdir().unwrap();
            let out = dir.path().join("out");
            if existing {
                std::fs::write(&out, b"old\n").unwrap();
            }
            let source = dir.path().join("input");
            std::fs::write(&source, b"a\na\n").unwrap();
            let result = Command::new(env!("CARGO_BIN_EXE_sedx"))
                .args(args)
                .current_dir(dir.path())
                .env("SEDX_HOME", dir.path())
                .env("LC_ALL", "C")
                .stdin(File::open(source).unwrap())
                .stdout(File::options().write(true).open("/dev/full").unwrap())
                .output()
                .unwrap();

            assert_eq!(result.status.code(), Some(code), "{args:?}: {result:?}");
            let stderr = String::from_utf8_lossy(&result.stderr);
            if code == 0 {
                assert!(stderr.is_empty(), "{args:?}: {stderr}");
            } else {
                assert!(
                    stderr.contains("Failed to write stdout"),
                    "{args:?}: {stderr}"
                );
                assert!(
                    stderr.contains("No space left on device"),
                    "{args:?}: {stderr}"
                );
            }
            assert_eq!(read(out).unwrap(), expected, "{args:?}");
            if !other.is_empty() {
                assert_eq!(read(dir.path().join("other")).unwrap(), other, "{args:?}");
            }
        }
    }
}

#[test]
fn streaming_stdin_commits_empty_outputs_on_success() {
    let home = tempfile::tempdir().unwrap();
    for input in ["", "b\n"] {
        let dir = tempfile::tempdir().unwrap();
        let existing = common::write_file(dir.path(), "existing", "old\n");
        common::sedx_isolated(home.path())
            .current_dir(dir.path())
            .env("LC_ALL", "C")
            .args(["-B", "-e", "s/a/X/w existing", "-e", "s/a/Y/w missing"])
            .write_stdin(input)
            .assert()
            .success()
            .stdout(input)
            .stderr("");
        assert!(std::fs::read(existing).unwrap().is_empty());
        assert!(
            std::fs::read(dir.path().join("missing"))
                .unwrap()
                .is_empty()
        );
    }
}

#[test]
fn stdin_stdout_aliases_script_output_by_file_identity() {
    use std::fs::{File, hard_link, read};
    use std::process::Command;

    for destination in ["out", "alias"] {
        let cases = [
            (vec!["-B", "-e", "s/a/X/"], "X\nb\n", 0, None),
            (vec!["-B", "-e", "s/z/X/"], "a\nb\n", 0, None),
            (
                vec!["-B", "-n", "-e", "s/a/LONG/"],
                "X\nNG\n",
                0,
                Some("1s/LONG/X/p"),
            ),
            (vec!["-B", "-e", "s/a/X/"], "X\n", 7, Some("1q7")),
            (
                vec!["-E", "-e", "1{s/a+/X/"],
                "Y\nb\n",
                0,
                Some("s/X/Y/w other\n}"),
            ),
        ];
        for (mut args, expected, code, next) in cases {
            let dir = tempfile::tempdir().unwrap();
            let input = common::write_file(dir.path(), "input", "a\nb\n");
            let out = dir.path().join("out");
            let stdout = File::create(&out).unwrap();
            if destination == "alias" {
                hard_link(&out, dir.path().join(destination)).unwrap();
            }

            let script = format!("{}w {destination}", args.pop().unwrap());
            args.push(&script);
            if let Some(next) = next {
                args.extend(["-e", next]);
            }
            let result = Command::new(env!("CARGO_BIN_EXE_sedx"))
                .args(&args)
                .current_dir(dir.path())
                .env("SEDX_HOME", dir.path())
                .env("LC_ALL", "C")
                .stdin(File::open(input).unwrap())
                .stdout(stdout)
                .output()
                .unwrap();

            assert_eq!(result.status.code(), Some(code), "{args:?}: {result:?}");
            assert!(result.stderr.is_empty(), "{args:?}: {result:?}");
            assert_eq!(read(&out).unwrap(), expected.as_bytes(), "{args:?}");
            if destination == "alias" {
                assert_eq!(
                    read(dir.path().join(destination)).unwrap(),
                    expected.as_bytes()
                );
            }
            if args[0] == "-E" {
                assert_eq!(read(dir.path().join("other")).unwrap(), b"Y\n");
            }
        }
    }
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

#[test]
fn buffered_stdin_rejects_input_beyond_the_configured_memory_budget() {
    let home = tempfile::tempdir().unwrap();
    let config = home.path().join(".sedx");
    std::fs::create_dir(&config).unwrap();
    std::fs::write(
        config.join("config.toml"),
        "[processing]\nmax_memory_mb = 10\n",
    )
    .unwrap();
    common::sedx_isolated(home.path())
        .args(["-B", "--no-streaming", "b"])
        .write_stdin(vec![b'x'; 10 * 1024 * 1024 + 1])
        .assert()
        .failure()
        .stdout("")
        .stderr(predicate::str::contains("processing.max_memory_mb limit"));
}
