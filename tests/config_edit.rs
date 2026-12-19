#![cfg(unix)]

use assert_cmd::Command;
use std::fs;
use std::os::unix::fs::{MetadataExt, PermissionsExt, symlink};
use std::path::PathBuf;
use std::process::Output;
use tempfile::TempDir;

const VALID: &[u8] =
    b"# keep this comment\r\n[backup]\r\nkeep_days = 3\r\nmax_disk_usage_percent = 75";
const SUCCESS: &str = "Configuration validated successfully";

struct Fixture {
    home: TempDir,
    config: PathBuf,
}

impl Fixture {
    fn new(contents: Option<&[u8]>) -> Self {
        let home = tempfile::tempdir().unwrap();
        let directory = home.path().join(".sedx");
        fs::create_dir(&directory).unwrap();
        let config = directory.join("config.toml");
        if let Some(contents) = contents {
            fs::write(&config, contents).unwrap();
            fs::set_permissions(&config, fs::Permissions::from_mode(0o640)).unwrap();
        }
        Self { home, config }
    }

    fn command(&self) -> Command {
        let mut command = Command::new(env!("CARGO_BIN_EXE_sedx"));
        command
            .arg("config")
            .env("SEDX_HOME", self.home.path())
            .timeout(std::time::Duration::from_secs(10));
        command
    }

    fn run(&self, editor: &str) -> Output {
        self.command().env("EDITOR", editor).output().unwrap()
    }

    fn edit(&self, commands: &str) -> Output {
        let editor = self.home.path().join("test-editor");
        fs::write(&editor, format!("#!/bin/sh\nset -eu\n{commands}\n")).unwrap();
        fs::set_permissions(&editor, fs::Permissions::from_mode(0o700)).unwrap();
        self.run(editor.to_str().unwrap())
    }

    fn assert_clean(&self) {
        for entry in fs::read_dir(self.config.parent().unwrap()).unwrap() {
            let name = entry.unwrap().file_name();
            assert!(name == "config.toml" || name == ".config.lock", "{name:?}");
        }
    }

    fn assert_failed(&self, output: Output, diagnostic: &str) {
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert_eq!(output.status.code(), Some(1), "{output:?}");
        assert!(!String::from_utf8_lossy(&output.stdout).contains(SUCCESS));
        assert!(stderr.contains(diagnostic), "{stderr}");
        self.assert_clean();
    }
}

fn assert_success(output: Output) {
    assert!(output.status.success(), "{output:?}");
    assert!(String::from_utf8_lossy(&output.stdout).contains(SUCCESS));
    assert!(output.stderr.is_empty(), "{output:?}");
}

#[test]
fn missing_config_creates_private_commented_template() {
    let fixture = Fixture::new(None);
    assert_success(fixture.run("true"));
    let text = fs::read_to_string(&fixture.config).unwrap();
    assert!(text.starts_with("# SedX Configuration File\n"));
    assert_eq!(fs::metadata(&fixture.config).unwrap().mode() & 0o777, 0o600);
    fixture.assert_clean();
}

#[test]
fn valid_configs_keep_exact_bytes_permissions_and_inode_on_noop() {
    for content in [
        VALID,
        b"[backup]\nkeep_days = 5\n[processing]\ndebug = false\n[compatibility]\nmode = 'ere'\n",
    ] {
        let fixture = Fixture::new(Some(content));
        let before = fs::metadata(&fixture.config).unwrap();
        assert_success(fixture.run("true"));
        assert_eq!(fs::read(&fixture.config).unwrap(), content);
        let after = fs::metadata(&fixture.config).unwrap();
        assert_eq!(after.ino(), before.ino());
        assert_eq!(after.mode(), before.mode());
        fixture.assert_clean();
    }
}

#[test]
fn edited_draft_enforces_inclusive_config_size_limit() {
    let fixture = Fixture::new(Some(VALID));
    let replacement = fixture.home.path().join("replacement.toml");
    let editor = r#"cp "${SEDX_HOME}/replacement.toml" "$1""#;
    let limit = 1024 * 1024;
    let mut contents = b"[backup]\nkeep_days = 7\n".to_vec();
    contents.resize(limit + 1, b' ');
    fs::write(&replacement, &contents).unwrap();
    fixture.assert_failed(fixture.edit(editor), "1048576 bytes");
    assert_eq!(fs::read(&fixture.config).unwrap(), VALID);

    contents.truncate(limit);
    fs::write(&replacement, &contents).unwrap();
    assert_success(fixture.edit(editor));
    assert_eq!(fs::read(&fixture.config).unwrap(), contents);
    fixture.assert_clean();
}

#[test]
fn malformed_config_survives_noop_and_can_be_repaired() {
    let fixture = Fixture::new(Some(b"broken = ["));
    fixture.assert_failed(fixture.run("true"), "TOML parse error");
    assert_eq!(fs::read(&fixture.config).unwrap(), b"broken = [");

    let broken = b"[backup]\nbackup_dir = '/custom/backups'\nkeep_days = 3\nbroken = [";
    fs::write(&fixture.config, broken).unwrap();
    let before = fs::metadata(&fixture.config).unwrap();
    assert_success(fixture.edit(
        r#"grep -qx 'broken = \[' "$1"
grep -qx "backup_dir = '/custom/backups'" "$1"
grep -qx 'keep_days = 3' "$1"
head -n 3 "$1" > "$1.new"
mv "$1.new" "$1""#,
    ));
    assert_eq!(
        fs::read(&fixture.config).unwrap(),
        &broken[..broken.len() - b"broken = [".len()]
    );
    let after = fs::metadata(&fixture.config).unwrap();
    assert_ne!(after.ino(), before.ino());
    assert_eq!(after.mode(), before.mode());
    fixture.assert_clean();
}

#[test]
fn validation_and_editor_failures_preserve_live_config_and_discard_draft() {
    let fixture = Fixture::new(Some(VALID));
    fixture.assert_failed(
        fixture.run("/nonexistent/sedx-editor"),
        "Failed to open editor",
    );
    for (editor, diagnostic) in [
        (r#"exit 2"#, "Editor exited with failure status"),
        (
            r#"printf 'broken = [' > "$1"; exit 7"#,
            "Editor exited with failure status",
        ),
        (r#"printf 'broken = [' > "$1""#, "TOML parse error"),
        (
            r#"printf '[backup]\nmax_disk_usage_percent = 101\n' > "$1""#,
            "Invalid max_disk_usage_percent",
        ),
        (r#"printf '\377' > "$1""#, "UTF-8"),
        (r#"rm "$1""#, "Editor removed"),
        (
            r#"rm "$1"; ln -s "$SEDX_HOME/.sedx/config.toml" "$1""#,
            "without symlinks",
        ),
    ] {
        fixture.assert_failed(fixture.edit(editor), diagnostic);
        assert_eq!(fs::read(&fixture.config).unwrap(), VALID);
    }
    let missing = Fixture::new(None);
    missing.assert_failed(missing.run("false"), "Editor exited with failure status");
    assert!(!missing.config.exists());
}

#[test]
fn unsafe_inputs_are_rejected_before_launching_editor() {
    let fixture = Fixture::new(Some(b"\xff"));
    let editor = r#"touch "$SEDX_HOME/launched""#;
    fixture.assert_failed(fixture.edit(editor), "UTF-8");
    assert_eq!(fs::read(&fixture.config).unwrap(), b"\xff");
    fs::remove_file(&fixture.config).unwrap();
    let outside = fixture.home.path().join("outside");
    fs::write(&outside, VALID).unwrap();
    symlink(&outside, &fixture.config).unwrap();
    fixture.assert_failed(fixture.edit(editor), "without symlinks");
    assert_eq!(fs::read(&outside).unwrap(), VALID);
    fs::remove_file(&fixture.config).unwrap();
    assert!(
        std::process::Command::new("mkfifo")
            .arg(&fixture.config)
            .status()
            .unwrap()
            .success()
    );
    fixture.assert_failed(fixture.edit(editor), "regular file");
    fixture.assert_failed(
        fixture.command().arg("--show").output().unwrap(),
        "regular file",
    );
    assert!(!fixture.home.path().join("launched").exists());

    let fixture = Fixture::new(Some(VALID));
    let directory = fixture.config.parent().unwrap();
    let moved = fixture.home.path().join("moved");
    fs::rename(directory, &moved).unwrap();
    symlink(&moved, directory).unwrap();
    fixture.assert_failed(fixture.edit(editor), "without symlinks");
    assert!(!fixture.home.path().join("launched").exists());
    assert_eq!(fs::read(moved.join("config.toml")).unwrap(), VALID);
}

#[test]
fn concurrent_create_and_update_win_over_the_editor_draft() {
    for content in [None, Some(VALID)] {
        let fixture = Fixture::new(content);
        fixture.assert_failed(
            fixture.edit(
                r#"printf '[backup]\nkeep_days = 8\n' > "$1"
printf '[backup]\nkeep_days = 9\n' > "$SEDX_HOME/.sedx/config.toml""#,
            ),
            "Configuration changed during editing",
        );
        assert_eq!(
            fs::read(&fixture.config).unwrap(),
            b"[backup]\nkeep_days = 9\n"
        );
    }
}

const CHANGE_DAYS: &str = r#"printf '[backup]\nkeep_days = 4\n' > "$1""#;
const CHANGED_DAYS: &[u8] = b"[backup]\nkeep_days = 4\n";

#[test]
fn replacement_preserves_group_and_rejects_concurrent_group_changes() {
    let updated = Fixture::new(Some(VALID));
    let starting_group = fs::metadata(&updated.config).unwrap().gid();
    let groups = std::process::Command::new("id").arg("-G").output().unwrap();
    assert!(groups.status.success(), "{groups:?}");
    let Some(group) = String::from_utf8(groups.stdout)
        .unwrap()
        .split_whitespace()
        .map(|group| group.parse::<u32>().unwrap())
        .find(|&group| group != starting_group)
    else {
        eprintln!("Skipping alternate-group test: no supplementary group available");
        return;
    };

    let chgrp = format!(r#"chgrp {group} "$SEDX_HOME/.sedx/config.toml""#);
    assert!(
        std::process::Command::new("chgrp")
            .arg(group.to_string())
            .arg(&updated.config)
            .status()
            .unwrap()
            .success()
    );
    assert_success(updated.edit(CHANGE_DAYS));
    assert_eq!(fs::read(&updated.config).unwrap(), CHANGED_DAYS);
    assert_eq!(fs::metadata(&updated.config).unwrap().gid(), group);
    updated.assert_clean();

    let conflict = Fixture::new(Some(VALID));
    conflict.assert_failed(
        conflict.edit(&format!("{chgrp}\n{CHANGE_DAYS}")),
        "Configuration changed during editing",
    );
    assert_eq!(fs::read(&conflict.config).unwrap(), VALID);
    assert_eq!(fs::metadata(&conflict.config).unwrap().gid(), group);
}

#[test]
fn concurrent_mode_change_is_preserved() {
    let fixture = Fixture::new(Some(VALID));
    fixture.assert_failed(
        fixture.edit(&format!(
            r#"chmod 600 "$SEDX_HOME/.sedx/config.toml"
{CHANGE_DAYS}"#
        )),
        "Configuration changed during editing",
    );
    assert_eq!(fs::read(&fixture.config).unwrap(), VALID);
    assert_eq!(fs::metadata(&fixture.config).unwrap().mode() & 0o777, 0o600);
}

#[cfg(target_os = "linux")]
#[test]
fn replacement_preserves_access_acl_without_inheriting_new_entries() {
    if !acl_tools_available() {
        return;
    }

    for existing_acl in [false, true] {
        let fixture = Fixture::new(Some(VALID));
        if existing_acl {
            set_acl(&fixture.config, "u:65534:r--");
        }
        let expected_acl = read_acl(&fixture.config);
        set_acl(fixture.config.parent().unwrap(), "d:u:65533:r--");
        assert_success(fixture.edit(CHANGE_DAYS));
        assert_eq!(fs::read(&fixture.config).unwrap(), CHANGED_DAYS);
        assert_eq!(read_acl(&fixture.config), expected_acl);
        fixture.assert_clean();
    }

    let fixture = Fixture::new(Some(VALID));
    set_acl(&fixture.config, "u:65534:r--");
    fixture.assert_failed(
        fixture.edit(&format!(
            r#"setfacl -n -m u:65534:--- "$SEDX_HOME/.sedx/config.toml"
{CHANGE_DAYS}"#
        )),
        "Configuration changed during editing",
    );
    assert_eq!(fs::read(&fixture.config).unwrap(), VALID);
    assert_eq!(fs::metadata(&fixture.config).unwrap().mode() & 0o777, 0o640);
    assert!(read_acl(&fixture.config).contains("user:65534:---"));
}

#[cfg(target_os = "linux")]
#[test]
fn owner_default_acl_does_not_block_creation_or_repeated_edits() {
    if !acl_tools_available() {
        return;
    }

    for owner in ["rwx", "r-x", "rw-", "---"] {
        for contents in [Some(VALID), None] {
            let fixture = Fixture::new(contents);
            let directory = fixture.config.parent().unwrap();
            let original_acl = contents.map(|_| read_acl(&fixture.config));
            set_acl(directory, &format!("d:u::{owner},d:g::---,d:o::---"));
            let parent_acl = read_acl(directory);
            assert_success(fixture.edit(
                r#"test -s "$1"
printf '[backup]\nkeep_days = 4\n' > "$1.new"
mv "$1.new" "$1""#,
            ));
            assert_eq!(fs::read(&fixture.config).unwrap(), CHANGED_DAYS, "{owner}");
            fixture.assert_clean();

            assert_success(fixture.edit(r#"printf '[backup]\nkeep_days = 5\n' > "$1""#));
            assert_eq!(
                fs::read(&fixture.config).unwrap(),
                b"[backup]\nkeep_days = 5\n"
            );
            let mode = if contents.is_some() { 0o640 } else { 0o600 };
            assert_eq!(fs::metadata(&fixture.config).unwrap().mode() & 0o777, mode);
            assert_eq!(
                fs::metadata(directory.join(".config.lock")).unwrap().mode() & 0o777,
                0o600
            );
            if let Some(acl) = original_acl {
                assert_eq!(read_acl(&fixture.config), acl);
            }
            assert_eq!(read_acl(directory), parent_acl);
            fixture.assert_clean();
        }
    }
}

#[cfg(target_os = "linux")]
fn acl_tools_available() -> bool {
    if ["setfacl", "getfacl"].iter().any(|program| {
        std::process::Command::new(program)
            .arg("--version")
            .output()
            .is_err_and(|error| error.kind() == std::io::ErrorKind::NotFound)
    }) {
        eprintln!("Skipping POSIX ACL test: setfacl and getfacl are required");
        return false;
    }
    true
}

#[cfg(target_os = "linux")]
fn set_acl(path: &std::path::Path, entry: &str) {
    let output = std::process::Command::new("setfacl")
        .args(["-m", entry])
        .arg(path)
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
}

#[cfg(target_os = "linux")]
fn read_acl(path: &std::path::Path) -> String {
    let output = std::process::Command::new("getfacl")
        .arg("-cpn")
        .arg(path)
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    String::from_utf8(output.stdout).unwrap()
}

#[test]
fn unreadable_config_is_not_rewritten() {
    // SAFETY: geteuid reads process credentials and takes no arguments.
    if unsafe { libc::geteuid() } == 0 {
        return;
    }
    let fixture = Fixture::new(Some(VALID));
    fs::set_permissions(&fixture.config, fs::Permissions::from_mode(0o000)).unwrap();
    let output = fixture.edit(r#"touch "$SEDX_HOME/launched""#);
    let mode = fs::metadata(&fixture.config).unwrap().mode();
    fs::set_permissions(&fixture.config, fs::Permissions::from_mode(0o640)).unwrap();
    fixture.assert_failed(output, "Permission denied");
    assert_eq!(mode & 0o777, 0o000);
    assert_eq!(fs::read(&fixture.config).unwrap(), VALID);
    assert!(!fixture.home.path().join("launched").exists());
}
