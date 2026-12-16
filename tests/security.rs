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
    backup.reject(&["rollback", &backup.id], "outside the operation directory");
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
    backup.reject(&["rollback", &backup.id], "referenced more than once");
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
    let reject = |args: &[&str]| {
        sedx_isolated(&root)
            .current_dir(&root)
            .args(args)
            .write_stdin("safe\n")
            .assert()
            .failure()
            .stderr(predicate::str::contains("symlink"))
            .stdout("");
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
            reject(&[mode, "s/.*/changed/", "input", path]);
            reject(&[mode, "--no-backup", "--force", "s/.*/changed/", path]);
            reject(&[mode, "--dry-run", "--json", "s/.*/changed/", path]);
        }
        for command in ["r", "R", "w", "W"] {
            let expr = format!("{{ {{ {command} {path}\n}} }}");
            reject(&[&expr, "input"]);
            reject(&["--dry-run", "--json", &expr, "input"]);
            reject(&[&format!("{command} {path}")]);
        }
    }
    reject(&["w early\n99{ { r link } }"]);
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
