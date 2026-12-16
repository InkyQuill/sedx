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
