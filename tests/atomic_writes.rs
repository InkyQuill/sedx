//! Tests for atomic write semantics: Unix mode preservation and symlink rejection.
//! Covers both the in-memory (<100MB) and streaming (≥100MB) write paths.
//!
//! Every test here exercises a Unix-only invariant (mode bits, symlinks), so
//! the whole file is gated — on Windows the test binary has no tests.

#![cfg(unix)]

mod common;

use common::{read_file, sedx_isolated, write_file};
use tempfile::TempDir;

#[cfg(unix)]
#[test]
fn editing_via_symlink_is_rejected() {
    use std::os::unix::fs::symlink;

    let home = TempDir::new().unwrap();
    let dir = home.path();
    let target = write_file(dir, "target.txt", "old\n");
    let link = dir.join("link.txt");
    symlink(&target, &link).unwrap();

    sedx_isolated(home.path())
        .args(["s/old/new/", link.to_str().unwrap()])
        .assert()
        .failure()
        .stderr(predicates::str::contains("symlink"));

    assert!(link.symlink_metadata().unwrap().file_type().is_symlink());
    assert_eq!(read_file(&target), "old\n");
}

#[cfg(unix)]
#[test]
fn in_memory_edit_preserves_unix_mode() {
    use std::os::unix::fs::PermissionsExt;

    let home = TempDir::new().unwrap();
    let dir = home.path();
    let file = write_file(dir, "in.txt", "foo\n");
    std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o755)).unwrap();

    sedx_isolated(home.path())
        .args(["s/foo/bar/", file.to_str().unwrap()])
        .assert()
        .success();

    let mode = std::fs::metadata(&file).unwrap().permissions().mode() & 0o777;
    assert_eq!(mode, 0o755, "expected mode 0o755, got {:o}", mode);
    assert_eq!(read_file(&file), "bar\n");
}

#[cfg(unix)]
#[test]
fn streaming_edit_preserves_unix_mode() {
    use std::os::unix::fs::PermissionsExt;

    let home = TempDir::new().unwrap();
    let dir = home.path();
    let file = write_file(dir, "in.txt", "foo\n");
    std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o755)).unwrap();

    sedx_isolated(home.path())
        .args(["--streaming", "s/foo/bar/", file.to_str().unwrap()])
        .assert()
        .success();

    let mode = std::fs::metadata(&file).unwrap().permissions().mode() & 0o777;
    assert_eq!(mode, 0o755, "expected mode 0o755, got {:o}", mode);
    assert_eq!(read_file(&file), "bar\n");
}

#[cfg(unix)]
#[test]
fn edit_rejects_denied_access_on_second_input_before_rewriting_either() {
    use std::fs::{self, OpenOptions, Permissions};
    use std::os::unix::fs::PermissionsExt;

    for processor in ["--streaming", "--no-streaming"] {
        for backup in [true, false] {
            for mode in [0o400, 0o200, 0o000] {
                let home = tempfile::TempDir::new().unwrap();
                let first = home.path().join("first");
                let second = home.path().join("second");
                fs::write(&first, b"foo A\n").unwrap();
                fs::write(&second, b"foo B\n").unwrap();
                fs::set_permissions(&second, Permissions::from_mode(mode)).unwrap();
                if OpenOptions::new()
                    .read(true)
                    .write(true)
                    .open(&second)
                    .is_ok()
                {
                    continue;
                }

                let mut command = sedx_isolated(home.path());
                command.args([processor, "-B", "s/foo/bar/"]);
                if !backup {
                    command.args(["--no-backup", "--force"]);
                }
                command.args([&first, &second]).assert().code(1);
                assert_eq!(fs::read(&first).unwrap(), b"foo A\n");
                assert_eq!(
                    fs::metadata(&second).unwrap().permissions().mode() & 0o777,
                    mode
                );
                fs::set_permissions(&second, Permissions::from_mode(0o600)).unwrap();
                assert_eq!(fs::read(&second).unwrap(), b"foo B\n");
                assert!(!home.path().join(".sedx/backups").exists());
            }
        }
    }
}

#[test]
fn edit_replaces_each_changed_hard_link_operand_once() {
    use std::fs;
    use std::os::unix::fs::MetadataExt;

    for processor in [None, Some("--streaming"), Some("--no-streaming")] {
        for both_operands in [false, true] {
            for jobs in [false, true] {
                let home = TempDir::new().unwrap();
                let dir = home.path();
                fs::create_dir(dir.join("sub")).unwrap();
                let input = write_file(dir, "f", "aa\nbb\n");
                let alias = dir.join("sub/alias");
                let other = dir.join("other");
                fs::hard_link(&input, &alias).unwrap();
                fs::hard_link(&input, &other).unwrap();
                let original = fs::metadata(&input).unwrap();
                let inode = |path| fs::metadata(path).unwrap().ino();

                let mut cmd = sedx_isolated(dir);
                cmd.current_dir(dir)
                    .env("LC_ALL", "C")
                    .args(processor)
                    .args(jobs.then_some("--jobs=4"))
                    .args([
                        "--no-backup",
                        "--force",
                        "--json",
                        "-B",
                        "s/a/b/",
                        "f",
                        "./f",
                    ])
                    .args(both_operands.then_some("sub/alias"));
                let result = cmd.assert().success().stderr("");
                let report: serde_json::Value =
                    serde_json::from_slice(&result.get_output().stdout).unwrap();
                let files = report["files"].as_array().unwrap();
                assert_eq!(files.len(), if both_operands { 2 } else { 1 });
                assert_eq!(files[0]["changes"][0]["line_number"], 1);

                assert_eq!(fs::read(&input).unwrap(), b"ba\nbb\n");
                assert_ne!(inode(&input), original.ino());
                let applied = fs::metadata(&input).unwrap();
                assert_eq!(applied.nlink(), 1);
                assert_eq!(applied.mode(), original.mode());
                assert_eq!(applied.uid(), original.uid());
                assert_eq!(applied.gid(), original.gid());
                assert_eq!(fs::read(&other).unwrap(), b"aa\nbb\n");
                assert_eq!(inode(&other), original.ino());
                if both_operands {
                    assert_eq!(fs::read(&alias).unwrap(), b"ba\nbb\n");
                    assert_ne!(inode(&alias), original.ino());
                    assert_ne!(inode(&alias), applied.ino());
                    assert_eq!(fs::metadata(&alias).unwrap().nlink(), 1);
                } else {
                    assert_eq!(fs::read(&alias).unwrap(), b"aa\nbb\n");
                    assert_eq!(inode(&alias), original.ino());
                }
            }
        }
    }
}

#[test]
fn no_op_and_declined_preview_keep_hard_links() {
    use std::fs;
    use std::os::unix::fs::MetadataExt;

    for processor in ["--streaming", "--no-streaming"] {
        for (contents, script, preview) in [
            ("bb\n", "s/a/b/", None),
            ("aa\nbb\n", "s/a/a/", None),
            ("", "s/a/b/", None),
            ("aa", "s/a/b/", Some("--dry-run")),
            ("aa\nbb\n", "s/a/b/", Some("--interactive")),
        ] {
            let home = TempDir::new().unwrap();
            let input = write_file(home.path(), "f", contents);
            let alias = home.path().join("alias");
            fs::hard_link(&input, &alias).unwrap();
            let original = fs::metadata(&input).unwrap().ino();
            let mut cmd = sedx_isolated(home.path());
            cmd.args([processor, "-B"])
                .args(preview)
                .arg(script)
                .arg(&input);
            if preview == Some("--interactive") {
                cmd.write_stdin("n\n");
            }
            cmd.assert().success();
            for path in [&input, &alias] {
                assert_eq!(fs::read(path).unwrap(), contents.as_bytes());
                let metadata = fs::metadata(path).unwrap();
                assert_eq!(metadata.ino(), original);
                assert_eq!(metadata.nlink(), 2);
            }
            assert!(!home.path().join(".sedx/backups").exists());
        }
    }
}

#[test]
fn direct_processors_replace_the_named_hard_link() {
    use sedx::{FileProcessor, Parser, RegexFlavor, StreamProcessor};
    use std::{fs, os::unix::fs::MetadataExt};

    for streaming in [false, true] {
        let home = TempDir::new().unwrap();
        let input = write_file(home.path(), "f", "aa");
        let alias = home.path().join("alias");
        fs::hard_link(&input, &alias).unwrap();
        let old_inode = fs::metadata(&alias).unwrap().ino();
        let commands = Parser::new(RegexFlavor::BRE).parse("s/a/b/").unwrap();
        if streaming {
            StreamProcessor::with_regex_flavor(commands, RegexFlavor::BRE)
                .process_streaming_forced(&input)
                .unwrap();
        } else {
            FileProcessor::with_regex_flavor(commands, RegexFlavor::BRE)
                .apply_to_file(&input)
                .unwrap();
        }
        assert_eq!(fs::read(&input).unwrap(), b"ba");
        assert_eq!(fs::read(&alias).unwrap(), b"aa");
        assert_ne!(fs::metadata(&input).unwrap().ino(), old_inode);
        assert_eq!(fs::metadata(&alias).unwrap().ino(), old_inode);
    }
}

#[test]
fn empty_output_replaces_only_the_named_hard_link() {
    use std::{fs, os::unix::fs::MetadataExt};

    for processor in ["--streaming", "--no-streaming"] {
        let home = TempDir::new().unwrap();
        let input = write_file(home.path(), "f", "aa\nbb\n");
        let alias = home.path().join("alias");
        fs::hard_link(&input, &alias).unwrap();
        sedx_isolated(home.path())
            .env("LC_ALL", "C")
            .args([processor, "--no-backup", "--force", "-B", "d"])
            .arg(&input)
            .assert()
            .success();
        assert_eq!(fs::read(&input).unwrap(), b"");
        assert_eq!(fs::read(&alias).unwrap(), b"aa\nbb\n");
        assert_ne!(
            fs::metadata(&input).unwrap().ino(),
            fs::metadata(&alias).unwrap().ino()
        );
    }
}

#[cfg(target_os = "linux")]
#[test]
fn failed_or_interrupted_rewrite_does_not_partially_edit_hard_links() {
    use std::fs;
    use std::io;
    use std::os::unix::{fs::MetadataExt, process::CommandExt, process::ExitStatusExt};

    for processor in ["--streaming", "--no-streaming"] {
        for interrupt in [false, true] {
            let home = TempDir::new().unwrap();
            let input = write_file(home.path(), "f", "aa\nbb\n");
            let alias = home.path().join("alias");
            fs::hard_link(&input, &alias).unwrap();
            let original = fs::metadata(&input).unwrap().ino();
            let mut cmd = std::process::Command::new(env!("CARGO_BIN_EXE_sedx"));
            cmd.env("SEDX_HOME", home.path())
                .env("LC_ALL", "C")
                .args([processor, "--no-backup", "--force", "-B"])
                .arg(format!("s/a/{}/", "b".repeat(8192)))
                .arg(&input);
            // SAFETY: the child changes only its own signal disposition and file size limit.
            unsafe {
                cmd.pre_exec(move || {
                    let disposition = if interrupt {
                        libc::SIG_DFL
                    } else {
                        libc::SIG_IGN
                    };
                    let limit = libc::rlimit {
                        rlim_cur: 4096,
                        rlim_max: 4096,
                    };
                    if libc::signal(libc::SIGXFSZ, disposition) == libc::SIG_ERR
                        || libc::setrlimit(libc::RLIMIT_FSIZE, &limit) != 0
                    {
                        return Err(io::Error::last_os_error());
                    }
                    Ok(())
                });
            }
            let output = cmd.output().unwrap();
            if interrupt {
                assert_eq!(output.status.signal(), Some(libc::SIGXFSZ), "{output:?}");
            } else {
                assert_eq!(output.status.code(), Some(1), "{output:?}");
                assert!(String::from_utf8_lossy(&output.stderr).contains("File too large"));
                assert!(fs::read_dir(home.path()).unwrap().all(|entry| {
                    !entry
                        .unwrap()
                        .file_name()
                        .to_string_lossy()
                        .starts_with(".sedx-rewrite-")
                }));
            }
            for path in [&input, &alias] {
                assert_eq!(fs::read(path).unwrap(), b"aa\nbb\n");
                let metadata = fs::metadata(path).unwrap();
                assert_eq!(metadata.ino(), original);
                assert_eq!(metadata.nlink(), 2);
            }
        }
    }
}
