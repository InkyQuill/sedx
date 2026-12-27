//! Tests for backup creation, rollback roundtrip, history listing, --no-backup.

mod common;

use common::{read_file, sedx_isolated, write_file};
use jiff::{SignedDuration, Timestamp};
use predicates::prelude::*;
use serde_json::Value;
use tempfile::TempDir;

fn backups_dir(home: &std::path::Path) -> std::path::PathBuf {
    home.join(".sedx").join("backups")
}

fn newest_backup_id(home: &std::path::Path) -> String {
    let entries = std::fs::read_dir(backups_dir(home)).expect("backups dir exists");
    entries
        .filter_map(|e| e.ok())
        .filter(|e| e.file_type().map(|t| t.is_dir()).unwrap_or(false))
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .max()
        .expect("at least one backup")
}

#[cfg(unix)]
fn assert_mode(path: &std::path::Path, expected: u32) {
    use std::os::unix::fs::PermissionsExt;

    let mode = std::fs::symlink_metadata(path)
        .unwrap()
        .permissions()
        .mode();
    assert_eq!(mode & 0o777, expected, "{}", path.display());
}

#[cfg(unix)]
#[test]
fn new_backup_objects_are_private_and_restore_preserves_target_modes() {
    use std::fs;
    use std::os::unix::{fs::PermissionsExt, process::CommandExt};
    use std::process::Command;

    for mask in [0o022, 0o000] {
        for processor in ["--streaming", "--no-streaming"] {
            for location in ["default", "flag", "config"] {
                for existing in [false, true] {
                    let temp = TempDir::new().unwrap();
                    let parent = temp.path().canonicalize().unwrap().join("parent");
                    fs::create_dir(&parent).unwrap();
                    let set_mode = |path: &std::path::Path, mode| {
                        fs::set_permissions(path, fs::Permissions::from_mode(mode)).unwrap();
                    };
                    set_mode(parent.as_path(), 0o755);
                    let home = parent.join("state/home");
                    let settings = home.join(".sedx");
                    let store = if location == "default" {
                        backups_dir(&home)
                    } else {
                        parent.join("custom/nested/backups")
                    };
                    if location == "config" || existing {
                        fs::create_dir_all(&settings).unwrap();
                        for directory in [parent.join("state"), home.clone(), settings.clone()] {
                            set_mode(&directory, 0o755);
                        }
                    }
                    let config = settings.join("config.toml");
                    if location == "config" {
                        fs::write(&config, format!("[backup]\nbackup_dir = {:?}\n", store))
                            .unwrap();
                        set_mode(&config, 0o640);
                    }
                    if existing {
                        fs::create_dir_all(&store).unwrap();
                        for ancestor in store.ancestors().take_while(|path| *path != parent) {
                            set_mode(ancestor, 0o755);
                        }
                    }
                    let first = write_file(&parent, "private", "foo A\n");
                    let second = write_file(&parent, "changed-mode", "foo B\r\n");
                    let third = write_file(&parent, "missing", "foo C");
                    set_mode(&first, 0o600);
                    set_mode(&second, 0o644);
                    set_mode(&third, 0o644);

                    let command = |args: &[&str], paths: &[&std::path::Path]| {
                        let mut cmd = Command::new(env!("CARGO_BIN_EXE_sedx"));
                        cmd.env("SEDX_HOME", &home).env("LC_ALL", "C");
                        if location == "flag" {
                            cmd.arg("--backup-dir").arg(&store);
                        }
                        cmd.args(args).args(paths);
                        // SAFETY: umask is async-signal-safe and changes only the child.
                        unsafe {
                            cmd.pre_exec(move || {
                                libc::umask(mask);
                                Ok(())
                            });
                        }
                        let output = cmd.output().unwrap();
                        assert!(output.status.success(), "{args:?}: {output:?}");
                        output
                    };
                    let edited = command(
                        &[processor, "-B", "--json", "s/foo/bar/"],
                        &[&first, &second, &third],
                    );
                    let report: Value = serde_json::from_slice(&edited.stdout).unwrap();
                    let files = report["files"].as_array().unwrap();
                    assert_eq!(files.len(), 3);
                    for file in files {
                        assert_eq!(file["is_streaming"], processor == "--streaming");
                    }
                    assert_eq!(fs::read(&first).unwrap(), b"bar A\n");
                    assert_eq!(fs::read(&second).unwrap(), b"bar B\r\n");
                    assert_eq!(fs::read(&third).unwrap(), b"bar C");
                    assert_mode(&parent, 0o755);
                    for directory in [parent.join("state"), home.clone(), settings] {
                        assert_mode(
                            &directory,
                            if existing || location == "config" {
                                0o755
                            } else {
                                0o700
                            },
                        );
                    }
                    assert_mode(&config, if location == "config" { 0o640 } else { 0o600 });
                    for directory in
                        store
                            .ancestors()
                            .take(if location == "default" { 1 } else { 3 })
                    {
                        assert_mode(directory, if existing { 0o755 } else { 0o700 });
                    }
                    assert_mode(&store.join(".lock"), 0o600);
                    let mut archives = fs::read_dir(&store)
                        .unwrap()
                        .map(Result::unwrap)
                        .filter(|entry| entry.file_name() != ".lock");
                    let archive = archives.next().unwrap();
                    assert!(archives.next().is_none());
                    let id = archive.file_name().into_string().unwrap();
                    let listed = command(&["backup", "list"], &[]);
                    assert!(String::from_utf8_lossy(&listed.stdout).contains(&id));
                    assert_mode(&archive.path(), 0o700);
                    assert_mode(&archive.path().join("operation.json"), 0o600);
                    let payloads = archive.path().join("payloads");
                    assert_mode(&payloads, 0o700);
                    for index in 0..3 {
                        assert_mode(&payloads.join(format!("file-{index}.zst")), 0o600);
                    }

                    set_mode(&second, 0o640);
                    fs::remove_file(&third).unwrap();
                    if existing {
                        command(&["rollback"], &[]);
                    } else {
                        command(&["backup", "restore", &id], &[]);
                    }
                    assert_eq!(fs::read(&first).unwrap(), b"foo A\n");
                    assert_eq!(fs::read(&second).unwrap(), b"foo B\r\n");
                    assert_eq!(fs::read(&third).unwrap(), b"foo C");
                    assert_mode(&first, 0o600);
                    assert_mode(&second, 0o640);
                    assert_mode(&third, 0o600);
                }
            }
        }
    }
}

// The longer ID sorts first so a first-prefix match would select it over
// the shorter exact ID. Fixed legacy IDs also avoid a calendar boundary.
const LONG_BACKUP_ID: &str = "202612-abcd";
const SHORT_BACKUP_ID: &str = "202612-a";

fn backup_selection_fixture() -> TempDir {
    let home = TempDir::new().unwrap();
    let input = write_file(home.path(), "input.txt", "edited\n");
    for (id, timestamp) in [
        (LONG_BACKUP_ID, "2026-12-17T12:00:00Z"),
        (SHORT_BACKUP_ID, "2026-12-17T13:00:00Z"),
    ] {
        let archive = backups_dir(home.path()).join(id);
        std::fs::create_dir_all(&archive).unwrap();
        let payload = write_file(&archive, "input.txt", id);
        let metadata = serde_json::json!({
            "id": id,
            "timestamp": timestamp,
            "expression": "",
            "files": [{"original_path": input, "backup_path": payload}],
        });
        write_file(&archive, "operation.json", &metadata.to_string());
    }
    home
}

fn backup_selection_state(home: &std::path::Path) -> Vec<Vec<u8>> {
    [LONG_BACKUP_ID, SHORT_BACKUP_ID]
        .into_iter()
        .flat_map(|id| {
            let archive = backups_dir(home).join(id);
            ["operation.json", "input.txt"].map(|name| std::fs::read(archive.join(name)).unwrap())
        })
        .chain([std::fs::read(home.join("input.txt")).unwrap()])
        .collect()
}

#[test]
fn backup_show_and_remove_reject_unresolved_ids() {
    let home = backup_selection_fixture();
    let before = backup_selection_state(home.path());
    for (id, diagnostic) in [
        ("202612", "Ambiguous backup ID prefix \"202612\""),
        ("missing", "Backup not found: \"missing\""),
        ("", "Backup ID cannot be empty"),
    ] {
        for action in [
            &["show"][..],
            &["remove"],
            &["remove", "--force"],
            &["remove", "-f"],
        ] {
            let result = sedx_isolated(home.path())
                .arg("backup")
                .args(action)
                .arg(id)
                .write_stdin("y\n")
                .assert()
                .failure()
                .stdout("")
                .stderr(predicate::str::contains(diagnostic));
            if id == "202612" {
                result.stderr(predicate::str::contains("sedx backup list"));
            }
            assert_eq!(backup_selection_state(home.path()), before);
            sedx_isolated(home.path())
                .args(["backup", "list"])
                .assert()
                .success()
                .stdout(format!("{LONG_BACKUP_ID}\n{SHORT_BACKUP_ID}\n"));
        }
    }
}

#[test]
fn backup_show_and_remove_select_unique_prefix_or_exact_id() {
    for (id, selected, remaining) in [
        ("202612-ab", LONG_BACKUP_ID, SHORT_BACKUP_ID),
        (LONG_BACKUP_ID, LONG_BACKUP_ID, SHORT_BACKUP_ID),
        (SHORT_BACKUP_ID, SHORT_BACKUP_ID, LONG_BACKUP_ID),
    ] {
        for force in [false, true] {
            let home = backup_selection_fixture();
            sedx_isolated(home.path())
                .args(["backup", "show", id])
                .assert()
                .success()
                .stdout(predicate::str::contains(format!("id: \"{selected}\"")));

            let prompt = format!("Remove backup {selected}? [y/N] ");
            let mut remove = sedx_isolated(home.path());
            remove.args(["backup", "remove", id]);
            if force {
                remove
                    .arg("--force")
                    .assert()
                    .success()
                    .stdout("Backup removed.\n");
            } else {
                remove
                    .write_stdin("y\n")
                    .assert()
                    .success()
                    .stdout(format!("{prompt}Backup removed.\n"));
            }
            assert!(!backups_dir(home.path()).join(selected).exists());
            sedx_isolated(home.path())
                .args(["backup", "list"])
                .assert()
                .success()
                .stdout(format!("{remaining}\n"));
            assert_eq!(read_file(&home.path().join("input.txt")), "edited\n");
        }
    }
}

#[test]
fn backup_remove_preserves_archives_when_confirmation_is_declined() {
    let home = backup_selection_fixture();
    let before = backup_selection_state(home.path());
    for id in ["202612-ab", SHORT_BACKUP_ID] {
        let selected = if id == SHORT_BACKUP_ID {
            SHORT_BACKUP_ID
        } else {
            LONG_BACKUP_ID
        };
        for answer in ["n\n", "\n", ""] {
            sedx_isolated(home.path())
                .args(["backup", "remove", id])
                .write_stdin(answer)
                .assert()
                .success()
                .stdout(format!("Remove backup {selected}? [y/N] "));
            assert_eq!(backup_selection_state(home.path()), before);
        }
    }
}

#[test]
fn restore_and_rollback_require_exact_backup_ids() {
    for action in [&["backup", "restore"][..], &["rollback"]] {
        let home = TempDir::new().unwrap();
        let input = write_file(home.path(), "input.txt", "before\n");
        sedx_isolated(home.path())
            .args(["-B", "s/before/after/"])
            .arg(&input)
            .assert()
            .success();
        let id = newest_backup_id(home.path());
        sedx_isolated(home.path())
            .args(action)
            .arg(&id[..6])
            .assert()
            .failure();
        assert_eq!(read_file(&input), "after\n");
        assert!(backups_dir(home.path()).join(&id).exists());
        sedx_isolated(home.path())
            .args(action)
            .arg(&id)
            .assert()
            .success();
        assert_eq!(read_file(&input), "before\n");
        assert!(!backups_dir(home.path()).join(id).exists());
    }
}

#[test]
fn edit_creates_backup_with_metadata() {
    let home = TempDir::new().unwrap();
    let file = write_file(home.path(), "in.txt", "foo\n");

    sedx_isolated(home.path())
        .args(["s/foo/bar/", file.to_str().unwrap()])
        .assert()
        .success();

    let id = newest_backup_id(home.path());
    let metadata_path = backups_dir(home.path()).join(&id).join("operation.json");
    let metadata = read_file(&metadata_path);

    assert!(
        metadata.contains("\"expression\""),
        "metadata: {}",
        metadata
    );
    assert!(metadata.contains("s/foo/bar/"), "metadata: {}", metadata);
    assert!(metadata.contains(&id), "metadata: {}", metadata);
}

#[test]
fn rollback_restores_exact_original_bytes() {
    let home = TempDir::new().unwrap();
    let file = write_file(home.path(), "in.txt", "foo bar baz\n");
    let original = read_file(&file);

    sedx_isolated(home.path())
        .args(["s/foo/X/", file.to_str().unwrap()])
        .assert()
        .success();

    assert_ne!(read_file(&file), original); // confirm edit happened
    let id = newest_backup_id(home.path());

    sedx_isolated(home.path())
        .args(["rollback", &id])
        .assert()
        .success();

    assert_eq!(read_file(&file), original);
}

#[test]
fn script_outputs_protect_inputs_during_preview_and_backup() {
    let original = "1\n2\n3\n";
    let later_text = "4\n5\n";
    let edited = "X\n2\n3\n";
    for mode in ["--streaming", "--no-streaming"] {
        for dialect in ["-B", "-E"] {
            for destination in ["input", "./input", "later", "alias"] {
                for (selection, write) in [("6", "w"), ("6,7", "W")] {
                    let home = TempDir::new().unwrap();
                    let dir = home.path();
                    let input = write_file(dir, "input", original);
                    let later = write_file(dir, "later", later_text);
                    let alias = dir.join("alias");
                    std::fs::hard_link(&input, &alias).unwrap();
                    let unused = format!("{selection}{write} {destination}");
                    let selected = format!("1{{{write} {destination}\n}}");
                    let command = |script: &str| {
                        let mut cmd = sedx_isolated(dir);
                        cmd.current_dir(dir)
                            .args([mode, dialect, "--json", "-e", script]);
                        cmd
                    };
                    let mut files = vec!["input"];
                    if destination == "later" {
                        files.push("later");
                    }
                    let pristine = || {
                        assert_eq!(read_file(&input), original);
                        assert_eq!(read_file(&alias), original);
                        assert_eq!(read_file(&later), later_text);
                    };
                    command(&selected)
                        .arg("--dry-run")
                        .args(&files)
                        .assert()
                        .success();
                    pristine();
                    command(&selected)
                        .args(["-e", "s/1/X/"])
                        .args(&files)
                        .assert()
                        .failure()
                        .stderr(predicate::str::contains(
                            "Script output refers to an input file",
                        ));
                    pristine();

                    let unchanged = command(&unused).args(&files).assert().success();
                    let report: Value =
                        serde_json::from_slice(&unchanged.get_output().stdout).unwrap();
                    for file in report["files"].as_array().unwrap() {
                        assert_eq!(file["changes"], serde_json::json!([]));
                        assert_eq!(file["is_streaming"], false);
                    }
                    pristine();
                    command(&unused)
                        .args(["--interactive", "-e", "s/1/X/"])
                        .args(&files)
                        .write_stdin("n\n")
                        .assert()
                        .success()
                        .stderr(predicate::str::contains("Operation cancelled"));
                    pristine();
                    assert!(!backups_dir(dir).exists());

                    let applied = command(&unused)
                        .args(["--interactive", "-e", "s/1/X/"])
                        .args(&files)
                        .write_stdin("y\n")
                        .assert()
                        .success();
                    let report: Value =
                        serde_json::from_slice(&applied.get_output().stdout).unwrap();
                    assert_eq!(report["files"][0]["changes"][0]["line_number"], 1);
                    assert_eq!(read_file(&input), edited);
                    assert_eq!(read_file(&alias), original);
                    assert_eq!(read_file(&later), later_text);
                    sedx_isolated(dir)
                        .args(["rollback", &newest_backup_id(dir)])
                        .assert()
                        .success();
                    assert_eq!(read_file(&input), original);
                    assert_eq!(read_file(&later), later_text);
                }
            }
        }
    }
}

#[test]
fn script_outputs_do_not_create_missing_positional_inputs() {
    let original = "1\n2\n3\n";
    for mode in ["--streaming", "--no-streaming"] {
        for dialect in ["-B", "-E"] {
            for write in ["w", "W"] {
                let home = TempDir::new().unwrap();
                let dir = home.path();
                let input = write_file(dir, "input", original);
                let later = dir.join("later");
                std::fs::create_dir(dir.join("sub")).unwrap();
                for destination in ["later", "./later", "sub/../later", later.to_str().unwrap()] {
                    let command = |address: &str| {
                        let script = format!("{address}{write} {destination}");
                        let mut cmd = sedx_isolated(dir);
                        cmd.current_dir(dir)
                            .args([mode, dialect, "--json", "-e", &script, "-e", "s/1/X/"]);
                        cmd
                    };
                    let pristine = || {
                        assert_eq!(read_file(&input), original);
                        assert!(!later.exists(), "{destination}");
                        assert!(!backups_dir(dir).exists());
                    };
                    let selected = command("1")
                        .args(["--interactive", "input", "later"])
                        .write_stdin("n\n")
                        .assert()
                        .failure()
                        .stderr(predicate::str::contains(
                            "Script output refers to an input file",
                        ));
                    let report: Value =
                        serde_json::from_slice(&selected.get_output().stdout).unwrap();
                    assert_eq!(report["files"], serde_json::json!([]));
                    pristine();

                    let cancelled = command("4,5")
                        .args(["--interactive", "input", "later"])
                        .write_stdin("n\n")
                        .assert()
                        .code(2)
                        .stderr(predicate::str::contains("File not found: 'later'"))
                        .stderr(predicate::str::contains("Operation cancelled"));
                    let report: Value =
                        serde_json::from_slice(&cancelled.get_output().stdout).unwrap();
                    assert_eq!(report["files"].as_array().unwrap().len(), 1);
                    assert_eq!(report["files"][0]["changes"][0]["line_number"], 1);
                    pristine();

                    command("1")
                        .args(["--dry-run", "input", "later"])
                        .assert()
                        .code(2)
                        .stderr(predicate::str::contains("File not found: 'later'"));
                    pristine();
                }
            }
        }
    }
}

#[test]
fn rollback_ignores_abandoned_staging_directory() {
    let home = TempDir::new().unwrap();
    let file = write_file(home.path(), "a", "foo\r\n");
    sedx_isolated(home.path())
        .arg("s/foo/bar/")
        .arg(&file)
        .assert()
        .success();

    let staging = backups_dir(home.path()).join(".backup-abandoned");
    std::fs::create_dir(&staging).unwrap();
    std::fs::write(staging.join("operation.json"), b"{").unwrap();

    sedx_isolated(home.path())
        .arg("rollback")
        .assert()
        .success();
    assert_eq!(std::fs::read(file).unwrap(), b"foo\r\n");
}

#[cfg(unix)]
#[test]
fn failed_or_interrupted_backup_leaves_previous_operation_available() {
    use std::fs;
    use std::io;
    use std::os::unix::process::{CommandExt, ExitStatusExt};
    use std::process::Command;

    for interrupt in [false, true] {
        // Keep the absolute paths short enough for the compressed payload to fit
        // below the limit, so the failure occurs during the metadata write.
        let home = tempfile::Builder::new()
            .prefix("sx-")
            .tempdir_in("/tmp")
            .unwrap();
        let first = write_file(home.path(), "a", "foo\r\n");
        let second = write_file(home.path(), "b", "foo\n");
        sedx_isolated(home.path())
            .arg("s/foo/bar/")
            .arg(&first)
            .assert()
            .success();
        let id = newest_backup_id(home.path());

        let mut edit = Command::new(env!("CARGO_BIN_EXE_sedx"));
        edit.env("SEDX_HOME", home.path())
            .arg("s/foo/bar/")
            .arg(&second);
        // SAFETY: The child hook only invokes async-signal-safe operations.
        unsafe {
            edit.pre_exec(move || {
                libc::umask(0o000);
                let disposition = if interrupt {
                    libc::SIG_DFL
                } else {
                    libc::SIG_IGN
                };
                let limit = libc::rlimit {
                    rlim_cur: 200,
                    rlim_max: 200,
                };
                if libc::signal(libc::SIGXFSZ, disposition) == libc::SIG_ERR
                    || libc::setrlimit(libc::RLIMIT_FSIZE, &limit) != 0
                {
                    return Err(io::Error::last_os_error());
                }
                Ok(())
            });
        }
        let output = edit.output().unwrap();
        if interrupt {
            assert_eq!(output.status.signal(), Some(libc::SIGXFSZ));
        } else {
            assert_eq!(output.status.code(), Some(1));
            assert!(
                String::from_utf8_lossy(&output.stderr).contains("Failed to serialize metadata"),
                "{output:?}"
            );
        }
        let entries: Vec<_> = fs::read_dir(backups_dir(home.path()))
            .unwrap()
            .map(|entry| entry.unwrap().file_name().into_string().unwrap())
            .filter(|name| name != ".lock")
            .collect();
        if interrupt {
            assert_eq!(entries.len(), 2);
            let staging = entries
                .iter()
                .find(|name| name.starts_with(".backup-"))
                .unwrap();
            let staging = backups_dir(home.path()).join(staging);
            assert_mode(&staging, 0o700);
            assert_mode(&staging.join("payloads"), 0o700);
            assert_mode(&staging.join("payloads/file-0.zst"), 0o600);
            let metadata = fs::read_dir(&staging)
                .unwrap()
                .map(Result::unwrap)
                .find(|entry| entry.file_type().unwrap().is_file())
                .unwrap();
            assert_mode(&metadata.path(), 0o600);
            assert!(entries.contains(&id));
        } else {
            assert_eq!(entries.as_slice(), std::slice::from_ref(&id));
        }
        sedx_isolated(home.path())
            .args(["backup", "list"])
            .assert()
            .success()
            .stdout(predicate::str::contains(&id));
        assert_eq!(fs::read(&first).unwrap(), b"bar\r\n");
        sedx_isolated(home.path())
            .arg("rollback")
            .assert()
            .success();
        assert_eq!(fs::read(first).unwrap(), b"foo\r\n");
        assert_eq!(fs::read(second).unwrap(), b"foo\n");
    }
}

#[test]
fn history_lists_recent_backups() {
    let home = TempDir::new().unwrap();
    let file = write_file(home.path(), "in.txt", "aaa\n");

    sedx_isolated(home.path())
        .args(["s/a/A/", file.to_str().unwrap()])
        .assert()
        .success();

    sedx_isolated(home.path())
        .args(["history"])
        .assert()
        .success()
        .stdout(predicate::str::contains("Operation History"))
        .stdout(predicate::str::contains("s/a/A/"));
}

#[test]
fn no_backup_flag_skips_backup_creation() {
    let home = TempDir::new().unwrap();
    let file = write_file(home.path(), "in.txt", "foo\n");

    sedx_isolated(home.path())
        .args([
            "--no-backup",
            "--force",
            "s/foo/bar/",
            file.to_str().unwrap(),
        ])
        .assert()
        .success();

    // File was modified.
    assert_eq!(read_file(&file), "bar\n");
    // No ~/.sedx/backups/ directory created.
    assert!(
        !backups_dir(home.path()).exists()
            || backups_dir(home.path())
                .read_dir()
                .map(|mut r| r.next().is_none())
                .unwrap_or(true),
        "backup directory should be empty or absent"
    );
}

#[test]
fn rollback_help_uses_subcommand_and_backup_id() {
    let home = TempDir::new().unwrap();

    sedx_isolated(home.path())
        .arg("--help")
        .assert()
        .success()
        .stdout(predicate::str::contains("sedx rollback"))
        .stdout(predicate::str::contains("sedx --rollback").not());

    sedx_isolated(home.path())
        .args(["rollback", "--help"])
        .assert()
        .success()
        .stdout(predicate::str::contains("sedx rollback ID"))
        .stdout(predicate::str::contains("sedx backup list"))
        .stdout(predicate::str::contains("sedx rollback ~/.sedx/backups").not());
}

#[test]
fn backup_prune_help_explains_unprompted_deletion_and_force_compatibility() {
    common::sedx()
        .args(["backup", "prune", "--help"])
        .assert()
        .success()
        .stdout(predicate::str::contains("immediately without confirmation"))
        .stdout(predicate::str::contains(
            "Accepted for compatibility; has no effect",
        ))
        .stdout(predicate::str::contains(
            "Same as --keep=5 (--force has no effect)",
        ))
        .stdout(predicate::str::contains("Skip confirmation").not());
}

#[test]
fn backup_prune_keeps_newest_backup_with_or_without_force() {
    for force in [None, Some("--force"), Some("-f")] {
        let home = TempDir::new().unwrap();
        let file = write_file(home.path(), "in.txt", "foo\n");
        let file_arg = file.to_str().unwrap();

        sedx_isolated(home.path())
            .args(["s/foo/bar/", file_arg])
            .assert()
            .success();
        let old_id = newest_backup_id(home.path());

        sedx_isolated(home.path())
            .args(["s/bar/baz/", file_arg])
            .assert()
            .success();
        let backups = backups_dir(home.path());
        let recent_backup = backups
            .read_dir()
            .unwrap()
            .map(|entry| entry.unwrap())
            .find(|entry| entry.path().is_dir() && entry.file_name() != old_id.as_str())
            .unwrap()
            .path();

        sedx_isolated(home.path())
            .args(["backup", "prune", "--keep=1"])
            .args(force)
            .write_stdin("n\n")
            .assert()
            .success()
            .stdout("Pruned 1 backups.\n")
            .stderr("");

        assert!(!backups.join(old_id).exists());
        assert!(recent_backup.is_dir());
        assert_eq!(read_file(&file), "baz\n");
    }
}

fn age_backup(home: &std::path::Path, id: &str) {
    let metadata_path = backups_dir(home).join(id).join("operation.json");
    let mut metadata: Value = serde_json::from_str(&read_file(&metadata_path)).unwrap();
    metadata["timestamp"] =
        Value::String((Timestamp::now() - SignedDuration::from_hours(30 * 24)).to_string());
    std::fs::write(
        metadata_path,
        serde_json::to_string_pretty(&metadata).unwrap(),
    )
    .unwrap();
}

#[test]
fn backup_prune_keep_days_removes_old_backups() {
    let home = TempDir::new().unwrap();
    let file = write_file(home.path(), "in.txt", "aaa\n");

    sedx_isolated(home.path())
        .args(["s/a/A/", file.to_str().unwrap()])
        .assert()
        .success();
    let old_id = newest_backup_id(home.path());

    sedx_isolated(home.path())
        .args(["s/A/B/", file.to_str().unwrap()])
        .assert()
        .success();
    let recent_id = newest_backup_id(home.path());

    age_backup(home.path(), &old_id);

    sedx_isolated(home.path())
        .args(["backup", "prune", "--keep-days=7", "--force"])
        .assert()
        .success()
        .stdout(predicate::str::contains("Pruned 1 backups."));

    assert!(!backups_dir(home.path()).join(old_id).exists());
    assert!(backups_dir(home.path()).join(recent_id).exists());
}

#[test]
fn backup_prune_keep_days_preserves_legacy_backup_for_large_retention() {
    let home = TempDir::new().unwrap();
    let metadata = include_str!("fixtures/backup-v1.2.0/operation.json");
    let legacy: Value = serde_json::from_str(metadata).unwrap();
    let legacy_dir = backups_dir(home.path()).join(legacy["id"].as_str().unwrap());
    std::fs::create_dir_all(&legacy_dir).unwrap();
    let metadata_path = legacy_dir.join("operation.json");
    std::fs::write(&metadata_path, metadata).unwrap();

    sedx_isolated(home.path())
        .args(["backup", "prune", "--keep-days", "5000000"])
        .assert()
        .success()
        .stdout(predicate::str::contains("Pruned 0 backups."));

    assert_eq!(read_file(&metadata_path), metadata);
}

#[test]
fn backup_prune_keep_days_preserves_legacy_backup_with_missing_seconds() {
    let home = TempDir::new().unwrap();
    let mut legacy: Value =
        serde_json::from_str(include_str!("fixtures/backup-v1.2.0/operation.json")).unwrap();
    let legacy_dir = backups_dir(home.path()).join(legacy["id"].as_str().unwrap());
    std::fs::create_dir_all(&legacy_dir).unwrap();
    let metadata_path = legacy_dir.join("operation.json");
    let payload_path = legacy_dir.join("input.txt.gz");
    let payload = include_bytes!("fixtures/backup-v1.2.0/input.txt.gz");
    legacy["timestamp"] = Value::from("2020-01-01T00:00Z");
    let metadata = legacy.to_string();
    std::fs::write(&metadata_path, &metadata).unwrap();
    std::fs::write(&payload_path, payload).unwrap();

    sedx_isolated(home.path())
        .args(["backup", "prune", "--keep-days", "7", "--force"])
        .assert()
        .success()
        .stdout("Pruned 0 backups.\n");

    assert_eq!(read_file(&metadata_path), metadata);
    assert_eq!(std::fs::read(&payload_path).unwrap(), payload);
}

#[test]
fn legacy_backups_with_edited_timestamps_sort_and_restore() {
    let home = TempDir::new().unwrap();
    let file = write_file(home.path(), "input.txt", "legacy bar\n");
    let fixture = include_str!("fixtures/backup-v1.2.0/operation.json");
    let archive = include_bytes!("fixtures/backup-v1.2.0/input.txt.gz");

    for (id, timestamp) in [
        ("5-utc", "2020-01-01T00:00:00 UTC"),
        ("4-earlier", "2020-01-01T00:00:00.123456788Z"),
        ("2-fraction", "2020-01-01T00:00:00.1234567890Z"),
        ("3-same", "2020-01-01T00:00:00.123456789Z"),
        ("6-truncated", "2020-01-01T00:00:00.1234567899Z"),
        ("1-later", "2020-01-01T00:00:00.123456790Z"),
    ] {
        let dir = backups_dir(home.path()).join(id);
        std::fs::create_dir_all(&dir).unwrap();
        let payload = dir.join("input.txt.gz");
        std::fs::write(&payload, archive).unwrap();
        let mut metadata: Value = serde_json::from_str(fixture).unwrap();
        metadata["id"] = Value::from(id);
        metadata["timestamp"] = Value::from(timestamp);
        metadata["files"][0]["original_path"] =
            serde_json::to_value(file.canonicalize().unwrap()).unwrap();
        metadata["files"][0]["backup_path"] = serde_json::to_value(&payload).unwrap();
        std::fs::write(dir.join("operation.json"), metadata.to_string()).unwrap();
    }

    sedx_isolated(home.path())
        .args(["backup", "list"])
        .assert()
        .success()
        .stdout("5-utc\n4-earlier\n2-fraction\n3-same\n6-truncated\n1-later\n");

    for (id, canonical) in [
        ("5-utc", "2020-01-01T00:00:00Z"),
        ("2-fraction", "2020-01-01T00:00:00.123456789Z"),
    ] {
        sedx_isolated(home.path())
            .args(["backup", "show", id])
            .assert()
            .success()
            .stdout(predicate::str::contains(canonical));
        std::fs::write(&file, b"legacy bar\n").unwrap();
        sedx_isolated(home.path())
            .args(["backup", "restore", id, "--allow-legacy"])
            .assert()
            .success();
        assert_eq!(std::fs::read(&file).unwrap(), b"legacy foo\n");
    }
}

#[test]
fn legacy_backup_works_alongside_new_backup() {
    let home = TempDir::new().unwrap();
    // Cover the entire timestamp range so age pruning cannot remove test data.
    retention_config(home.path(), &format!("keep_days = {}", u32::MAX));
    let file = write_file(home.path(), "input.txt", "legacy bar\n");
    let legacy_json = include_str!("fixtures/backup-v1.2.0/operation.json");
    let mut legacy: Value = serde_json::from_str(legacy_json).unwrap();
    let legacy_id = legacy["id"].as_str().unwrap().to_owned();
    let legacy_time: Timestamp = legacy["timestamp"].as_str().unwrap().parse().unwrap();
    let legacy_dir = backups_dir(home.path()).join(&legacy_id);
    std::fs::create_dir_all(&legacy_dir).unwrap();
    let payload = legacy_dir.join("input.txt.gz");
    std::fs::write(
        &payload,
        include_bytes!("fixtures/backup-v1.2.0/input.txt.gz"),
    )
    .unwrap();
    legacy["files"][0]["original_path"] =
        serde_json::to_value(file.canonicalize().unwrap()).unwrap();
    legacy["files"][0]["backup_path"] = serde_json::to_value(&payload).unwrap();
    let legacy_path = legacy_dir.join("operation.json");
    std::fs::write(&legacy_path, legacy.to_string()).unwrap();

    let new_backup_dir = || {
        std::fs::read_dir(backups_dir(home.path()))
            .unwrap()
            .map(|entry| entry.unwrap().path())
            .find(|path| *path != legacy_dir && path.is_dir())
            .unwrap()
    };

    sedx_isolated(home.path())
        .args(["s/bar/baz/", file.to_str().unwrap()])
        .assert()
        .success();
    let new_dir = new_backup_dir();
    let new_id = new_dir.file_name().unwrap().to_str().unwrap();
    let new_path = new_dir.join("operation.json");
    let mut new: Value = serde_json::from_str(&read_file(&new_path)).unwrap();
    let timestamp = new["timestamp"].as_str().unwrap();
    assert!(timestamp.ends_with('Z'));
    assert_eq!(
        timestamp.parse::<Timestamp>().unwrap().to_string(),
        timestamp
    );

    // Exercise ordering inside a single second independently of the system clock.
    let later_time = legacy_time + SignedDuration::from_nanos(1);
    new["timestamp"] = serde_json::to_value(later_time).unwrap();
    std::fs::write(new_path, new.to_string()).unwrap();

    sedx_isolated(home.path())
        .args(["backup", "list"])
        .assert()
        .success()
        .stdout(format!("{legacy_id}\n{new_id}\n"));
    sedx_isolated(home.path())
        .args(["backup", "show", &legacy_id])
        .assert()
        .success()
        .stdout(predicate::str::contains(
            legacy["timestamp"].as_str().unwrap(),
        ));
    sedx_isolated(home.path())
        .arg("history")
        .assert()
        .success()
        .stdout(predicate::str::contains(format!(
            "ID: {legacy_id}\n  Time: {}",
            legacy_time.strftime("%Y-%m-%d %H:%M:%S")
        )))
        .stdout(predicate::str::contains(new_id));
    sedx_isolated(home.path())
        .arg("status")
        .assert()
        .success()
        .stdout(predicate::str::contains(format!("Last backup: {new_id} (")));

    sedx_isolated(home.path())
        .arg("rollback")
        .assert()
        .success();
    assert_eq!(std::fs::read(&file).unwrap(), b"legacy bar\n");
    assert!(!new_dir.exists());
    sedx_isolated(home.path())
        .args(["--streaming", "-B", "s/bar/baz/"])
        .arg(&file)
        .assert()
        .success();

    // Make the legacy backup the latest for the implicit rollback check.
    let new_path = new_backup_dir().join("operation.json");
    let mut new: Value = serde_json::from_str(&read_file(&new_path)).unwrap();
    new["timestamp"] = serde_json::to_value(legacy_time).unwrap();
    std::fs::write(new_path, new.to_string()).unwrap();
    legacy["timestamp"] = serde_json::to_value(later_time).unwrap();
    std::fs::write(legacy_path, legacy.to_string()).unwrap();

    let lock = backups_dir(home.path()).join(".lock");
    std::fs::remove_file(&lock).unwrap();
    for args in [
        vec!["rollback"],
        vec!["rollback", &legacy_id],
        vec!["backup", "restore", &legacy_id],
    ] {
        sedx_isolated(home.path())
            .args(args)
            .assert()
            .code(1)
            .stderr(predicate::str::contains("has no destination binding"));
        assert_eq!(std::fs::read(&file).unwrap(), b"legacy baz\n");
        assert!(legacy_dir.exists());
        assert!(!lock.exists());
    }
    let legacy_prefix = &legacy_id[..legacy_id.len() - 1];
    sedx_isolated(home.path())
        .args(["backup", "show", legacy_prefix])
        .assert()
        .success()
        .stdout(predicate::str::contains(&legacy_id));
    for action in [&["backup", "restore"][..], &["rollback"]] {
        sedx_isolated(home.path())
            .args(action)
            .args([legacy_prefix, "--allow-legacy"])
            .assert()
            .code(1);
        assert_eq!(std::fs::read(&file).unwrap(), b"legacy baz\n");
        assert!(legacy_dir.exists());
        assert!(!lock.exists());
    }
    sedx_isolated(home.path())
        .args(["backup", "restore", &legacy_id, "--allow-legacy"])
        .assert()
        .success();
    assert_eq!(std::fs::read(&file).unwrap(), b"legacy foo\n");
}

#[test]
fn same_basename_backups_restore_exact_bytes_from_a_different_directory() {
    for relative in [false, true] {
        let home = TempDir::new().unwrap();
        let root = home.path().canonicalize().unwrap();
        let originals = [b"one foo\r\n\r\n".as_slice(), b"two foo".as_slice()];
        let paths = [root.join("a/t"), root.join("b/t")];
        for (path, original) in paths.iter().zip(originals) {
            std::fs::create_dir(path.parent().unwrap()).unwrap();
            std::fs::write(path, original).unwrap();
        }
        let mut edit = sedx_isolated(&root);
        edit.current_dir(&root).arg("s/foo/bar/");
        if relative {
            edit.args(["a/t", "b/t"]);
        } else {
            edit.args(&paths);
        }
        edit.assert().success();

        let id = newest_backup_id(&root);
        let archive = backups_dir(&root).join(&id);
        let metadata: Value =
            serde_json::from_slice(&std::fs::read(archive.join("operation.json")).unwrap())
                .unwrap();
        let entries = metadata["files"].as_array().unwrap();
        assert_eq!(entries.len(), 2);
        let first = entries[0]["backup_path"].as_str().unwrap();
        let second = entries[1]["backup_path"].as_str().unwrap();
        assert_ne!(first, second);
        assert!(archive.join(first).is_file() && archive.join(second).is_file());

        // Recreate a removed destination from the same archive.
        std::fs::remove_file(&paths[1]).unwrap();
        sedx_isolated(&root)
            .current_dir(root.join("a"))
            .args(["rollback", &id])
            .assert()
            .success();
        for (path, original) in paths.iter().zip(originals) {
            assert_eq!(std::fs::read(path).unwrap(), original);
        }
        assert!(!archive.exists());
    }
}

#[test]
fn restores_a_real_pre_port_main_archive() {
    restore_pre_port_main_archive(false);
}

#[test]
fn restores_a_pre_port_main_archive_with_repeated_input() {
    restore_pre_port_main_archive(true);
}

fn restore_pre_port_main_archive(repeated_input: bool) {
    let home = TempDir::new().unwrap();
    let root = home.path().canonicalize().unwrap();
    let mut metadata: Value =
        serde_json::from_str(include_str!("fixtures/backup-pre-port/operation.json")).unwrap();
    let id = metadata["id"].as_str().unwrap().to_owned();
    let archive = backups_dir(&root).join(&id);
    std::fs::create_dir_all(&archive).unwrap();

    let fixtures: [(&str, &[u8], &[u8]); 2] = [
        (
            "alpha.txt",
            include_bytes!("fixtures/backup-pre-port/alpha.txt.gz"),
            b"one foo\r\n",
        ),
        (
            "beta.txt",
            include_bytes!("fixtures/backup-pre-port/beta.txt.gz"),
            b"two foo",
        ),
    ];
    for (entry, (name, gzip, _)) in metadata["files"]
        .as_array_mut()
        .unwrap()
        .iter_mut()
        .zip(fixtures)
    {
        let destination = write_file(&root, name, "changed");
        let source = archive.join(format!("{name}.gz"));
        std::fs::write(&source, gzip).unwrap();
        entry["original_path"] = serde_json::to_value(destination).unwrap();
        entry["backup_path"] = serde_json::to_value(source).unwrap();
    }
    if repeated_input {
        // Pre-port main recorded identical entries for a file passed as t and ./t.
        let files = metadata["files"].as_array_mut().unwrap();
        files.insert(1, files[0].clone());
    }
    std::fs::write(
        archive.join("operation.json"),
        serde_json::to_vec(&metadata).unwrap(),
    )
    .unwrap();
    sedx_isolated(&root)
        .args(["backup", "restore", &id, "--allow-legacy"])
        .assert()
        .success();
    for (name, _, original) in fixtures {
        assert_eq!(std::fs::read(root.join(name)).unwrap(), original);
    }
    assert!(!archive.exists());
}

fn retention_config(home: &std::path::Path, policy: &str) {
    std::fs::create_dir_all(home.join(".sedx")).unwrap();
    std::fs::write(
        home.join(".sedx/config.toml"),
        format!("[backup]\n{policy}\n"),
    )
    .unwrap();
}

#[test]
fn automatic_retention_counts_the_new_batch_and_keeps_it_recoverable() {
    for processor in ["--streaming", "--no-streaming"] {
        let home = TempDir::new().unwrap();
        retention_config(home.path(), "keep_operations = 1");
        let first = write_file(home.path(), "first", "a\r\n");
        let second = write_file(home.path(), "second", "a");
        sedx_isolated(home.path())
            .args(["-B", processor, "s/a/b/"])
            .arg(&first)
            .assert()
            .success();
        let old = newest_backup_id(home.path());
        sedx_isolated(home.path())
            .args(["-B", processor, "s/[ab]/c/"])
            .args([&first, &second])
            .assert()
            .success()
            .stderr(predicate::str::is_empty());
        let new = newest_backup_id(home.path());
        assert_ne!(new, old);
        assert!(!backups_dir(home.path()).join(old).exists());
        assert_eq!(std::fs::read(&first).unwrap(), b"c\r\n");
        assert_eq!(std::fs::read(&second).unwrap(), b"c");

        sedx_isolated(home.path())
            .args(["backup", "restore", &new])
            .assert()
            .success();
        assert_eq!(std::fs::read(&first).unwrap(), b"b\r\n");
        assert_eq!(std::fs::read(&second).unwrap(), b"a");
    }
}

#[test]
fn shared_policy_expires_the_last_snapshot_in_a_custom_store() {
    let home = TempDir::new().unwrap();
    let file = write_file(home.path(), "input", "before\r\n");
    let store = home.path().join("custom backups");
    retention_config(home.path(), "keep_days = 7\nkeep_operations = 1");
    let edit = || {
        sedx_isolated(home.path())
            .args(["--backup-dir", store.to_str().unwrap(), "s/^/X/"])
            .arg(&file)
            .assert()
            .success();
    };
    edit();
    let ids = || {
        let mut ids = Vec::new();
        for entry in std::fs::read_dir(&store).unwrap().map(Result::unwrap) {
            if entry.path().is_dir() {
                ids.push(entry.path());
            }
        }
        ids
    };
    let first = ids().pop().unwrap();
    edit();
    assert!(!first.exists());
    let latest = ids().pop().unwrap();
    let metadata_path = latest.join("operation.json");
    let mut metadata: Value = serde_json::from_str(&read_file(&metadata_path)).unwrap();
    let payload = latest.join(metadata["files"][0]["backup_path"].as_str().unwrap());
    assert_eq!(
        zstd::stream::decode_all(&*std::fs::read(payload).unwrap()).unwrap(),
        b"Xbefore\r\n"
    );
    metadata["timestamp"] = Value::String("2000-01-01T00:00:00Z".into());
    std::fs::write(&metadata_path, serde_json::to_vec(&metadata).unwrap()).unwrap();
    sedx_isolated(home.path())
        .args(["backup", "prune", "--backup-dir"])
        .arg(&store)
        .assert()
        .success()
        .stdout("Pruned 1 backups.\n");
    assert!(ids().is_empty());
    assert_eq!(std::fs::read(file).unwrap(), b"XXbefore\r\n");
}

#[test]
fn oversized_snapshot_preserves_source_and_prior_history() {
    let home = TempDir::new().unwrap();
    let file = write_file(home.path(), "input", "before\n");
    sedx_isolated(home.path())
        .arg("s/^/X/")
        .arg(&file)
        .assert()
        .success();
    let earlier = newest_backup_id(home.path());
    let earlier_path = backups_dir(home.path()).join(&earlier);
    let meta = std::fs::read(earlier_path.join("operation.json")).unwrap();

    retention_config(home.path(), "max_size_gb = 0.000000001");
    sedx_isolated(home.path())
        .arg("s/^/X/")
        .arg(&file)
        .assert()
        .failure()
        .stderr(predicate::str::contains("--no-backup --force"));
    assert_eq!(std::fs::read(&file).unwrap(), b"Xbefore\n");
    assert_eq!(
        std::fs::read(earlier_path.join("operation.json")).unwrap(),
        meta
    );
    assert_eq!(newest_backup_id(home.path()), earlier);
    sedx_isolated(home.path())
        .args(["--no-backup", "--force", "s/^/X/"])
        .arg(&file)
        .assert()
        .success();
    assert_eq!(std::fs::read(file).unwrap(), b"XXbefore\n");
}

fn restore_file_state(path: &std::path::Path, contents: &[u8]) -> Value {
    let permissions = std::fs::metadata(path).unwrap().permissions();
    #[cfg(unix)]
    let permissions = {
        use std::os::unix::fs::PermissionsExt;
        permissions.mode() & 0o7777
    };
    #[cfg(not(unix))]
    let permissions = u32::from(permissions.readonly());
    serde_json::json!({"blake3": blake3::hash(contents).to_hex().to_string(), "permissions": permissions})
}

#[test]
fn interrupted_restore_validates_all_destinations_before_resuming() {
    for mode in ["--streaming", "--no-streaming"] {
        for action in ["rollback", "restore", "prune", "maintenance"] {
            for damage in ["none", "first", "second", "payload", "stage"] {
                let home = TempDir::new().unwrap();
                let root = home.path().canonicalize().unwrap();
                let store = backups_dir(&root);
                let before = [b"baz\r\n".as_slice(), b"baz without newline"];
                let after = [b"bar\r\n".as_slice(), b"bar without newline"];
                let paths = [
                    write_file(&root, "a", "foo\r\n"),
                    write_file(&root, "b", "foo without newline"),
                ];

                for expression in ["s/foo/bar/", "s/bar/baz/"] {
                    sedx_isolated(&root)
                        .args([mode, "-B", expression])
                        .args(&paths)
                        .assert()
                        .success();
                }
                let latest = newest_backup_id(&root);
                let earlier = std::fs::read_dir(&store)
                    .unwrap()
                    .map(Result::unwrap)
                    .find(|entry| {
                        entry.file_type().unwrap().is_dir() && entry.file_name() != latest.as_str()
                    })
                    .unwrap()
                    .path();
                let token = "baca0b24-d45f-4343-8db5-330817071bf7";
                let targets: Vec<_> = paths
                    .iter()
                    .enumerate()
                    .map(|(index, path)| {
                        serde_json::json!({
                            "destination": path,
                            "before": restore_file_state(path, before[index]),
                            "after": restore_file_state(path, after[index])
                        })
                    })
                    .collect();
                // Simulate the first atomic replacement having consumed its stage.
                std::fs::write(&paths[0], after[0]).unwrap();
                let stage = root.join(format!(".sedx-restore-{token}-1"));
                std::fs::write(&stage, after[1]).unwrap();
                std::fs::set_permissions(
                    &stage,
                    std::fs::metadata(&paths[1]).unwrap().permissions(),
                )
                .unwrap();
                for (file, payload) in [
                    (
                        ".restore",
                        serde_json::json!({"id": latest, "token": token}),
                    ),
                    (
                        ".restore-ready",
                        serde_json::json!({"token": token, "targets": targets}),
                    ),
                ] {
                    std::fs::write(store.join(file), payload.to_string()).unwrap();
                }

                let mut expected = [after[0], before[1]];
                if let Some(index) = ["first", "second"].iter().position(|case| *case == damage) {
                    // Same length, so checking existence or size alone cannot detect it.
                    expected[index] = if index == 0 {
                        b"new\r\n"
                    } else {
                        b"new without newline"
                    };
                    std::fs::write(&paths[index], expected[index]).unwrap();
                }
                if damage == "payload" {
                    std::fs::write(store.join(&latest).join("payloads/file-1.zst"), "damaged")
                        .unwrap();
                }
                if damage == "stage" {
                    std::fs::write(&stage, "damaged").unwrap();
                }
                let mut command = sedx_isolated(&root);
                match action {
                    "rollback" => command.arg("rollback"),
                    "restore" => command.args(["backup", "restore", &latest]),
                    "prune" => command.args(["backup", "prune", "--keep=0", "--force"]),
                    _ => command
                        .args(["backup", "maintenance", "--backup-dir"])
                        .arg(&store)
                        .arg("--state-dir")
                        .arg(&root),
                };
                if damage != "none" {
                    let diagnostic = match damage {
                        "payload" => "Cannot resume restore",
                        "stage" => "Prepared restore file changed",
                        _ => "Rollback conflict",
                    };
                    command
                        .assert()
                        .code(1)
                        .stderr(predicate::str::contains(diagnostic));
                    assert!(stage.exists());
                    assert!(earlier.exists());
                    assert!(store.join(&latest).exists());
                    assert!(store.join(".restore-ready").exists());
                } else {
                    command.assert().success();
                    expected = after;
                    assert!(!stage.exists());
                    assert!(!store.join(&latest).exists());
                    assert!(!store.join(".restore").exists());
                    assert!(!store.join(".restore-ready").exists());
                    if action != "prune" {
                        assert!(earlier.exists());
                    }
                }
                for (path, contents) in paths.iter().zip(expected) {
                    assert_eq!(std::fs::read(path).unwrap(), contents);
                }
            }
        }
    }
}

#[cfg(unix)]
#[test]
fn restore_replaces_hardlinked_targets_after_a_completed_rename() {
    use std::fs;
    use std::io::Write;
    use std::os::unix::fs::FileExt;
    use std::os::unix::fs::{MetadataExt, PermissionsExt};

    let original = ["foo A\n", "foo B\n"];
    for mode in ["--streaming", "--no-streaming"] {
        for format in ["zstd", "gzip", "raw"] {
            for entry in ["rollback", "restore", "prune", "maintenance"] {
                for permissions in [0o600, 0o400, 0o200, 0o000] {
                    for scenario in [
                        "fresh",
                        "fresh-independent",
                        "resume",
                        "exchange",
                        "write",
                        "unlink",
                        "legacy",
                    ] {
                        if scenario == "exchange" && permissions != 0o600 {
                            continue;
                        }
                        let fresh = scenario.starts_with("fresh");
                        if fresh && !matches!(entry, "rollback" | "restore") {
                            continue;
                        }
                        let home = TempDir::new().unwrap();
                        let root = home.path().canonicalize().unwrap();
                        let paths = [
                            write_file(&root, "a", original[0]),
                            write_file(&root, "b", original[1]),
                        ];
                        sedx_isolated(&root)
                            .args([mode, "-B", "s/foo/bar/"])
                            .args(&paths)
                            .assert()
                            .success();
                        let store = backups_dir(&root);
                        let id = newest_backup_id(&root);
                        let archive = store.join(&id);
                        if format != "zstd" {
                            fs::remove_dir_all(archive.join("payloads")).unwrap();
                            let mut files = Vec::new();
                            for (index, path) in paths.iter().enumerate() {
                                let basename = path.file_name().unwrap().to_str().unwrap();
                                let name = match format {
                                    "gzip" => format!("{basename}.gz"),
                                    _ => basename.to_owned(),
                                };
                                let payload = archive.join(&name);
                                if format == "gzip" {
                                    let mut encoder = flate2::write::GzEncoder::new(
                                        fs::File::create(payload).unwrap(),
                                        flate2::Compression::default(),
                                    );
                                    encoder.write_all(original[index].as_bytes()).unwrap();
                                    encoder.finish().unwrap();
                                } else {
                                    fs::write(payload, original[index]).unwrap();
                                }
                                files.push(serde_json::json!({
                                    "original_path": path, "backup_path": name
                                }));
                            }
                            fs::write(
                                archive.join("operation.json"),
                                serde_json::json!({
                                    "id": id, "timestamp": Timestamp::now(),
                                    "expression": "", "files": files
                                })
                                .to_string(),
                            )
                            .unwrap();
                        }
                        if scenario != "fresh-independent" {
                            fs::remove_file(&paths[1]).unwrap();
                            fs::hard_link(&paths[0], &paths[1]).unwrap();
                        }
                        let extra = root.join("extra");
                        fs::hard_link(&paths[0], &extra).unwrap();
                        let set_mode = |path: &std::path::Path, permissions| {
                            fs::set_permissions(path, fs::Permissions::from_mode(permissions))
                                .unwrap();
                        };
                        for path in &paths {
                            set_mode(path, 0o600);
                        }
                        let writer = fs::OpenOptions::new().write(true).open(&extra).unwrap();
                        let modified = writer.metadata().unwrap().modified().unwrap();
                        if permissions != 0o600 {
                            set_mode(&paths[1], permissions);
                            // An elevated test process may have access regardless of mode.
                            if fs::OpenOptions::new()
                                .read(true)
                                .write(true)
                                .open(&paths[1])
                                .is_ok()
                            {
                                continue;
                            }
                            if !fresh {
                                set_mode(&paths[1], 0o600);
                            }
                        }
                        let mut expected = original;
                        if !fresh {
                            // Capture the same metadata as a ready journal and consume
                            // its first stage with the real atomic replacement.
                            let state = |path: &std::path::Path, contents: &str| {
                                let m = fs::metadata(path).unwrap();
                                let mut state = restore_file_state(path, contents.as_bytes());
                                if scenario == "legacy" && path == paths[1] {
                                    state["blake3"] = Value::Null;
                                }
                                state["identity"] = serde_json::json!({
                                    "device": m.dev(), "inode": m.ino(), "size": m.len(),
                                    "modified": [m.mtime(), m.mtime_nsec()],
                                    "changed": [m.ctime(), m.ctime_nsec()], "links": m.nlink()
                                });
                                state
                            };
                            let token = "baca0b24-d45f-4343-8db5-330817071bf7";
                            let stages =
                                [0, 1].map(|i| root.join(format!(".sedx-restore-{token}-{i}")));
                            let targets: Vec<_> = (0..2)
                                .map(|i| {
                                    fs::write(&stages[i], original[i]).unwrap();
                                    set_mode(&stages[i], 0o600);
                                    let mut after = state(&stages[i], original[i]);
                                    after["blake3"] = blake3::hash(original[i].as_bytes())
                                        .to_hex()
                                        .to_string()
                                        .into();
                                    serde_json::json!({
                                        "destination": paths[i],
                                        "before": state(&paths[i], "bar A\n"),
                                        "after": after,
                                    })
                                })
                                .collect();
                            for (name, data) in [
                                (".restore", serde_json::json!({"id": id, "token": token})),
                                (
                                    ".restore-ready",
                                    serde_json::json!({"token": token, "targets": targets}),
                                ),
                            ] {
                                fs::write(store.join(name), data.to_string()).unwrap();
                            }
                            if scenario == "exchange" {
                                let displaced = root.join("displaced-by-exchange");
                                fs::rename(&paths[0], &displaced).unwrap();
                                fs::rename(&stages[0], &paths[0]).unwrap();
                                fs::rename(displaced, &stages[0]).unwrap();
                            } else {
                                fs::rename(&stages[0], &paths[0]).unwrap();
                            }
                            if permissions != 0o600 {
                                set_mode(&paths[1], permissions);
                            }
                            if scenario == "write" {
                                assert_eq!(writer.write_at(b"new A\n", 0).unwrap(), 6);
                                writer.set_modified(modified).unwrap();
                                assert_eq!(
                                    writer.metadata().unwrap().modified().unwrap(),
                                    modified
                                );
                                expected[1] = "new A\n";
                            } else if scenario == "legacy" {
                                expected[1] = "bar A\n";
                            } else if scenario == "unlink" {
                                fs::remove_file(&extra).unwrap();
                                expected[1] = "bar A\n";
                            }
                        }
                        let mut command = sedx_isolated(&root);
                        match entry {
                            "rollback" => {
                                command.arg("rollback");
                            }
                            "restore" => {
                                command.args(["backup", "restore", &id]);
                            }
                            "prune" => {
                                command.args(["backup", "prune"]);
                            }
                            "maintenance" => {
                                command
                                    .args(["backup", "maintenance", "--backup-dir"])
                                    .arg(&store)
                                    .arg("--state-dir")
                                    .arg(&root);
                            }
                            _ => unreachable!(),
                        }
                        if format != "zstd" {
                            if !matches!(entry, "rollback" | "restore") {
                                command
                                    .assert()
                                    .code(1)
                                    .stderr(predicate::str::contains("has no destination binding"));
                                assert!(archive.exists() && store.join(".restore-ready").exists());
                                assert_eq!(fs::read_to_string(&paths[0]).unwrap(), original[0]);
                                continue;
                            }
                            if entry == "rollback" {
                                command.arg(&id);
                            }
                            command.arg("--allow-legacy");
                        }
                        if permissions != 0o600 {
                            command
                                .assert()
                                .code(1)
                                .stderr(predicate::str::contains("Permission denied"));
                            assert!(archive.exists());
                            assert_eq!(store.join(".restore-ready").exists(), !fresh);
                            if fresh || scenario == "resume" {
                                expected[1] = if scenario == "fresh-independent" {
                                    "bar B\n"
                                } else {
                                    "bar A\n"
                                };
                            }
                            if fresh {
                                expected[0] = "bar A\n";
                            }
                        } else if matches!(scenario, "write" | "unlink" | "legacy") {
                            command
                                .assert()
                                .code(1)
                                .stderr(predicate::str::contains("Rollback conflict"));
                            assert!(archive.exists() && store.join(".restore-ready").exists());
                        } else {
                            command.assert().success();
                            assert!(!archive.exists() && !store.join(".restore").exists());
                            sedx_isolated(&root)
                                .args(["backup", "prune"])
                                .assert()
                                .success();
                            sedx_isolated(&root)
                                .args(["backup", "maintenance", "--backup-dir"])
                                .arg(&store)
                                .arg("--state-dir")
                                .arg(&root)
                                .assert()
                                .success();
                            let next = write_file(&root, "next", "foo\n");
                            sedx_isolated(&root)
                                .args([mode, "-B", "s/foo/bar/"])
                                .arg(next)
                                .assert()
                                .success();
                        }
                        for (index, path) in paths.iter().enumerate() {
                            let permissions =
                                if index == 0 && (!fresh || scenario == "fresh-independent") {
                                    0o600
                                } else {
                                    permissions
                                };
                            assert_eq!(fs::metadata(path).unwrap().mode() & 0o777, permissions);
                        }
                        for (path, expected) in paths.iter().zip(expected) {
                            set_mode(path, 0o600);
                            assert_eq!(fs::read(path).unwrap(), expected.as_bytes());
                        }
                    }
                }
            }
        }
    }
}

#[cfg(unix)]
#[test]
fn restore_keeps_staged_and_recreated_files_private() {
    use std::io::Write;
    use std::os::unix::{
        fs::PermissionsExt,
        process::{CommandExt, ExitStatusExt},
    };
    use std::process::Command;

    let original = "foo\n".to_owned() + &"private line\n".repeat(128);
    for mode in ["--streaming", "--no-streaming"] {
        for format in ["zstd", "gzip", "raw"] {
            for entry in ["rollback", "restore"] {
                for permissions in [Some(0o640), None] {
                    let home = TempDir::new().unwrap();
                    let root = home.path().canonicalize().unwrap();
                    let file = write_file(&root, "input", &original);
                    std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o640))
                        .unwrap();
                    sedx_isolated(&root)
                        .args([mode, "-B", "s/foo/bar/"])
                        .arg(&file)
                        .assert()
                        .success();
                    let store = backups_dir(&root);
                    let id = newest_backup_id(&root);
                    let archive = store.join(&id);
                    if format != "zstd" {
                        std::fs::remove_dir_all(archive.join("payloads")).unwrap();
                        let name = if format == "gzip" {
                            "input.gz"
                        } else {
                            "input"
                        };
                        if format == "gzip" {
                            let mut encoder = flate2::write::GzEncoder::new(
                                std::fs::File::create(archive.join(name)).unwrap(),
                                flate2::Compression::default(),
                            );
                            encoder.write_all(original.as_bytes()).unwrap();
                            encoder.finish().unwrap();
                        } else {
                            std::fs::write(archive.join(name), &original).unwrap();
                        }
                        std::fs::write(
                            archive.join("operation.json"),
                            serde_json::json!({
                                "id": id, "timestamp": Timestamp::now(), "expression": "",
                                "files": [{"original_path": file, "backup_path": name}]
                            })
                            .to_string(),
                        )
                        .unwrap();
                    }
                    if let Some(permissions) = permissions {
                        std::fs::set_permissions(
                            &file,
                            std::fs::Permissions::from_mode(permissions),
                        )
                        .unwrap();
                    } else {
                        std::fs::remove_file(&file).unwrap();
                    }

                    let restore = |interrupt| {
                        let mut command = Command::new(env!("CARGO_BIN_EXE_sedx"));
                        command.env("SEDX_HOME", &root);
                        if entry == "rollback" {
                            command.arg("rollback");
                        } else {
                            command.args(["backup", "restore", &id]);
                        }
                        if format != "zstd" {
                            if entry == "rollback" {
                                command.arg(&id);
                            }
                            command.arg("--allow-legacy");
                        }
                        // SAFETY: the child performs only async-signal-safe libc calls before exec.
                        unsafe {
                            command.pre_exec(move || {
                                libc::umask(0o022);
                                if interrupt {
                                    libc::signal(libc::SIGXFSZ, libc::SIG_DFL);
                                    let limit = libc::rlimit {
                                        rlim_cur: 512,
                                        rlim_max: 512,
                                    };
                                    if libc::setrlimit(libc::RLIMIT_FSIZE, &limit) != 0 {
                                        return Err(std::io::Error::last_os_error());
                                    }
                                }
                                Ok(())
                            });
                        }
                        command.output().unwrap()
                    };
                    assert_eq!(restore(true).status.signal(), Some(libc::SIGXFSZ));
                    let stage = std::fs::read_dir(&root)
                        .unwrap()
                        .map(Result::unwrap)
                        .find(|e| {
                            e.file_name()
                                .to_string_lossy()
                                .starts_with(".sedx-restore-")
                        })
                        .unwrap()
                        .path();
                    assert_eq!(std::fs::read(&stage).unwrap(), original.as_bytes()[..512]);
                    assert_eq!(
                        std::fs::metadata(&stage).unwrap().permissions().mode() & 0o777,
                        0o600
                    );
                    assert!(archive.exists());
                    if let Some(permissions) = permissions {
                        assert_eq!(
                            std::fs::metadata(&file).unwrap().permissions().mode() & 0o777,
                            permissions
                        );
                        if permissions & 0o400 != 0 {
                            assert!(read_file(&file).starts_with("bar\n"));
                        }
                    } else {
                        assert!(!file.exists());
                    }
                    let output = restore(false);
                    assert!(output.status.success(), "{output:?}");
                    let mode = std::fs::metadata(&file).unwrap().permissions().mode() & 0o777;
                    assert_eq!(mode, permissions.unwrap_or(0o600));
                    std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o600))
                        .unwrap();
                    assert_eq!(std::fs::read(&file).unwrap(), original.as_bytes());
                    assert!(!stage.exists());
                    assert!(!archive.exists());
                }
            }
        }
    }
}

#[test]
fn external_store_lock_serializes_create_prune_and_restore() {
    use fs2::FileExt;
    use std::process::{Command, Stdio};
    use std::time::{Duration, Instant};

    for action in ["create", "prune", "restore"] {
        let home = TempDir::new().unwrap();
        let file = write_file(home.path(), "input", "foo\n");
        sedx_isolated(home.path())
            .arg("s/foo/bar/")
            .arg(&file)
            .assert()
            .success();
        let id = newest_backup_id(home.path());
        let lock = std::fs::OpenOptions::new()
            .write(true)
            .open(backups_dir(home.path()).join(".lock"))
            .unwrap();
        FileExt::lock_exclusive(&lock).unwrap();
        let mut command = Command::new(env!("CARGO_BIN_EXE_sedx"));
        command
            .env("SEDX_HOME", home.path())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        match action {
            "create" => command.arg("s/bar/baz/").arg(&file),
            "prune" => command.args(["backup", "prune", "--keep=0"]),
            _ => command.args(["backup", "restore", &id]),
        };
        let mut child = command.spawn().unwrap();
        std::thread::sleep(Duration::from_millis(150));
        let blocked = child.try_wait().unwrap().is_none();
        let kept = backups_dir(home.path()).join(&id).is_dir();
        let bytes = std::fs::read(&file).unwrap();
        drop(lock);
        let deadline = Instant::now() + Duration::from_secs(5);
        let status = loop {
            if let Some(status) = child.try_wait().unwrap() {
                break status;
            }
            if Instant::now() >= deadline {
                child.kill().unwrap();
                child.wait().unwrap();
                panic!("{action} did not finish after releasing the lock");
            }
            std::thread::sleep(Duration::from_millis(10));
        };
        assert!(blocked && kept && status.success(), "{action}");
        assert_eq!(bytes, b"bar\n");
        match action {
            "create" => assert_eq!(std::fs::read(file).unwrap(), b"baz\n"),
            "prune" => assert!(!backups_dir(home.path()).join(&id).exists()),
            _ => assert_eq!(std::fs::read(file).unwrap(), b"foo\n"),
        }
    }
}

#[cfg(unix)]
#[test]
fn interrupted_journal_writes_are_cleaned_without_losing_the_snapshot() {
    use std::os::unix::process::{CommandExt, ExitStatusExt};
    use std::process::Command;

    for mode in ["--streaming", "--no-streaming"] {
        for entry in ["rollback", "restore"] {
            for cleanup in ["prune", "maintenance", "retry"] {
                for (limit, initial_journal_written) in [(16, false), (256, true)] {
                    let home = TempDir::new().unwrap();
                    let root = home.path().canonicalize().unwrap();
                    let paths = [
                        write_file(&root, "a", "foo A\n"),
                        write_file(&root, "b", "foo B\n"),
                    ];
                    sedx_isolated(&root)
                        .args([mode, "-B", "s/foo/bar/"])
                        .args(&paths)
                        .assert()
                        .success();
                    let store = backups_dir(&root);
                    let id = newest_backup_id(&root);
                    let restore_args = if entry == "rollback" {
                        vec!["rollback"]
                    } else {
                        vec!["backup", "restore", &id]
                    };
                    let unrelated = [
                        store.join(".tmpAbCdEf"),
                        store.join(".restore-journal-not-owned"),
                    ];
                    for file in &unrelated {
                        std::fs::write(file, b"keep").unwrap();
                    }
                    let leftovers = || {
                        std::fs::read_dir(&store)
                            .unwrap()
                            .map(Result::unwrap)
                            .filter(|file| {
                                file.file_name().to_str().is_some_and(|name| {
                                    name.starts_with(".restore-journal-")
                                        && !name.ends_with("not-owned")
                                })
                            })
                            .count()
                    };
                    for _ in 0..2 {
                        let mut command = Command::new(env!("CARGO_BIN_EXE_sedx"));
                        command.env("SEDX_HOME", &root).args(&restore_args);
                        // SAFETY: the child performs only async-signal-safe libc calls before exec.
                        unsafe {
                            command.pre_exec(move || {
                                libc::umask(0o000);
                                libc::signal(libc::SIGXFSZ, libc::SIG_DFL);
                                let limit = libc::rlimit {
                                    rlim_cur: limit,
                                    rlim_max: limit,
                                };
                                if libc::setrlimit(libc::RLIMIT_FSIZE, &limit) != 0 {
                                    return Err(std::io::Error::last_os_error());
                                }
                                Ok(())
                            });
                        }
                        assert_eq!(
                            command.output().unwrap().status.signal(),
                            Some(libc::SIGXFSZ)
                        );
                        assert_eq!(leftovers(), 1);
                        let journal = std::fs::read_dir(&store)
                            .unwrap()
                            .map(Result::unwrap)
                            .find(|file| {
                                file.file_name().to_str().is_some_and(|name| {
                                    name.starts_with(".restore-journal-")
                                        && !name.ends_with("not-owned")
                                })
                            })
                            .unwrap();
                        assert_mode(&journal.path(), 0o600);
                        if initial_journal_written {
                            assert_mode(&store.join(".restore"), 0o600);
                        }
                        assert_eq!(store.join(".restore").exists(), initial_journal_written);
                        assert!(!store.join(".restore-ready").exists());
                        assert!(store.join(&id).exists());
                        assert_eq!(read_file(&paths[0]), "bar A\n");
                        assert_eq!(read_file(&paths[1]), "bar B\n");
                    }

                    if cleanup != "retry" {
                        let mut command = sedx_isolated(&root);
                        if cleanup == "prune" {
                            command.args(["backup", "prune"]);
                        } else {
                            command
                                .args(["backup", "maintenance", "--backup-dir"])
                                .arg(&store)
                                .arg("--state-dir")
                                .arg(&root);
                        }
                        command.assert().success();
                        assert!(store.join(&id).exists());
                        assert!(!store.join(".restore").exists());
                        assert_eq!(leftovers(), 0);
                        assert_eq!(read_file(&paths[0]), "bar A\n");
                        assert_eq!(read_file(&paths[1]), "bar B\n");
                    }
                    sedx_isolated(&root).args(&restore_args).assert().success();
                    assert_eq!(leftovers(), 0);
                    assert!(!store.join(&id).exists());
                    assert!(!store.join(".restore").exists());
                    assert!(!store.join(".restore-ready").exists());
                    assert_eq!(read_file(&paths[0]), "foo A\n");
                    assert_eq!(read_file(&paths[1]), "foo B\n");
                    assert_eq!(
                        std::fs::read_dir(&root)
                            .unwrap()
                            .map(Result::unwrap)
                            .filter(|file| file
                                .file_name()
                                .to_string_lossy()
                                .starts_with(".sedx-restore-"))
                            .count(),
                        0
                    );
                    for file in unrelated {
                        assert_eq!(std::fs::read(file).unwrap(), b"keep");
                    }
                }
            }
        }
    }
}

#[cfg(unix)]
#[test]
fn oversized_archive_reports_partial_history_and_stops_pruning() {
    use std::fs;

    let home = TempDir::new().unwrap();
    let input = write_file(home.path(), "input", "before\n");
    sedx_isolated(home.path())
        .args(["-B", "s/before/after/"])
        .arg(&input)
        .assert()
        .success();

    let id = newest_backup_id(home.path());
    let store = backups_dir(home.path());
    let good = store.join(&id);
    let bad_id = "20991231-235959999-abcdef12";
    let bad = store.join(bad_id);
    fs::create_dir(&bad).unwrap();
    let record = bad.join("operation.json");
    let limit = 64 * 1024 * 1024;
    fs::File::create(&record)
        .unwrap()
        .set_len(16 * limit)
        .unwrap();

    for args in [
        vec!["backup", "list"],
        vec!["history"],
        vec!["backup", "status"],
    ] {
        sedx_isolated(home.path())
            .args(args)
            .assert()
            .failure()
            .stdout(predicate::str::contains(&id))
            .stderr(predicate::str::contains("Backup output is incomplete"))
            .stderr(predicate::str::contains(bad_id))
            .stderr(predicate::str::contains("67108864 bytes"));
    }
    for args in [
        vec!["rollback"],
        vec!["backup", "show", bad_id],
        vec!["backup", "restore", bad_id],
        vec!["backup", "prune", "--force"],
        vec!["backup", "prune", "--keep", "0", "--force"],
        vec!["backup", "prune", "--keep-days", "0", "--force"],
    ] {
        sedx_isolated(home.path())
            .args(args)
            .assert()
            .failure()
            .stderr(predicate::str::contains(bad_id));
        assert_eq!(fs::read(&input).unwrap(), b"after\n");
        assert!(good.is_dir());
        assert_eq!(fs::metadata(&record).unwrap().len(), 16 * limit);
    }
    sedx_isolated(home.path())
        .args(["backup", "show", &id])
        .assert()
        .success()
        .stdout(predicate::str::contains(&id));

    sedx_isolated(home.path())
        .args(["backup", "maintenance", "--state-dir"])
        .arg(home.path())
        .assert()
        .failure()
        .stderr(predicate::str::contains("Cannot prune backups"));
    assert!(good.is_dir());
    assert_eq!(fs::metadata(&record).unwrap().len(), 16 * limit);

    // Make the readable snapshot old enough to be pruned on the next edit.
    let metadata_path = good.join("operation.json");
    let mut metadata: Value = serde_json::from_slice(&fs::read(&metadata_path).unwrap()).unwrap();
    metadata["timestamp"] = Value::from("2000-01-01T00:00:00Z");
    fs::write(&metadata_path, serde_json::to_vec(&metadata).unwrap()).unwrap();
    let next = write_file(home.path(), "next", "before\n");
    sedx_isolated(home.path())
        .args(["-B", "s/before/after/"])
        .arg(&next)
        .assert()
        .success()
        .stderr(predicate::str::contains("Cannot prune backups"));
    assert!(good.is_dir());
    assert_eq!(fs::metadata(&record).unwrap().len(), 16 * limit);

    // At capacity, publishing another snapshot would require pruning.
    retention_config(home.path(), "keep_operations = 3");
    let blocked = write_file(home.path(), "blocked", "before\n");
    sedx_isolated(home.path())
        .args(["-B", "s/before/after/"])
        .arg(&blocked)
        .assert()
        .failure()
        .stderr(predicate::str::contains("cannot fit without pruning"));
    assert_eq!(fs::read(blocked).unwrap(), b"before\n");
    assert_eq!(
        fs::read_dir(&store)
            .unwrap()
            .filter(|entry| entry.as_ref().unwrap().file_type().unwrap().is_dir())
            .count(),
        3
    );

    sedx_isolated(home.path())
        .args(["backup", "restore", &id])
        .assert()
        .success();
    assert_eq!(fs::read(&input).unwrap(), b"before\n");
}

#[cfg(unix)]
#[test]
fn oversized_config_stops_show_edit_and_backup_commands_without_replacing_it() {
    use std::fs;
    let home = TempDir::new().unwrap();
    let config_dir = home.path().join(".sedx");
    fs::create_dir(&config_dir).unwrap();
    let path = config_dir.join("config.toml");
    let limit = 1024 * 1024;
    let mut contents = b"[backup]\nkeep_days = 7\n".to_vec();

    for size in [limit - 1, limit, limit + 1] {
        contents.resize(size, b' ');
        fs::write(&path, &contents).unwrap();
        for args in [
            vec!["config", "--show"],
            vec!["config"],
            vec!["backup", "list"],
        ] {
            let result = sedx_isolated(home.path())
                .env("EDITOR", "true")
                .args(args)
                .assert();
            if size > limit {
                result
                    .failure()
                    .stdout("")
                    .stderr(predicate::str::contains("1048576 bytes"));
            } else {
                result.success();
            }
            assert_eq!(fs::read(&path).unwrap(), contents);
        }
    }

    let input = write_file(home.path(), "input", "before\n");
    let edit = sedx_isolated(home.path())
        .args(["-B", "--jobs", "2", "--json", "s/before/after/"])
        .arg(&input)
        .assert()
        .code(1)
        .stderr(predicate::str::contains("1048576 bytes"));
    let report: Value = serde_json::from_slice(&edit.get_output().stdout).unwrap();
    assert_eq!(report["files"], serde_json::json!([]));
    assert_eq!(fs::read(&input).unwrap(), b"before\n");
    assert_eq!(fs::read(&path).unwrap(), contents);
    assert!(!backups_dir(home.path()).exists());
}

#[cfg(unix)]
#[test]
fn oversized_restore_records_are_preserved_and_recovery_can_resume_after_repair() {
    use std::fs;
    let home = TempDir::new().unwrap();
    let input = write_file(home.path(), "input", "before\n");
    sedx_isolated(home.path())
        .args(["-B", "s/before/after/"])
        .arg(&input)
        .assert()
        .success();

    let id = newest_backup_id(home.path());
    let store = backups_dir(home.path());
    let journal = store.join(".restore");
    let bytes = serde_json::to_vec(&serde_json::json!({
        "id": id, "token": "00000000-0000-0000-0000-000000000000"
    }))
    .unwrap();

    for (name, limit) in [
        (".restore", 64 * 1024),
        (".restore-ready", 64 * 1024 * 1024),
    ] {
        fs::write(&journal, &bytes).unwrap();
        let oversized = store.join(name);
        let file = fs::OpenOptions::new()
            .create(true)
            .write(true)
            .truncate(false)
            .open(&oversized)
            .unwrap();
        file.set_len(limit + 1).unwrap();
        sedx_isolated(home.path())
            .args(["backup", "restore", &id])
            .assert()
            .failure()
            .stdout("")
            .stderr(predicate::str::contains(name))
            .stderr(predicate::str::contains(format!("{limit} bytes")));
        assert_eq!(fs::metadata(&oversized).unwrap().len(), limit + 1);
        assert!(journal.exists());
        assert!(store.join(&id).exists());
        assert_eq!(fs::read(&input).unwrap(), b"after\n");
        if oversized != journal {
            fs::remove_file(oversized).unwrap();
        }
    }
    sedx_isolated(home.path())
        .args(["backup", "restore", &id])
        .assert()
        .success();
    assert_eq!(fs::read(&input).unwrap(), b"before\n");
    assert!(!journal.exists());
}

#[cfg(unix)]
#[test]
fn thousand_file_batches_remain_recoverable_in_both_processors() {
    use std::fs;

    const COUNT: usize = 1_000;
    for processor in ["--streaming", "--no-streaming"] {
        for jobs in [None, Some("2")] {
            let home = TempDir::new().unwrap();
            let paths: Vec<_> = (0..COUNT)
                .map(|index| write_file(home.path(), &format!("input-{index}"), "before\n"))
                .collect();
            let mut edit = sedx_isolated(home.path());
            edit.env("LC_ALL", "C").args(["-B", processor]);
            if let Some(jobs) = jobs {
                edit.args(["--jobs", jobs, "--json"]);
            }
            let edit = edit.arg("s/before/after/").args(&paths).assert().success();
            if jobs.is_some() {
                let _: Value = serde_json::from_slice(&edit.get_output().stdout).unwrap();
            }
            for path in &paths {
                assert_eq!(fs::read(path).unwrap(), b"after\n");
            }
            let id = newest_backup_id(home.path());
            let store = backups_dir(home.path());
            sedx_isolated(home.path())
                .arg("history")
                .assert()
                .success()
                .stdout(predicate::str::contains(&id));
            let manifest = fs::read(store.join(&id).join("operation.json")).unwrap();
            let metadata: Value = serde_json::from_slice(&manifest).unwrap();
            assert_eq!(metadata["files"].as_array().unwrap().len(), COUNT);

            // Simulate an interruption after the intent was persisted, before staging.
            fs::write(
                store.join(".restore"),
                serde_json::to_vec(&serde_json::json!({
                    "id": id, "token": "00000000-0000-0000-0000-000000000000"
                }))
                .unwrap(),
            )
            .unwrap();
            sedx_isolated(home.path())
                .args(["backup", "restore", &id])
                .assert()
                .success();
            for path in &paths {
                assert_eq!(fs::read(path).unwrap(), b"before\n");
            }
            assert!(!store.join(".restore").exists());
            assert!(!store.join(".restore-ready").exists());
        }
    }
}

#[cfg(unix)]
#[test]
fn backup_and_restore_treat_hard_link_operands_as_independent_paths() {
    use std::{fs, os::unix::fs::MetadataExt};

    for processor in ["--streaming", "--no-streaming"] {
        let home = TempDir::new().unwrap();
        let first = write_file(home.path(), "f", "aa\nbb\n");
        let second = home.path().join("alias");
        let untouched = home.path().join("other");
        fs::hard_link(&first, &second).unwrap();
        fs::hard_link(&first, &untouched).unwrap();
        let old_inode = fs::metadata(&untouched).unwrap().ino();

        sedx_isolated(home.path())
            .env("LC_ALL", "C")
            .args([processor, "--jobs=4", "-B", "s/a/b/", "--json"])
            .args([&first, &second])
            .assert()
            .success();
        assert_eq!(fs::read(&first).unwrap(), b"ba\nbb\n");
        assert_eq!(fs::read(&second).unwrap(), b"ba\nbb\n");
        assert_eq!(fs::read(&untouched).unwrap(), b"aa\nbb\n");

        // A subsequent write to the original inode must not invalidate either snapshot.
        fs::write(&untouched, b"later\n").unwrap();
        let id = newest_backup_id(home.path());
        sedx_isolated(home.path())
            .args(["backup", "restore", &id])
            .assert()
            .success();
        assert_eq!(fs::read(&first).unwrap(), b"aa\nbb\n");
        assert_eq!(fs::read(&second).unwrap(), b"aa\nbb\n");
        assert_eq!(fs::read(&untouched).unwrap(), b"later\n");
        assert_eq!(fs::metadata(&untouched).unwrap().ino(), old_inode);
    }
}
