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
    }

    impl Pipeline {
        fn start(home: &Path, args: &[&str]) -> Self {
            let mut child = Command::new(env!("CARGO_BIN_EXE_sedx"))
                .args(args)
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
            Self {
                child,
                stdout: receive,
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
            let mut errors = Vec::new();
            self.child
                .stderr
                .take()
                .unwrap()
                .read_to_end(&mut errors)
                .unwrap();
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
        let mut error = String::new();
        pipeline
            .child
            .stderr
            .take()
            .unwrap()
            .read_to_string(&mut error)
            .unwrap();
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
