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
        let dir = fs::read_dir(root.join(".sedx/backups"))
            .unwrap()
            .next()
            .unwrap()
            .unwrap()
            .path();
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
        "Gzip backup does not match the recorded destination",
    );
    backup.save_metadata(&backup.metadata);
    backup.restore();
}

#[test]
fn backup_restore_rejects_corrupt_or_swapped_gzip_before_writing() {
    let backup = Backup::new();
    let first = fs::read(backup.payload(0)).unwrap();
    let second = fs::read(backup.payload(1)).unwrap();
    fs::write(backup.payload(1), &second[..second.len() - 3]).unwrap();
    backup.reject(&["rollback", &backup.id], "Failed to prepare restore");
    fs::write(backup.payload(1), first).unwrap();
    backup.reject(
        &["backup", "restore", &backup.id],
        "Gzip backup does not match",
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
    let backup = Backup::new();
    let older = write_file(&backup.root, "older.txt", "old foo\n");
    sedx_isolated(&backup.root)
        .arg("s/foo/bar/")
        .arg(&older)
        .assert()
        .success();

    let id = "unreadable-archive";
    let unreadable = backup.dir.parent().unwrap().join(id);
    fs::create_dir(&unreadable).unwrap();
    fs::write(unreadable.join("operation.json"), "{").unwrap();
    backup.reject(&["rollback"], "Cannot select the latest backup");
    assert_eq!(fs::read(older).unwrap(), b"old bar\n");
    assert_eq!(fs::read(unreadable.join("operation.json")).unwrap(), b"{");
    backup.restore();
}
