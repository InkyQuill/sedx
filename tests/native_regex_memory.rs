//! Exercise glibc's compile failure in a child with bounded address space.
#![cfg(all(target_os = "linux", target_env = "gnu", target_pointer_width = "64"))]

use std::fs;
use std::io;
use std::os::unix::process::CommandExt;
use std::path::Path;
use std::process::{Command, Output, Stdio};
use std::time::{Duration, Instant};

const INPUT: &[u8] = b"a\n";
const MEMORY_ERROR: &str = "Memory exhausted during native regex compilation";

fn capped_sedx(dir: &Path, args: &[&str]) -> Output {
    let input = dir.join("stdin");
    fs::write(&input, INPUT).unwrap();
    let stdout = tempfile::NamedTempFile::new_in(dir).unwrap();
    let stderr = tempfile::NamedTempFile::new_in(dir).unwrap();
    let mut command = Command::new(env!("CARGO_BIN_EXE_sedx"));
    command
        .current_dir(dir)
        .env("LC_ALL", "C")
        .env("NO_COLOR", "1")
        .env("SEDX_HOME", dir.join("home"))
        .args(args)
        .stdin(fs::File::open(input).unwrap())
        .stdout(Stdio::from(stdout.reopen().unwrap()))
        .stderr(Stdio::from(stderr.reopen().unwrap()));
    // SAFETY: the hook uses only setrlimit and reports its errno to the parent.
    // An error aborts exec, so the regex can never run without these limits.
    unsafe {
        command.pre_exec(|| {
            for (resource, bytes) in [(libc::RLIMIT_AS, 96 * 1024 * 1024), (libc::RLIMIT_CORE, 0)] {
                let limit = libc::rlimit {
                    rlim_cur: bytes,
                    rlim_max: bytes,
                };
                if libc::setrlimit(resource, &limit) != 0 {
                    return Err(io::Error::last_os_error());
                }
            }
            Ok(())
        });
    }
    let mut child = command
        .spawn()
        .unwrap_or_else(|error| panic!("cannot start capped SedX with {args:?}: {error}"));
    let deadline = Instant::now() + Duration::from_secs(5);
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) if Instant::now() < deadline => std::thread::sleep(Duration::from_millis(10)),
            result => {
                let _ = child.kill();
                child.wait().unwrap();
                match result {
                    Ok(_) => panic!("capped SedX timed out with {args:?}"),
                    Err(error) => panic!("cannot wait for capped SedX with {args:?}: {error}"),
                }
            }
        }
    };
    Output {
        status,
        stdout: fs::read(stdout.path()).unwrap(),
        stderr: fs::read(stderr.path()).unwrap(),
    }
}

fn assert_memory_failure(output: &Output) {
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert_eq!(output.status.code(), Some(1), "{output:?}");
    assert!(stderr.contains(MEMORY_ERROR), "{stderr}");
    assert!(!stderr.contains("Invalid regex address"), "{stderr}");
    assert!(!stderr.contains("Regex Error"), "{stderr}");
}

#[test]
fn native_regex_memory_limit() {
    let temp = tempfile::tempdir().unwrap();
    let dir = temp.path();
    let output = capped_sedx(dir, &["-E", "s/a++++++++++++++/X/"]);
    assert_eq!(output.status.code(), Some(0), "{output:?}");
    assert_eq!(output.stdout, b"X\n");
    assert!(output.stderr.is_empty(), "{output:?}");

    let substitution = "s/a++++++++++++++++++/X/";
    let address = "/a++++++++++++++++++/d";
    for expression in [substitution, address] {
        let output = capped_sedx(dir, &["-E", expression]);
        assert_memory_failure(&output);
        assert!(output.stdout.is_empty(), "{output:?}");

        for mode in ["--streaming", "--no-streaming"] {
            fs::write(dir.join("first"), INPUT).unwrap();
            fs::write(dir.join("empty"), b"").unwrap();
            let backups = dir.join("backups");
            let backup_dir = backups.to_str().unwrap();
            for (options, files) in [
                (&[][..], &["empty"][..]),
                (&[][..], &["first", "empty"][..]),
                (&["--json"][..], &["first", "empty"][..]),
                (&["--json", "--dry-run"][..], &["first", "empty"][..]),
            ] {
                let mut args = vec!["-E", mode, "--backup-dir", backup_dir];
                args.extend_from_slice(options);
                args.push(expression);
                args.extend_from_slice(files);
                let output = capped_sedx(dir, &args);
                assert_memory_failure(&output);
                if options.contains(&"--json") {
                    let report: serde_json::Value = serde_json::from_slice(&output.stdout)
                        .unwrap_or_else(|error| panic!("{error}: {output:?}"));
                    assert_eq!(report["expression"], expression);
                    assert_eq!(report["files"], serde_json::json!([]));
                } else {
                    assert!(output.stdout.is_empty(), "{output:?}");
                }
                assert_eq!(fs::read(dir.join("first")).unwrap(), INPUT);
                assert!(fs::read(dir.join("empty")).unwrap().is_empty());
                assert!(!backups.exists() || fs::read_dir(&backups).unwrap().next().is_none());
            }
        }
    }
}
