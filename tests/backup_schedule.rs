#![cfg(any(target_os = "linux", target_os = "macos", windows))]

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::time::{Duration, Instant};

use serde_json::Value;

fn checked(command: &mut Command) -> String {
    let output: Output = command.output().expect("launch command");
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        output.status.success(),
        "{command:?} exited {}\nstdout:\n{stdout}\nstderr:\n{}",
        output.status,
        String::from_utf8_lossy(&output.stderr)
    );
    stdout.into_owned()
}

struct Schedule {
    executable: PathBuf,
    home: PathBuf,
    store: PathBuf,
}

impl Schedule {
    fn sedx(&self) -> Command {
        let mut command = Command::new(&self.executable);
        command
            .env("SEDX_HOME", &self.home)
            .arg("--backup-dir")
            .arg(&self.store);
        command
    }

    fn action(&self, action: &str) -> Command {
        let mut command = self.sedx();
        command.args(["backup", "schedule", action]);
        command
    }

    fn label(&self) -> String {
        let hash = blake3::hash(self.store.to_str().unwrap().as_bytes()).to_hex();
        format!("net.inkyquill.sedx-backup-{}", &hash.as_str()[..24])
    }
}

impl Drop for Schedule {
    fn drop(&mut self) {
        if let Ok(output) = self.action("disable").output()
            && !output.status.success()
        {
            eprintln!(
                "Failed to clean up test registration: {}",
                String::from_utf8_lossy(&output.stderr)
            );
        }
    }
}

#[cfg(target_os = "linux")]
fn native_job(label: &str, start: bool) -> String {
    let mut command = Command::new("systemctl");
    command.args(["--user", if start { "start" } else { "cat" }]);
    command.arg(format!("{label}.service"));
    checked(&mut command)
}

#[cfg(target_os = "macos")]
fn native_job(label: &str, start: bool) -> String {
    let uid = checked(Command::new("/usr/bin/id").arg("-u"));
    let target = format!("gui/{}/{label}", uid.trim());
    let mut command = Command::new("/bin/launchctl");
    if start {
        command.args(["kickstart", "-k"]);
    } else {
        command.arg("print");
    }
    checked(command.arg(target))
}

#[cfg(windows)]
fn native_job(label: &str, start: bool) -> String {
    let operation = if start {
        "Start-ScheduledTask -TaskName $env:SEDX_TEST_TASK"
    } else {
        "(Get-ScheduledTask -TaskName $env:SEDX_TEST_TASK).Actions.Execute"
    };
    checked(
        Command::new("powershell.exe")
            .args(["-NoProfile", "-NonInteractive", "-Command"])
            .arg(format!("$ErrorActionPreference = 'Stop'; {operation}"))
            .env("SEDX_TEST_TASK", label),
    )
}

fn age_snapshot(store: &Path) -> PathBuf {
    let archive = fs::read_dir(store)
        .unwrap()
        .map(Result::unwrap)
        .find(|entry| entry.path().join("operation.json").is_file())
        .expect("snapshot created")
        .path();
    let path = archive.join("operation.json");
    let mut metadata: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    metadata["timestamp"] = "2001-01-01T00:00:00Z".into();
    fs::write(path, serde_json::to_vec(&metadata).unwrap()).unwrap();
    archive
}

#[test]
#[ignore = "registers a temporary job with the operating system scheduler"]
fn registers_updates_runs_and_removes_a_native_cleanup_job() {
    let temp = tempfile::tempdir().unwrap();
    let directory = temp.path().canonicalize().unwrap();
    let mut schedule = Schedule {
        executable: PathBuf::from(env!("CARGO_BIN_EXE_sedx")),
        home: directory.join("isolated state"),
        store: directory.join("custom backup store"),
    };
    let label = schedule.label();
    assert!(checked(&mut schedule.action("status")).contains("Schedule: disabled"));

    checked(&mut schedule.action("enable"));
    let before = native_job(&label, false);
    let name = format!("sedx updated{}", std::env::consts::EXE_SUFFIX);
    let replacement = directory.join(&name);
    fs::copy(&schedule.executable, &replacement).unwrap();
    schedule.executable = replacement;
    checked(&mut schedule.action("enable"));
    let after = native_job(&label, false);
    assert!(!before.contains(&name) && after.contains(&name), "{after}");

    // Start from a stopped registration so a previous RunAtLoad cannot race
    // the fixture. The fresh LaunchAgent may prune as soon as it is loaded.
    checked(&mut schedule.action("disable"));
    assert!(checked(&mut schedule.action("status")).contains("Schedule: disabled"));
    let file = directory.join("source");
    fs::write(&file, b"before\r\n").unwrap();
    checked(schedule.sedx().args(["-B", "s/before/after/"]).arg(&file));
    let archive = age_snapshot(&schedule.store);
    let last_run = schedule.store.join(".last-maintenance");
    if last_run.exists() {
        fs::remove_file(&last_run).unwrap();
    }

    checked(&mut schedule.action("enable"));
    #[cfg(not(target_os = "macos"))]
    native_job(&label, true);

    let deadline = Instant::now() + Duration::from_secs(30);
    loop {
        if fs::read_to_string(&last_run).is_ok_and(|text| text.contains("Pruned 1 backups")) {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "scheduled job did not prune the expired snapshot; last result: {:?}\n{}",
            fs::read_to_string(&last_run),
            native_job(&label, false)
        );
        std::thread::sleep(Duration::from_millis(250));
    }
    assert!(!archive.exists());
    assert_eq!(fs::read(file).unwrap(), b"after\r\n");
    assert!(checked(&mut schedule.action("status")).contains("Pruned 1 backups"));
    checked(&mut schedule.action("disable"));
    assert!(checked(&mut schedule.action("status")).contains("Schedule: disabled"));
}

#[cfg(target_os = "linux")]
mod mock_cron {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    const CRONTAB: &str = r#"#!/bin/sh
set -eu
cd "$MOCK_CRON_DIR"
case "$1" in
    -l)
        if [ -f change-on-read ]; then
            read -r reads < change-on-read
            printf '%s\n' "$((reads + 1))" > change-on-read
            if [ "$reads" -eq 2 ]; then
                printf '# concurrent change\n' >> table
            fi
        fi
        if [ ! -f table ]; then
            printf 'no crontab for mock\n' >&2
            exit 1
        fi
        exec /bin/cat table
        ;;
    -)
        : > attempted
        case "$MOCK_CRON_OUTPUT" in
            small) printf x >&2 ;;
            stdout) /usr/bin/head -c 300000 /dev/zero ;;
            stderr) /usr/bin/head -c 300000 /dev/zero >&2 ;;
            both)
                /usr/bin/head -c 300000 /dev/zero
                /usr/bin/head -c 300000 /dev/zero >&2
                ;;
        esac
        case "$MOCK_CRON_RESULT" in
            close|reject-early) exec 0<&- ;;
            *) /bin/cat > received ;;
        esac
        case "$MOCK_CRON_RESULT" in
            reject|reject-early) printf 'mock crontab rejected update\n' >&2; exit 23 ;;
            close) exit 0 ;;
        esac
        /bin/cp received table
        ;;
    *) exit 99 ;;
esac
"#;

    struct MockCron {
        directory: tempfile::TempDir,
    }

    impl MockCron {
        fn new(table: Option<&str>) -> Self {
            let directory = tempfile::tempdir().unwrap();
            let crontab = directory.path().join("crontab");
            fs::write(&crontab, CRONTAB).unwrap();
            fs::set_permissions(&crontab, fs::Permissions::from_mode(0o700)).unwrap();
            let mock = Self { directory };
            if let Some(table) = table {
                fs::write(mock.path("table"), table).unwrap();
            }
            mock
        }

        fn path(&self, name: &str) -> PathBuf {
            self.directory.path().join(name)
        }

        fn action(&self, action: &str, noise: &str, result: &str) -> Output {
            let output = Command::new("timeout")
                .args(["--kill-after=1s", "2s", "env"])
                .arg(format!("PATH={}", self.directory.path().display()))
                .arg(env!("CARGO_BIN_EXE_sedx"))
                .arg("--backup-dir")
                .arg(self.path("backup store"))
                .args(["backup", "schedule", action])
                .env("MOCK_CRON_DIR", self.directory.path())
                .env("MOCK_CRON_OUTPUT", noise)
                .env("MOCK_CRON_RESULT", result)
                .env("HOME", self.path("home"))
                .env("XDG_CONFIG_HOME", self.path("config"))
                .env("SEDX_HOME", self.path("state"))
                .output()
                .unwrap();
            assert!(
                !matches!(output.status.code(), None | Some(124 | 137)),
                "{action} ({noise}, {result}) timed out or was killed: {}",
                output.status
            );
            output
        }

        fn assert_update(&self, expected: &str) {
            assert_eq!(
                fs::read(self.path("received")).unwrap(),
                expected.as_bytes()
            );
            assert_eq!(fs::read(self.path("table")).unwrap(), expected.as_bytes());
        }

        fn entry(&self) -> String {
            let store = self.path("backup store");
            let hash = blake3::hash(store.to_str().unwrap().as_bytes()).to_hex();
            format!(
                "0 0 * * * '{}' 'backup' 'maintenance' '--backup-dir' '{}' '--state-dir' '{}' # net.inkyquill.sedx-backup-{}\n",
                env!("CARGO_BIN_EXE_sedx"),
                store.display(),
                self.path("state").display(),
                &hash.as_str()[..24]
            )
        }
    }

    fn large_table() -> String {
        format!(
            "MAILTO=owner\n\n{}15 3 * * * /bin/true\n0 0 * * * /bin/true # net.inkyquill.sedx-backup-other\n",
            "# row\n".repeat(50_000)
        )
    }

    fn assert_success(output: Output, message: &str) {
        assert!(
            output.status.success(),
            "{}: {}",
            output.status,
            String::from_utf8_lossy(&output.stderr)
        );
        assert!(output.stderr.is_empty());
        assert!(String::from_utf8_lossy(&output.stdout).contains(message));
    }

    fn assert_failure(output: Output, diagnostic: &str) {
        assert_eq!(output.status.code(), Some(1));
        assert!(
            String::from_utf8_lossy(&output.stderr).contains(diagnostic),
            "missing {diagnostic:?} in stderr"
        );
        assert!(!String::from_utf8_lossy(&output.stdout).contains("Schedule:"));
    }

    #[test]
    fn updates_large_tables_with_output_before_input() {
        let table = large_table();
        for noise in ["small", "stderr", "stdout", "both"] {
            let mock = MockCron::new(Some(&table));
            let expected = format!("{table}{}", mock.entry());
            assert_success(mock.action("enable", noise, "accept"), "Schedule: enabled");
            mock.assert_update(&expected);
        }
    }

    #[test]
    fn replaces_and_removes_only_the_current_stores_job() {
        let table = large_table();
        let mock = MockCron::new(Some(&table));
        let expected = format!("{table}{}", mock.entry());

        assert_success(mock.action("enable", "both", "accept"), "Schedule: enabled");
        assert_success(mock.action("enable", "both", "accept"), "Schedule: enabled");
        mock.assert_update(&expected);
        assert_success(mock.action("status", "none", "accept"), "Schedule: enabled");

        assert_success(
            mock.action("disable", "both", "accept"),
            "Schedule: disabled",
        );
        mock.assert_update(&table);
        assert_success(
            mock.action("status", "none", "accept"),
            "Schedule: disabled",
        );
    }

    #[test]
    fn preserves_scheduler_diagnostics_and_detects_incomplete_transfers() {
        let table = large_table();
        for (result, diagnostic) in [
            ("reject", "mock crontab rejected update"),
            ("reject-early", "mock crontab rejected update"),
            ("close", "Broken pipe"),
        ] {
            let mock = MockCron::new(Some(&table));
            let output = mock.action("enable", "stdout", result);
            if result != "close" {
                assert!(String::from_utf8_lossy(&output.stderr).contains("exit status: 23"));
            }
            assert_failure(output, diagnostic);
            assert_eq!(fs::read(mock.path("table")).unwrap(), table.as_bytes());
            if result == "reject" {
                assert_eq!(
                    fs::read(mock.path("received")).unwrap(),
                    format!("{table}{}", mock.entry()).as_bytes()
                );
            } else {
                assert!(!mock.path("received").exists());
            }
        }
    }

    #[test]
    fn refuses_to_overwrite_a_concurrently_changed_table() {
        let table = large_table();
        let mock = MockCron::new(Some(&table));
        fs::write(mock.path("change-on-read"), "0\n").unwrap();
        assert_failure(
            mock.action("enable", "none", "accept"),
            "Crontab changed during registration. Retry the command.",
        );
        assert!(!mock.path("attempted").exists());
        assert_eq!(
            fs::read(mock.path("table")).unwrap(),
            format!("{table}# concurrent change\n").as_bytes()
        );
    }

    #[test]
    fn registers_the_first_job_in_missing_and_empty_tables() {
        for table in [None, Some("")] {
            let mock = MockCron::new(table);
            assert_success(
                mock.action("enable", "small", "accept"),
                "Schedule: enabled",
            );
            mock.assert_update(&mock.entry());
        }
    }
}
