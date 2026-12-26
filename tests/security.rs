mod common;

use common::{sedx_isolated, write_file};
use predicates::prelude::*;
use serde_json::Value;
use std::fs;
use std::path::PathBuf;
use tempfile::TempDir;

struct Backup {
    _temp: TempDir,
    root: PathBuf,
    id: String,
    dir: PathBuf,
    first: PathBuf,
    second: PathBuf,
    protected: PathBuf,
    metadata: Value,
}

impl Backup {
    fn new() -> Self {
        let temp = TempDir::new().unwrap();
        let root = temp.path().canonicalize().unwrap();
        for name in ["a", "b", "unrelated"] {
            fs::create_dir(root.join(name)).unwrap();
        }
        let first = write_file(&root, "a/t", "one foo\n");
        let second = write_file(&root, "b/t", "two foo\n");
        let protected = write_file(&root, "unrelated/t", "protected");
        sedx_isolated(&root)
            .arg("s/foo/bar/")
            .args([&first, &second])
            .assert()
            .success();
        let mut snapshots = fs::read_dir(root.join(".sedx/backups"))
            .unwrap()
            .map(Result::unwrap)
            .filter(|entry| entry.file_type().unwrap().is_dir());
        let dir = snapshots
            .next()
            .expect("one published backup directory")
            .path();
        assert!(snapshots.next().is_none(), "expected exactly one backup");
        let id = dir.file_name().unwrap().to_str().unwrap().into();
        let metadata =
            serde_json::from_slice(&fs::read(dir.join("operation.json")).unwrap()).unwrap();
        Self {
            _temp: temp,
            root,
            id,
            dir,
            first,
            second,
            protected,
            metadata,
        }
    }

    fn save_metadata(&self, metadata: &Value) {
        fs::write(
            self.dir.join("operation.json"),
            serde_json::to_vec(metadata).unwrap(),
        )
        .unwrap();
    }

    fn payload(&self, index: usize) -> PathBuf {
        self.dir.join(
            self.metadata["files"][index]["backup_path"]
                .as_str()
                .unwrap(),
        )
    }

    fn reject(&self, args: &[&str], reason: &str) {
        let metadata_path = self.dir.join("operation.json");
        let metadata_before = fs::read(&metadata_path).unwrap();
        let first_payload = fs::read(self.payload(0)).ok();
        sedx_isolated(&self.root)
            .args(args)
            .assert()
            .failure()
            .stderr(predicate::str::contains(reason));
        assert_eq!(fs::read(&self.first).unwrap(), b"one bar\n");
        assert_eq!(fs::read(&self.second).unwrap(), b"two bar\n");
        assert_eq!(fs::read(&self.protected).unwrap(), b"protected");
        assert_eq!(fs::read(metadata_path).unwrap(), metadata_before);
        assert_eq!(fs::read(self.payload(0)).ok(), first_payload);
    }

    fn restore(&self) {
        sedx_isolated(&self.root)
            .args(["backup", "restore", &self.id])
            .assert()
            .success();
        assert_eq!(fs::read(&self.first).unwrap(), b"one foo\n");
        assert_eq!(fs::read(&self.second).unwrap(), b"two foo\n");
        assert_eq!(fs::read(&self.protected).unwrap(), b"protected");
        assert!(!self.dir.exists());
    }
}

#[test]
fn backup_restore_rejects_a_substituted_same_basename_destination() {
    let backup = Backup::new();
    let mut altered = backup.metadata.clone();
    altered["files"][1]["original_path"] = serde_json::to_value(&backup.protected).unwrap();
    backup.save_metadata(&altered);
    backup.reject(
        &["rollback"],
        "Zstd backup does not match the recorded size, checksum or destination",
    );
    backup.save_metadata(&backup.metadata);
    backup.restore();
}

#[test]
fn backup_restore_rejects_corrupt_or_swapped_zstd_before_writing() {
    let backup = Backup::new();
    let first = fs::read(backup.payload(0)).unwrap();
    let second = fs::read(backup.payload(1)).unwrap();
    fs::write(backup.payload(1), &second[..second.len() - 3]).unwrap();
    backup.reject(&["rollback", &backup.id], "Failed to prepare restore");
    fs::write(backup.payload(1), first).unwrap();
    backup.reject(
        &["backup", "restore", &backup.id],
        "Zstd backup compressed size or checksum is invalid",
    );
    let mut appended = second.clone();
    appended.extend_from_slice(b"trailing bytes");
    fs::write(backup.payload(1), appended).unwrap();
    backup.reject(
        &["rollback", &backup.id],
        "Zstd backup compressed size or checksum is invalid",
    );
    fs::write(backup.payload(1), second).unwrap();
    backup.restore();
}

#[test]
fn backup_restore_rejects_missing_payload_and_malformed_metadata() {
    let backup = Backup::new();
    let payload = backup.payload(1);
    let bytes = fs::read(&payload).unwrap();
    fs::remove_file(&payload).unwrap();
    backup.reject(&["backup", "restore", &backup.id], "Backup file missing");
    fs::write(payload, bytes).unwrap();

    fs::write(backup.dir.join("operation.json"), "{").unwrap();
    backup.reject(
        &["backup", "restore", &backup.id],
        "Failed to parse backup metadata",
    );
    let mut altered = backup.metadata.clone();
    altered["id"] = Value::from("mismatched-id");
    backup.save_metadata(&altered);
    backup.reject(
        &["rollback", &backup.id],
        "Backup metadata ID does not match",
    );

    let mut altered = backup.metadata.clone();
    altered["files"].as_array_mut().unwrap().pop();
    backup.save_metadata(&altered);
    backup.reject(
        &["rollback", &backup.id],
        "Backup contains files missing from metadata",
    );

    let mut altered = backup.metadata.clone();
    altered.as_object_mut().unwrap().remove("format_version");
    backup.save_metadata(&altered);
    backup.reject(
        &["rollback", &backup.id, "--allow-legacy"],
        "outside the operation directory",
    );
    backup.save_metadata(&backup.metadata);
    backup.restore();
}

#[test]
fn backup_restore_rejects_path_traversal_and_external_sources() {
    let backup = Backup::new();
    backup.reject(&["backup", "restore", "../outside"], "Invalid backup ID");
    for (field, path, reason) in [
        (
            "original_path",
            backup.root.join("b/../unrelated/t"),
            "Parent traversal",
        ),
        (
            "backup_path",
            PathBuf::from("payloads/../outside.gz"),
            "Parent traversal",
        ),
        (
            "backup_path",
            backup.protected.clone(),
            "Unexpected backup source",
        ),
    ] {
        let mut altered = backup.metadata.clone();
        altered["files"][1][field] = serde_json::to_value(path).unwrap();
        backup.save_metadata(&altered);
        backup.reject(&["rollback", &backup.id], reason);
    }
    backup.save_metadata(&backup.metadata);
    backup.restore();
}

#[test]
fn backup_restore_rejects_ambiguous_legacy_same_basename_entries() {
    let backup = Backup::new();
    let mut legacy: Value =
        serde_json::from_str(include_str!("fixtures/backup-v1.2.0/operation.json")).unwrap();
    let mut entry = legacy["files"][0].clone();
    legacy["id"] = Value::from(backup.id.as_str());
    entry["backup_path"] = serde_json::to_value(backup.dir.join("t")).unwrap();
    entry["original_path"] = serde_json::to_value(&backup.first).unwrap();
    legacy["files"][0] = entry.clone();
    entry["original_path"] = serde_json::to_value(&backup.second).unwrap();
    legacy["files"].as_array_mut().unwrap().push(entry);
    let payloads = backup.dir.join("payloads");
    let moved = backup.root.join("payloads");
    fs::rename(&payloads, &moved).unwrap();
    let surviving_copy = write_file(&backup.dir, "t", "two foo\n");
    backup.save_metadata(&legacy);
    backup.reject(
        &["rollback", &backup.id, "--allow-legacy"],
        "referenced more than once",
    );
    assert_eq!(fs::read(&surviving_copy).unwrap(), b"two foo\n");
    fs::remove_file(surviving_copy).unwrap();
    fs::rename(moved, payloads).unwrap();
    backup.save_metadata(&backup.metadata);
    backup.restore();
}

#[cfg(unix)]
#[test]
fn backup_restore_rejects_symlink_components_and_files() {
    use std::os::unix::fs::symlink;

    let backup = Backup::new();
    let parent = backup.second.parent().unwrap();
    let moved = backup.root.join("moved");
    fs::rename(parent, &moved).unwrap();
    symlink(&moved, parent).unwrap();
    backup.reject(&["rollback", &backup.id], "directory without symlinks");
    fs::remove_file(parent).unwrap();
    fs::rename(moved, parent).unwrap();

    let moved = backup.root.join("moved-file");
    for path in [
        &backup.second,
        &backup.payload(1),
        &backup.dir.join("operation.json"),
    ] {
        fs::rename(path, &moved).unwrap();
        symlink(&moved, path).unwrap();
        backup.reject(&["rollback", &backup.id], "file without symlinks");
        fs::remove_file(path).unwrap();
        fs::rename(&moved, path).unwrap();
    }

    let moved = backup.root.join("moved-dir");
    for path in [&backup.dir, &backup.dir.join("payloads")] {
        fs::rename(path, &moved).unwrap();
        symlink(&moved, path).unwrap();
        backup.reject(&["rollback", &backup.id], "directory without symlinks");
        fs::remove_file(path).unwrap();
        fs::rename(&moved, path).unwrap();
    }
    backup.restore();
}

#[cfg(unix)]
#[test]
fn backup_restore_does_not_create_state_through_a_symlink() {
    use std::os::unix::fs::symlink;

    let temp = TempDir::new().unwrap();
    let root = temp.path().canonicalize().unwrap();
    let protected = root.join("protected");
    fs::create_dir(&protected).unwrap();
    symlink(&protected, root.join(".sedx")).unwrap();

    sedx_isolated(&root)
        .args(["backup", "restore", "missing"])
        .assert()
        .failure()
        .stderr(predicate::str::contains("directory without symlinks"));
    assert_eq!(fs::read_dir(protected).unwrap().count(), 0);
}

#[test]
fn backup_restore_does_not_skip_an_unreadable_latest_archive() {
    for contents in [None, Some(b"{".as_slice())] {
        let backup = Backup::new();
        let newer = write_file(&backup.root, "newer.txt", "new foo\n");
        sedx_isolated(&backup.root)
            .arg("s/foo/bar/")
            .arg(&newer)
            .assert()
            .success();

        let unreadable = fs::read_dir(backup.dir.parent().unwrap())
            .unwrap()
            .map(|entry| entry.unwrap().path())
            .find(|path| path.is_dir() && path != &backup.dir)
            .unwrap();
        let metadata = unreadable.join("operation.json");
        if let Some(contents) = contents {
            fs::write(&metadata, contents).unwrap();
        } else {
            fs::remove_file(&metadata).unwrap();
        }

        backup.reject(&["rollback"], "Cannot select the latest backup");
        assert_eq!(fs::read(&newer).unwrap(), b"new bar\n");
        assert!(unreadable.join("payloads/file-0.zst").is_file());
        match contents {
            Some(contents) => assert_eq!(fs::read(metadata).unwrap(), contents),
            None => assert!(!metadata.exists()),
        }
        sedx_isolated(&backup.root)
            .args(["rollback", &backup.id])
            .assert()
            .success();
        assert_eq!(fs::read(&backup.first).unwrap(), b"one foo\n");
        assert_eq!(fs::read(&backup.second).unwrap(), b"two foo\n");
        assert_eq!(fs::read(newer).unwrap(), b"new bar\n");
    }
}

#[cfg(unix)]
#[test]
fn rejects_links_before_edits_backups_or_script_output() {
    use std::os::unix::fs::symlink;
    let temp = TempDir::new().unwrap();
    let root = temp.path().canonicalize().unwrap();
    fs::create_dir(root.join("real")).unwrap();
    let target = write_file(&root, "real/file", "secret\n");
    let input = write_file(&root, "input", "safe\n");
    let links = [
        ("dir", "real"),
        ("link", "real/file"),
        ("dangling", "missing"),
    ];
    for (name, dest) in links {
        symlink(dest, root.join(name)).unwrap();
    }
    let reject = |args: &[&str], startup_expression: Option<&str>| {
        let result = sedx_isolated(&root)
            .current_dir(&root)
            .args(args)
            .write_stdin("safe\n")
            .assert()
            .failure()
            .stderr(predicate::str::contains("symlink"));
        if let Some(expression) = startup_expression {
            let report: Value = serde_json::from_slice(&result.get_output().stdout).unwrap();
            assert_eq!(
                report,
                serde_json::json!({"expression": expression, "files": []})
            );
        } else {
            result.stdout("");
        }
        assert_eq!(fs::read(&target).unwrap(), b"secret\n");
        assert_eq!(fs::read(&input).unwrap(), b"safe\n");
        for (name, dest) in links {
            assert_eq!(fs::read_link(root.join(name)).unwrap(), PathBuf::from(dest));
        }
        for name in ["real/new", "missing", "early", ".sedx/backups"] {
            assert!(!root.join(name).exists(), "{name} created for {args:?}");
        }
    };
    for path in ["link", "dir/file", "dir/../input", "dangling", "dir/new"] {
        for mode in ["--streaming", "--no-streaming"] {
            reject(&[mode, "s/.*/changed/", "input", path], None);
            reject(
                &[mode, "--no-backup", "--force", "s/.*/changed/", path],
                None,
            );
            reject(
                &[mode, "--dry-run", "--json", "s/.*/changed/", path],
                Some("s/.*/changed/"),
            );
        }
        for command in ["r", "R", "w", "W"] {
            let expr = format!("{{ {{ {command} {path}\n}} }}");
            reject(&[&expr, "input"], None);
            reject(&["--dry-run", "--json", &expr, "input"], Some(&expr));
            reject(&[&format!("{command} {path}")], None);
        }
    }
    reject(&["w early\n99{ { r link\n} }"], None);
    symlink("real/file", root.join("side;p ")).unwrap();
    symlink("real", root.join("dir;#")).unwrap();
    for command in ['r', 'R'] {
        for name in ["side;p ", "dir;#/file"] {
            let expression = format!("{command} {name}");
            reject(&[&expression], None);
            for mode in ["--streaming", "--no-streaming"] {
                reject(&[mode, &expression, "input"], None);
                reject(
                    &[mode, "--dry-run", "--json", &expression, "input"],
                    Some(&expression),
                );
            }
        }
    }
}

#[test]
fn safe_parent_paths_and_dry_run_writes() {
    let temp = TempDir::new().unwrap();
    let root = temp.path().canonicalize().unwrap();
    let work = root.join("work");
    fs::create_dir(&work).unwrap();
    let input = write_file(&root, "input", "safe\n");
    let out = write_file(&root, "out", "original\n");
    sedx_isolated(&root)
        .current_dir(&work)
        .args(["--dry-run", "w ../out\nW new", "../input"])
        .assert()
        .success();
    sedx_isolated(&root)
        .current_dir(&work)
        .args(["--dry-run", "W ../out\nw new"])
        .write_stdin("line\n")
        .assert()
        .success()
        .stdout("line\n");
    assert_eq!(fs::read(&out).unwrap(), b"original\n");
    assert!(!work.join("new").exists());
    sedx_isolated(&root)
        .current_dir(&work)
        .args(["{ s/safe/ok/;w ../out\n}", "../input"])
        .assert()
        .success();
    assert_eq!(fs::read(&out).unwrap(), b"ok\n");
    assert_eq!(fs::read(&input).unwrap(), b"ok\n");
    sedx_isolated(&root)
        .current_dir(&work)
        .arg("r ../out")
        .write_stdin("line\n")
        .assert()
        .success()
        .stdout("line\nok\n");
}

#[cfg(unix)]
#[test]
fn processors_reject_links_even_when_substituted_after_preview() {
    use sedx::{FileProcessor, Parser, RegexFlavor, StreamProcessor};
    use std::os::unix::fs::symlink;

    let temp = TempDir::new().unwrap();
    let root = temp.path().canonicalize().unwrap();
    let input = write_file(&root, "input", "same bytes\n");
    let target = write_file(&root, "target", "same bytes\n");
    let commands = Parser::new(RegexFlavor::PCRE)
        .parse("s/same/other/")
        .unwrap();
    let mut stream = StreamProcessor::new(commands.clone());
    let mut memory = FileProcessor::with_regex_flavor(commands, RegexFlavor::PCRE);
    let (_, prepared) = stream.prepare_file_rewrite(&input, |_| Ok(())).unwrap();
    fs::remove_file(&input).unwrap();
    symlink(&target, &input).unwrap();

    assert!(prepared.unwrap().apply(&input).is_err());
    assert!(stream.process_streaming_forced(&input).is_err());
    assert!(stream.prepare_file_rewrite(&input, |_| Ok(())).is_err());
    assert!(memory.process_file_with_context(&input).is_err());
    assert!(memory.apply_to_file(&input).is_err());
    assert_eq!(fs::read_link(&input).unwrap(), target);
    assert_eq!(fs::read(&target).unwrap(), b"same bytes\n");
}

#[cfg(unix)]
#[test]
fn confirmation_rechecks_the_whole_selection_before_backup() {
    use std::io::{BufRead, BufReader, Read, Write};
    use std::os::unix::fs::symlink;
    use std::process::{Command, Stdio};

    for mode in ["--streaming", "--no-streaming"] {
        let temp = TempDir::new().unwrap();
        let root = temp.path().canonicalize().unwrap();
        let first = write_file(&root, "first", "old\n");
        let second = write_file(&root, "second", "old\n");
        let target = write_file(&root, "target", "secret\n");
        let mut child = Command::new(env!("CARGO_BIN_EXE_sedx"))
            .env("SEDX_HOME", &root)
            .current_dir(&root)
            .args([
                mode,
                "--interactive",
                "--json",
                "s/old/new/",
                "first",
                "second",
            ])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        let mut stderr = BufReader::new(child.stderr.take().unwrap());
        let mut prompt = Vec::new();
        stderr.read_until(b']', &mut prompt).unwrap();
        assert!(String::from_utf8_lossy(&prompt).contains("[y/N]"));
        fs::remove_file(&second).unwrap();
        symlink(&target, &second).unwrap();
        child.stdin.take().unwrap().write_all(b"y\n").unwrap();
        let output = child.wait_with_output().unwrap();
        let mut error = String::new();
        stderr.read_to_string(&mut error).unwrap();
        assert!(!output.status.success());
        assert!(error.contains("symlink"), "{error}");
        assert!(!String::from_utf8_lossy(&output.stdout).contains("secret"));
        assert_eq!(fs::read(&first).unwrap(), b"old\n");
        assert_eq!(fs::read_link(&second).unwrap(), target);
        assert_eq!(fs::read(&target).unwrap(), b"secret\n");
        assert!(!root.join(".sedx/backups").exists());
    }
}

#[cfg(unix)]
#[test]
fn unsafe_store_modes_leave_inputs_archives_and_service_files_untouched() {
    use std::os::unix::fs::PermissionsExt;

    for (member, mode) in [
        ("", 0o777),
        ("", 0o770),
        ("", 0o702),
        ("archive", 0o770),
        ("metadata", 0o662),
        ("payload", 0o622),
        (".restore", 0o662),
        (".lock", 0o662),
        (".last-maintenance", 0o662),
    ] {
        let backup = Backup::new();
        let store = backup.dir.parent().unwrap();
        let config_path = backup.root.join(".sedx/config.toml");
        fs::remove_file(&config_path).unwrap();
        fs::remove_file(store.join(".lock")).unwrap();
        if member.starts_with('.') {
            fs::write(store.join(member), b"keep service file").unwrap();
        }
        let unsafe_path = match member {
            "" => store.to_path_buf(),
            "archive" => backup.dir.clone(),
            "metadata" => backup.dir.join("operation.json"),
            "payload" => backup.payload(0),
            name => store.join(name),
        };
        fs::set_permissions(&unsafe_path, fs::Permissions::from_mode(mode)).unwrap();
        let before = backup_store_state(store);

        let commands = [
            vec!["status"],
            vec!["backup", "status"],
            vec!["history"],
            vec!["backup", "list"],
            vec!["backup", "show", &backup.id],
            vec!["rollback"],
            vec!["rollback", &backup.id, "--allow-legacy"],
            vec!["backup", "restore", &backup.id, "--allow-legacy"],
            vec!["backup", "remove", &backup.id, "--force"],
            vec!["backup", "prune", "--force", "--keep=0"],
            vec![
                "backup",
                "maintenance",
                "--state-dir",
                backup.root.to_str().unwrap(),
            ],
            vec!["-B", "s/bar/baz/", backup.first.to_str().unwrap()],
        ];

        for args in commands {
            sedx_isolated(&backup.root)
                .args(["--backup-dir", store.to_str().unwrap()])
                .args(&args)
                .assert()
                .code(1)
                .stderr(predicate::str::contains("Untrusted backup store path"))
                .stderr(predicate::str::contains(unsafe_path.to_str().unwrap()));
            assert_eq!(backup_store_state(store), before, "{member}, {args:?}");
            assert!(!config_path.exists(), "{member}, {args:?}");
            assert_eq!(fs::read(&backup.first).unwrap(), b"one bar\n");
            assert_eq!(fs::read(&backup.second).unwrap(), b"two bar\n");
        }
    }
}

#[cfg(unix)]
#[test]
fn recovers_verified_copies_with_a_fresh_home_after_config_trust_failure() {
    use std::os::unix::fs::PermissionsExt;

    for (unsafe_member, mode) in [(".sedx", 0o777), (".sedx/config.toml", 0o666)] {
        for legacy in [false, true] {
            let backup = Backup::new();
            let recovery_home = TempDir::new_in(&backup.root).unwrap();
            let recovery_store = TempDir::new_in(&backup.root).unwrap();
            let copy = recovery_store.path().join(&backup.id);
            fs::create_dir(&copy).unwrap();
            let inputs = if legacy {
                [
                    write_file(&backup.root, "alpha.txt", "one bar\n"),
                    write_file(&backup.root, "beta.txt", "two bar\n"),
                ]
            } else {
                [backup.first.clone(), backup.second.clone()]
            };
            let expected: [&[u8]; 2] = if legacy {
                let mut metadata: Value =
                    serde_json::from_str(include_str!("fixtures/backup-pre-port/operation.json"))
                        .unwrap();
                metadata["id"] = Value::from(backup.id.as_str());
                for (i, (name, gzip)) in [
                    (
                        "alpha.txt.gz",
                        include_bytes!("fixtures/backup-pre-port/alpha.txt.gz").as_slice(),
                    ),
                    (
                        "beta.txt.gz",
                        include_bytes!("fixtures/backup-pre-port/beta.txt.gz").as_slice(),
                    ),
                ]
                .into_iter()
                .enumerate()
                {
                    fs::write(copy.join(name), gzip).unwrap();
                    metadata["files"][i]["original_path"] =
                        serde_json::to_value(&inputs[i]).unwrap();
                    metadata["files"][i]["backup_path"] = Value::from(name);
                }
                fs::write(
                    copy.join("operation.json"),
                    serde_json::to_vec(&metadata).unwrap(),
                )
                .unwrap();
                [b"one foo\r\n", b"two foo"]
            } else {
                for source in [
                    backup.dir.join("operation.json"),
                    backup.payload(0),
                    backup.payload(1),
                ] {
                    let destination = copy.join(source.strip_prefix(&backup.dir).unwrap());
                    fs::create_dir_all(destination.parent().unwrap()).unwrap();
                    fs::copy(source, destination).unwrap();
                }
                [b"one foo\n", b"two foo\n"]
            };

            let unsafe_path = backup.root.join(unsafe_member);
            fs::set_permissions(&unsafe_path, fs::Permissions::from_mode(mode)).unwrap();
            let old_state = backup_store_state(&backup.root.join(".sedx"));
            let recovery_state = backup_store_state(recovery_store.path());
            let show = ["backup", "show", &backup.id];
            let mut restore = vec!["backup", "restore", &backup.id];
            if legacy {
                restore.push("--allow-legacy");
            }
            let store = ["--backup-dir", recovery_store.path().to_str().unwrap()];
            for args in [&["status"][..], &show, &restore] {
                sedx_isolated(&backup.root)
                    .args(store)
                    .args(args)
                    .assert()
                    .code(1)
                    .stderr(predicate::str::contains("Cannot use SedX configuration at"))
                    .stderr(predicate::str::contains(unsafe_path.to_str().unwrap()))
                    .stderr(predicate::str::contains("set SEDX_HOME"));
                assert_eq!(backup_store_state(&backup.root.join(".sedx")), old_state);
                assert_eq!(backup_store_state(recovery_store.path()), recovery_state);
                assert_eq!(fs::read(&inputs[0]).unwrap(), b"one bar\n");
                assert_eq!(fs::read(&inputs[1]).unwrap(), b"two bar\n");
            }
            for args in [&["status"][..], &show, &restore] {
                sedx_isolated(recovery_home.path())
                    .args(store)
                    .args(args)
                    .assert()
                    .success();
            }
            assert_eq!(fs::read(&inputs[0]).unwrap(), expected[0]);
            assert_eq!(fs::read(&inputs[1]).unwrap(), expected[1]);
            assert_eq!(backup_store_state(&backup.root.join(".sedx")), old_state);
            assert!(!copy.exists());
        }
    }
}

#[cfg(unix)]
fn backup_store_state(store: &std::path::Path) -> Vec<(PathBuf, u32, Vec<u8>)> {
    use std::os::unix::fs::PermissionsExt;

    let mut result = Vec::new();
    let mut todo = vec![store.to_owned()];
    while let Some(path) = todo.pop() {
        let metadata = fs::symlink_metadata(&path).unwrap();
        let bytes = if metadata.is_dir() {
            todo.extend(
                fs::read_dir(&path)
                    .unwrap()
                    .map(|entry| entry.unwrap().path()),
            );
            Vec::new()
        } else {
            fs::read(&path).unwrap()
        };
        result.push((path, metadata.permissions().mode(), bytes));
    }
    result.sort();
    result
}

#[cfg(unix)]
#[test]
fn backup_store_rejects_replaceable_parents_and_accepts_trusted_custom_modes() {
    use std::os::unix::fs::{PermissionsExt, symlink};

    let home = TempDir::new().unwrap();
    let home = home.path().canonicalize().unwrap();
    let parent = home.join("parent");
    let store = parent.join("store");
    fs::create_dir_all(&store).unwrap();
    fs::create_dir(home.join(".sedx")).unwrap();
    fs::write(
        home.join(".sedx/config.toml"),
        format!("[backup]\nbackup_dir = {:?}\n", store.to_str().unwrap()),
    )
    .unwrap();
    let input = write_file(&home, "input", "before\n");
    fs::set_permissions(&parent, fs::Permissions::from_mode(0o777)).unwrap();
    sedx_isolated(&home)
        .arg("rollback")
        .assert()
        .code(1)
        .stderr(predicate::str::contains(parent.to_str().unwrap()));
    assert_eq!(fs::read_dir(&store).unwrap().count(), 0);

    fs::set_permissions(&parent, fs::Permissions::from_mode(0o755)).unwrap();
    let alias = home.join("alias");
    symlink(&parent, &alias).unwrap();
    sedx_isolated(&home)
        .args([
            "--backup-dir",
            alias.join("store").to_str().unwrap(),
            "status",
        ])
        .assert()
        .code(1)
        .stderr(predicate::str::contains("directory without symlinks"));
    assert_eq!(fs::read_dir(&store).unwrap().count(), 0);

    for mode in [0o700, 0o750, 0o755] {
        fs::set_permissions(&store, fs::Permissions::from_mode(mode)).unwrap();
        sedx_isolated(&home)
            .args(["-B", "s/before/after/"])
            .arg(&input)
            .assert()
            .success();
        sedx_isolated(&home)
            .args(["backup", "list"])
            .assert()
            .success();
        sedx_isolated(&home).arg("rollback").assert().success();
        assert_eq!(fs::read(&input).unwrap(), b"before\n");
        assert_eq!(
            fs::metadata(&store).unwrap().permissions().mode() & 0o777,
            mode
        );
    }
}

#[cfg(target_os = "linux")]
#[test]
fn restore_rechecks_store_permissions_after_waiting_for_the_lock() {
    use fs2::FileExt;
    use std::os::unix::fs::PermissionsExt;
    use std::process::{Command, Stdio};
    use std::time::{Duration, Instant};

    let backup = Backup::new();
    let store = backup.dir.parent().unwrap();
    let lock_path = store.join(".lock");
    let lock = fs::OpenOptions::new().write(true).open(&lock_path).unwrap();
    FileExt::lock_exclusive(&lock).unwrap();

    let mut child = Command::new(env!("CARGO_BIN_EXE_sedx"))
        .env("SEDX_HOME", &backup.root)
        .args(["rollback", &backup.id])
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let fd_dir = format!("/proc/{}/fd", child.id());
    let deadline = Instant::now() + Duration::from_secs(5);
    while !fs::read_dir(&fd_dir).is_ok_and(|fds| {
        fds.filter_map(Result::ok)
            .any(|fd| fs::read_link(fd.path()).is_ok_and(|path| path == lock_path))
    }) {
        if Instant::now() >= deadline || child.try_wait().unwrap().is_some() {
            let _ = child.kill();
            let output = child.wait_with_output().unwrap();
            panic!("restore did not wait for the store lock: {output:?}");
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    fs::set_permissions(store, fs::Permissions::from_mode(0o777)).unwrap();
    let before = backup_store_state(store);
    drop(lock);
    let output = child.wait_with_output().unwrap();
    assert_eq!(output.status.code(), Some(1), "{output:?}");
    assert!(String::from_utf8_lossy(&output.stderr).contains("Untrusted backup store path"));
    assert_eq!(backup_store_state(store), before);
    assert_eq!(fs::read(&backup.first).unwrap(), b"one bar\n");
    assert_eq!(fs::read(&backup.second).unwrap(), b"two bar\n");
}

#[cfg(target_os = "macos")]
#[test]
fn backup_store_rejects_macos_acl_grants_outside_mode_bits() {
    use std::os::unix::fs::PermissionsExt;
    use std::process::Command;

    let home = TempDir::new().unwrap();
    let store = home.path().canonicalize().unwrap().join("store");
    fs::create_dir(&store).unwrap();
    fs::set_permissions(&store, fs::Permissions::from_mode(0o700)).unwrap();
    let result = Command::new("/bin/chmod")
        .args(["+a", "everyone allow add_file"])
        .arg(&store)
        .output()
        .unwrap();
    assert!(result.status.success(), "{result:?}");
    assert_eq!(
        fs::metadata(&store).unwrap().permissions().mode() & 0o777,
        0o700
    );
    sedx_isolated(home.path())
        .args(["--backup-dir", store.to_str().unwrap(), "status"])
        .assert()
        .code(1)
        .stderr(predicate::str::contains("Extended ACL grants write access"));
    assert_eq!(fs::read_dir(store).unwrap().count(), 0);
}

#[cfg(not(unix))]
#[test]
fn backup_store_refuses_when_access_cannot_be_verified() {
    let home = TempDir::new().unwrap();
    let store = home.path().join("store");
    fs::create_dir(&store).unwrap();
    let input = write_file(home.path(), "input", "before\n");
    for args in [
        vec!["status"],
        vec!["rollback"],
        vec!["backup", "restore", "legacy", "--allow-legacy"],
        vec!["backup", "prune", "--force"],
        vec!["-B", "s/before/after/", input.to_str().unwrap()],
    ] {
        sedx_isolated(home.path())
            .args(["--backup-dir", store.to_str().unwrap()])
            .args(args)
            .assert()
            .code(1)
            .stderr(predicate::str::contains(
                "Cannot verify ownership and write access",
            ));
        assert_eq!(fs::read_dir(&store).unwrap().count(), 0);
        assert_eq!(fs::read(&input).unwrap(), b"before\n");
    }
}

#[cfg(unix)]
#[test]
fn permissive_umask_does_not_make_new_backups_untrusted() {
    use std::os::unix::process::CommandExt;
    use std::process::Command;

    let home = TempDir::new().unwrap();
    let input = write_file(home.path(), "input", "before\n");
    let mut command = Command::new(env!("CARGO_BIN_EXE_sedx"));
    command
        .env("SEDX_HOME", home.path())
        .args(["-B", "s/before/after/"])
        .arg(&input);
    // SAFETY: umask is async-signal-safe and is changed only in the child.
    unsafe {
        command.pre_exec(|| {
            libc::umask(0);
            Ok(())
        });
    }
    let output = command.output().unwrap();
    assert!(output.status.success(), "{output:?}");
    assert_eq!(fs::read(&input).unwrap(), b"after\n");
    sedx_isolated(home.path())
        .arg("rollback")
        .assert()
        .success();
    assert_eq!(fs::read(&input).unwrap(), b"before\n");
}

#[test]
fn missing_script_read_sources_are_empty_with_or_without_a_trailing_separator() {
    let temp = TempDir::new().unwrap();
    let root = temp.path().canonicalize().unwrap();
    fs::create_dir(root.join("dir")).unwrap();
    let input = write_file(&root, "input", "x\n");
    let other = write_file(&root, "other", "x\n");
    for command in ["r", "R"] {
        for source in ["missing", "missing/", "dir/missing", "dir/missing/"] {
            let script = format!("{command} {source}");
            let run = || {
                let mut cmd = sedx_isolated(&root);
                cmd.current_dir(&root).env("LC_ALL", "C");
                cmd
            };
            run()
                .args(["-B", &script])
                .write_stdin("x\n")
                .assert()
                .success()
                .stdout("x\n")
                .stderr("");
            for (flags, operands) in [
                (vec!["--streaming"], vec![&input]),
                (vec!["--no-streaming"], vec![&input]),
                (vec!["--streaming", "--dry-run"], vec![&input]),
                (vec!["--no-streaming", "--dry-run"], vec![&input]),
                (vec!["--jobs", "2"], vec![&input, &other]),
            ] {
                let output = run()
                    .args(["-B", "--json"])
                    .args(&flags)
                    .arg(&script)
                    .args(operands)
                    .assert()
                    .success()
                    .stderr("");
                let json: Value = serde_json::from_slice(&output.get_output().stdout).unwrap();
                let files = json["files"].as_array().unwrap();
                assert_eq!(files.len(), if flags.contains(&"--jobs") { 2 } else { 1 });
                assert!(files.iter().all(|file| file["summary"]["total"] == 0));
                assert_eq!(fs::read(&input).unwrap(), b"x\n");
                assert_eq!(fs::read(&other).unwrap(), b"x\n");
            }
        }
    }
}

#[test]
fn missing_input_operands_preserve_batch_behavior_with_trailing_separators() {
    let temp = TempDir::new().unwrap();
    let root = temp.path().canonicalize().unwrap();
    fs::create_dir(root.join("dir")).unwrap();
    let input = root.join("input");
    let other = root.join("other");
    for mode in ["--streaming", "--no-streaming"] {
        for missing in [
            "missing",
            "missing/",
            "dir/missing",
            "dir/missing/",
            "absent/missing",
            "absent/missing/",
        ] {
            for operands in [
                [missing, "input", "other"],
                ["input", missing, "other"],
                ["input", "other", missing],
            ] {
                for flags in [&[][..], &["--dry-run"][..], &["--jobs", "2"][..]] {
                    fs::write(&input, b"x\n").unwrap();
                    fs::write(&other, b"x\n").unwrap();
                    let parallel = flags.contains(&"--jobs");
                    let output = sedx_isolated(&root)
                        .current_dir(&root)
                        .env("LC_ALL", "C")
                        .args(["-B", "--json", mode])
                        .args(flags)
                        // GNU sed -i returns 2 and edits the remaining files.
                        .arg("s/x/y/")
                        .args(operands)
                        .assert()
                        .code(if parallel { 1 } else { 2 })
                        .stderr(predicate::str::contains(format!(
                            "File not found: '{missing}'"
                        )));
                    let json: Value = serde_json::from_slice(&output.get_output().stdout).unwrap();
                    let paths: Vec<_> = json["files"]
                        .as_array()
                        .unwrap()
                        .iter()
                        .map(|report| report["path"].as_str().unwrap())
                        .collect();
                    if parallel {
                        assert!(paths.is_empty());
                    } else {
                        assert_eq!(paths, [input.to_str().unwrap(), other.to_str().unwrap()]);
                    }
                    let expected = if flags.is_empty() { b"y\n" } else { b"x\n" };
                    assert_eq!(fs::read(&input).unwrap(), expected);
                    assert_eq!(fs::read(&other).unwrap(), expected);
                }
            }
        }
    }
}

#[cfg(unix)]
#[test]
fn trailing_separator_on_input_operand_rejects_directories_and_links() {
    let temp = TempDir::new().unwrap();
    let root = temp.path().canonicalize().unwrap();
    fs::create_dir(root.join("dir")).unwrap();
    std::os::unix::fs::symlink("dir", root.join("link")).unwrap();
    std::os::unix::fs::symlink("absent", root.join("dangling")).unwrap();
    let input = write_file(&root, "input", "x\n");
    for mode in ["--streaming", "--no-streaming"] {
        for (operand, diagnostic) in [
            ("dir/", "Is a directory"),
            ("link/", "Expected a directory without symlinks"),
            ("dangling/", "Expected a directory without symlinks"),
        ] {
            let result = sedx_isolated(&root)
                .current_dir(&root)
                .env("LC_ALL", "C")
                .args(["-B", "--json", mode, "s/x/y/", operand, "input"])
                .assert()
                .code(1)
                .stderr(predicate::str::contains(diagnostic));
            let report: Value = serde_json::from_slice(&result.get_output().stdout).unwrap();
            assert_eq!(
                report,
                serde_json::json!({"expression": "s/x/y/", "files": []})
            );
            assert_eq!(fs::read(&input).unwrap(), b"x\n");
        }
    }
}

#[cfg(unix)]
#[test]
fn trailing_separator_on_script_read_source_preserves_directory_and_link_rejection() {
    let temp = TempDir::new().unwrap();
    let root = temp.path().canonicalize().unwrap();
    fs::create_dir(root.join("dir")).unwrap();
    std::os::unix::fs::symlink("dir", root.join("link")).unwrap();
    std::os::unix::fs::symlink("absent", root.join("dangling")).unwrap();
    for command in ["r", "R"] {
        for (source, message) in [
            ("dir/", "Is a directory"),
            ("link/", "Expected a directory without symlinks"),
            ("dangling/", "Expected a directory without symlinks"),
        ] {
            sedx_isolated(&root)
                .current_dir(&root)
                .args(["-B", &format!("{command} {source}")])
                .write_stdin("x\n")
                .assert()
                .code(1)
                .stdout("")
                .stderr(predicate::str::contains(message));
        }
    }
}

#[cfg(target_os = "linux")]
fn run_with_open_file_limit(
    program: &mut std::process::Command,
) -> std::io::Result<std::process::Output> {
    use std::os::unix::process::CommandExt;
    // SAFETY: The child hook only calls setrlimit and retrieves errno on failure.
    unsafe {
        program.pre_exec(|| {
            let limit = libc::rlimit {
                rlim_cur: 64,
                rlim_max: 64,
            };
            if libc::setrlimit(libc::RLIMIT_NOFILE, &limit) == 0 {
                Ok(())
            } else {
                Err(std::io::Error::last_os_error())
            }
        });
    }
    program.output()
}

#[cfg(target_os = "linux")]
#[test]
fn deep_paths_with_parent_steps_stay_within_the_open_file_limit() -> anyhow::Result<()> {
    use std::os::unix::fs::symlink;
    use std::process::Command;

    let temp = TempDir::new()?;
    let root = temp.path();
    let deep = "d/".repeat(80);
    fs::create_dir_all(root.join(&deep))?;
    let parent = root.join("d/".repeat(79));
    let path = format!("{deep}../file");
    let file = parent.join("file");
    let input = root.join("input");
    let command = |mode: &str| {
        let mut command = Command::new(env!("CARGO_BIN_EXE_sedx"));
        command
            .current_dir(root)
            .env("LC_ALL", "C")
            .env("SEDX_HOME", root.join("state"))
            .env("TMPDIR", root)
            .args(["-B", "--json", mode]);
        command
    };

    for mode in ["--streaming", "--no-streaming"] {
        for options in [&[][..], &["--jobs", "2"], &["--dry-run"]] {
            fs::write(&file, b"x\n")?;
            let result =
                run_with_open_file_limit(command(mode).args(options).args(["s/x/y/", &path]))?;
            assert!(
                result.status.success() && result.stderr.is_empty(),
                "{result:?}"
            );
            let report: Value = serde_json::from_slice(&result.stdout)?;
            assert_eq!(report["files"].as_array().unwrap().len(), 1);
            let expected = if options == ["--dry-run"] {
                b"x\n"
            } else {
                b"y\n"
            };
            assert_eq!(fs::read(&file)?, expected);
            assert_eq!(fs::read_dir(&parent)?.count(), 2);
        }

        // Return all the way to the start, then descend again.
        let round_trip = format!("{deep}{}{path}", "../".repeat(80));
        for operation in ["r", "R", "w"] {
            if operation == "w" {
                fs::remove_file(&file)?;
            } else {
                fs::write(&file, b"aux\n")?;
            }
            fs::write(&input, b"x\n")?;
            let script = format!("{operation} {round_trip}");
            let result = run_with_open_file_limit(command(mode).args([&script, "input"]))?;
            assert!(
                result.status.success() && result.stderr.is_empty(),
                "{result:?}"
            );
            let (expected_input, expected_file): (&[u8], &[u8]) = if operation == "w" {
                (b"x\n", b"x\n")
            } else {
                (b"x\naux\n", b"aux\n")
            };
            assert_eq!(fs::read(&input)?, expected_input);
            assert_eq!(fs::read(&file)?, expected_file);
        }

        let link = parent.join("link");
        symlink("d", &link)?;
        let link_path = format!("{}link/../file", "d/".repeat(79));
        let result = run_with_open_file_limit(command(mode).args(["s/x/y/", &link_path]))?;
        assert_eq!(result.status.code(), Some(1), "{result:?}");
        assert_eq!(fs::read(&file)?, b"x\n");
        fs::remove_file(link)?;
        assert_eq!(fs::read_dir(&parent)?.count(), 2);
    }
    Ok(())
}

#[cfg(target_os = "linux")]
#[test]
fn batches_across_many_parents_stay_within_the_open_file_limit() -> anyhow::Result<()> {
    use std::process::Command;

    let temp = TempDir::new()?;
    let root = temp.path();
    let inputs = (0..80)
        .map(|index| {
            let parent = root.join(format!("dir-{index}"));
            fs::create_dir(&parent)?;
            Ok(parent.join("input"))
        })
        .collect::<std::io::Result<Vec<_>>>()?;

    for mode in ["--streaming", "--no-streaming"] {
        for parallel in [false, true] {
            for backup in [false, true] {
                for input in &inputs {
                    fs::write(input, b"x\nkeep")?;
                }
                let mut command = Command::new(env!("CARGO_BIN_EXE_sedx"));
                command
                    .env("LC_ALL", "C")
                    .env("SEDX_HOME", root.join("state"))
                    .env("TMPDIR", root)
                    .args(["-B", "--json", mode]);
                if parallel {
                    command.args(["--jobs", "2"]);
                }
                if !backup {
                    command.args(["--no-backup", "--force"]);
                }
                command.arg("s/x/y/").args(&inputs);
                let result = run_with_open_file_limit(&mut command)?;
                assert!(
                    result.status.success() && result.stderr.is_empty(),
                    "{command:?}: {result:?}"
                );
                let report: Value = serde_json::from_slice(&result.stdout)?;
                assert_eq!(report["files"].as_array().unwrap().len(), inputs.len());
                for input in &inputs {
                    assert_eq!(fs::read(input)?, b"y\nkeep");
                    assert_eq!(fs::read_dir(input.parent().unwrap())?.count(), 1);
                }
            }
        }
    }

    // Backup validation fails after preparation and before the first edit.
    let bad_store = root.join("bad-store");
    fs::write(&bad_store, b"regular file")?;
    for mode in ["--streaming", "--no-streaming"] {
        let result = run_with_open_file_limit(
            Command::new(env!("CARGO_BIN_EXE_sedx"))
                .env("LC_ALL", "C")
                .env("SEDX_HOME", root.join("state"))
                .env("TMPDIR", root)
                .args(["-B", "--json", mode, "--jobs", "2", "--backup-dir"])
                .arg(&bad_store)
                .arg("s/y/z/")
                .args(&inputs),
        )?;
        assert_eq!(result.status.code(), Some(1), "{result:?}");
        let stderr = String::from_utf8_lossy(&result.stderr);
        assert!(stderr.contains("bad-store"), "{stderr}");
        let report: Value = serde_json::from_slice(&result.stdout)?;
        assert_eq!(report["files"], serde_json::json!([]));
        for input in &inputs {
            assert_eq!(fs::read(input)?, b"y\nkeep");
            assert_eq!(fs::read_dir(input.parent().unwrap())?.count(), 1);
        }
    }
    assert!(fs::read_dir(root)?.all(|entry| {
        !entry
            .unwrap()
            .file_name()
            .to_string_lossy()
            .starts_with(".sedx-")
    }));
    Ok(())
}
