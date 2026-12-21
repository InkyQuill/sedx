use crate::backup_manager::{BackupManager, sedx_home};
use crate::cli::ScheduleAction;
use crate::terminal_text::{visible, visible_lines, visible_path};
use anyhow::{Context, Result, ensure};
use jiff::Timestamp;
use std::fs;
use std::io::Write;
use std::path::{Path, absolute};
use std::process::{Command, Output};
use tempfile::NamedTempFile;

const LAST_RUN: &str = ".last-maintenance";

pub fn maintenance(manager: &BackupManager) -> Result<()> {
    let removed = manager.maintenance(|result| {
        let message = match result {
            Ok(count) => format!("Pruned {count} backups"),
            Err(error) => format!("Failed: {error:#}"),
        };
        write_atomic(
            &manager.backups_dir().join(LAST_RUN),
            &format!("{} {message}\n", Timestamp::now()),
        )
    })?;
    println!("Pruned {removed} backups");
    Ok(())
}

pub fn run(store: &Path, action: ScheduleAction) -> Result<()> {
    let store_arg = store
        .to_str()
        .context("Backup directory must be UTF-8 for scheduling")?;
    let key = blake3::hash(store_arg.as_bytes()).to_hex();
    let label = format!("net.inkyquill.sedx-backup-{}", &key.as_str()[..24]);
    let executable = std::env::current_exe()?;
    let state_dir = absolute(sedx_home()?)?;
    let args = [
        "backup",
        "maintenance",
        "--backup-dir",
        store_arg,
        "--state-dir",
        state_dir
            .to_str()
            .context("State directory must be UTF-8 for scheduling")?,
    ];
    println!("Scheduled backup directory: {}", visible_path(store));
    if matches!(action, ScheduleAction::Status) {
        if store.try_exists()?
            && let Some(last) = crate::path_policy::validate_file(&store.join(LAST_RUN))?
        {
            if last.len() < 65_536 {
                let record = fs::read_to_string(store.join(LAST_RUN))?;
                let (message, ending) = record
                    .strip_suffix('\n')
                    .map_or((record.as_str(), ""), |message| (message, "\n"));
                print!("Last cleanup: {}{ending}", visible(message));
            }
        } else {
            println!("Last cleanup: no recorded run");
        }
    }
    platform(&label, &executable, &args, action)
}

fn write_atomic(path: &Path, content: &str) -> Result<()> {
    let parent = path.parent().context("Missing scheduler file parent")?;
    let mut file = NamedTempFile::new_in(parent)?;
    file.write_all(content.as_bytes())?;
    file.persist(path)?;
    Ok(())
}

fn checked(output: Output) -> Result<Output> {
    ensure!(
        output.status.success(),
        "Scheduler reported {}: {}",
        output.status,
        String::from_utf8_lossy(&output.stderr).trim()
    );
    Ok(output)
}

#[cfg(target_os = "linux")]
fn platform(label: &str, executable: &Path, args: &[&str], action: ScheduleAction) -> Result<()> {
    let systemctl = |args: &[&str]| Command::new("systemctl").arg("--user").args(args).output();
    let directory = dirs::config_dir()
        .context("Cannot locate user configuration")?
        .join("systemd/user");
    let timer_name = format!("{label}.timer");
    let service_name = format!("{label}.service");
    let timer = directory.join(&timer_name);
    let service = directory.join(&service_name);
    match action {
        ScheduleAction::Status => {
            if !timer.exists() {
                if read_crontab().is_ok_and(|text| cron_entry(&text, label).is_some()) {
                    println!(
                        "Schedule: enabled (user cron, daily at midnight; next run unavailable)"
                    );
                } else {
                    println!("Schedule: disabled");
                }
            } else {
                match systemctl(&[
                    "show",
                    &timer_name,
                    "--property=UnitFileState,ActiveState,NextElapseUSecRealtime",
                ]) {
                    Ok(output) if output.status.success() => {
                        print!(
                            "{}",
                            visible_lines(&String::from_utf8_lossy(&output.stdout))
                        )
                    }
                    _ => println!("Schedule: systemd files installed, user manager unavailable"),
                }
            }
        }
        ScheduleAction::Enable => {
            let systemd_available =
                systemctl(&["show-environment"]).is_ok_and(|output| output.status.success());
            let already_in_cron =
                read_crontab().is_ok_and(|text| cron_entry(&text, label).is_some());
            if (!systemd_available || already_in_cron) && !timer.exists() {
                checked(
                    update_crontab(label, Some((executable, args)))
                        .context("No usable systemd user manager or user crontab")?,
                )?;
                println!("Schedule: enabled (user cron)");
                return Ok(());
            }
            ensure!(
                systemd_available,
                "The existing systemd timer requires an available user manager"
            );
            let quote = |arg: &str| {
                let escaped = arg
                    .replace('\\', "\\\\")
                    .replace('"', "\\\"")
                    .replace('\n', "\\n")
                    .replace('\r', "\\r")
                    .replace('\t', "\\t")
                    .replace('%', "%%");
                format!("\"{escaped}\"")
            };
            let executable = executable
                .to_str()
                .context("Executable path must be UTF-8")?;
            let invocation = std::iter::once(executable)
                .chain(args.iter().copied())
                .map(quote)
                .collect::<Vec<_>>()
                .join(" ");
            fs::create_dir_all(&directory)?;
            write_atomic(
                &service,
                &format!(
                    "[Unit]\nDescription=Prune SedX backups\n[Service]\nType=oneshot\nExecStart=:{invocation}\n"
                ),
            )?;
            write_atomic(
                &timer,
                "[Unit]\nDescription=Daily SedX backup cleanup\n[Timer]\nOnCalendar=daily\nPersistent=true\n[Install]\nWantedBy=timers.target\n",
            )?;
            checked(systemctl(&["daemon-reload"])?)?;
            checked(systemctl(&["enable", "--now", &timer_name])?)?;
            println!("Schedule: enabled (systemd user timer)");
        }
        ScheduleAction::Disable => {
            if timer.exists() {
                // Disable stops future runs. An active prune can finish under the store lock.
                checked(systemctl(&["disable", "--now", &timer_name])?)?;
                fs::remove_file(timer)?;
            }
            if service.exists() {
                fs::remove_file(service)?;
                checked(systemctl(&["daemon-reload"])?)?;
            }
            if read_crontab().is_ok_and(|text| cron_entry(&text, label).is_some()) {
                checked(update_crontab(label, None)?)?;
            }
            println!("Schedule: disabled");
        }
    }
    Ok(())
}

#[cfg(target_os = "linux")]
fn read_crontab() -> Result<String> {
    let output = Command::new("crontab")
        .arg("-l")
        .env("LC_ALL", "C")
        .output()?;
    if output.status.code() == Some(1)
        && String::from_utf8_lossy(&output.stderr)
            .trim_start()
            .starts_with("no crontab for ")
    {
        return Ok(String::new());
    }
    Ok(String::from_utf8(checked(output)?.stdout)?)
}

#[cfg(target_os = "linux")]
fn cron_entry<'a>(table: &'a str, label: &str) -> Option<&'a str> {
    let marker = format!(" # {label}");
    table.lines().find(|line| line.ends_with(&marker))
}

#[cfg(target_os = "linux")]
fn update_crontab(label: &str, invocation: Option<(&Path, &[&str])>) -> Result<Output> {
    use std::process::Stdio;

    let old = read_crontab()?;
    let marker = format!(" # {label}");
    let mut new: String = old
        .split_inclusive('\n')
        .filter(|line| !line.trim_end_matches('\n').ends_with(&marker))
        .collect();
    if let Some((executable, args)) = invocation {
        let executable = executable
            .to_str()
            .context("Executable path must be UTF-8")?;
        let mut words = Vec::new();
        for word in std::iter::once(executable).chain(args.iter().copied()) {
            ensure!(
                !word.contains(['\n', '\r']),
                "Cron paths must fit on one line"
            );
            words.push(format!(
                "'{}'",
                word.replace('\'', "'\\''").replace('%', "\\%")
            ));
        }
        if !new.is_empty() && !new.ends_with('\n') {
            new.push('\n');
        }
        new.push_str(&format!("0 0 * * * {}{marker}\n", words.join(" ")));
    }
    ensure!(
        read_crontab()? == old,
        "Crontab changed during registration. Retry the command."
    );
    let mut child = Command::new("crontab")
        .arg("-")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()?;
    let mut input = child.stdin.take().context("Cannot open crontab input")?;
    std::thread::scope(|scope| {
        // Crontab can fill either output pipe before reading the table.
        let writer = match std::thread::Builder::new()
            .spawn_scoped(scope, move || input.write_all(new.as_bytes()))
        {
            Ok(writer) => writer,
            Err(error) => {
                let _ = child.kill();
                child.wait().context("Cannot reap crontab")?;
                return Err(error).context("Cannot start crontab input writer");
            }
        };
        let output = child.wait_with_output();
        let written = writer
            .join()
            .map_err(|_| anyhow::anyhow!("Crontab input writer panicked"))?;
        let output = output?;
        // On rejection, the caller reports the scheduler's status and stderr.
        if output.status.success() {
            written.context("Cannot send the complete crontab")?;
        }
        Ok(output)
    })
}

#[cfg(target_os = "macos")]
fn platform(label: &str, executable: &Path, args: &[&str], action: ScheduleAction) -> Result<()> {
    let directory = dirs::home_dir()
        .context("Cannot locate user home")?
        .join("Library/LaunchAgents");
    let plist = directory.join(format!("{label}.plist"));
    // SAFETY: getuid has no arguments or preconditions.
    let domain = format!("gui/{}", unsafe { libc::getuid() });
    let target = format!("{domain}/{label}");
    let status = || {
        Command::new("/bin/launchctl")
            .args(["print", &target])
            .output()
    };
    let registered = || status().map(|output| output.status.success());
    match action {
        ScheduleAction::Status => {
            let output = status()?;
            if output.status.success() {
                print!(
                    "{}",
                    visible_lines(&String::from_utf8_lossy(&output.stdout))
                );
            } else if plist.exists() {
                println!("Schedule: LaunchAgent installed, job unavailable in current session");
            } else {
                println!("Schedule: disabled");
            }
        }
        ScheduleAction::Enable => {
            let executable = executable
                .to_str()
                .context("Executable path must be UTF-8")?;
            let arguments = std::iter::once(executable)
                .chain(args.iter().copied())
                .map(|arg| {
                    let escaped = arg
                        .replace('&', "&amp;")
                        .replace('<', "&lt;")
                        .replace('>', "&gt;");
                    format!("<string>{escaped}</string>")
                })
                .collect::<String>();
            fs::create_dir_all(&directory)?;
            if registered()? {
                checked(
                    Command::new("/bin/launchctl")
                        .args(["bootout", &target])
                        .output()?,
                )?;
            }
            write_atomic(
                &plist,
                &format!(
                    "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<plist version=\"1.0\"><dict>\n\
                <key>Label</key><string>{label}</string>\n\
                <key>ProgramArguments</key><array>{arguments}</array>\n\
                <key>RunAtLoad</key><true/>\n\
                <key>StartCalendarInterval</key><dict><key>Hour</key><integer>0</integer><key>Minute</key><integer>0</integer></dict>\n\
                </dict></plist>\n"
                ),
            )?;
            checked(
                Command::new("/bin/launchctl")
                    .args(["bootstrap", &domain])
                    .arg(&plist)
                    .output()?,
            )?;
            println!("Schedule: enabled (LaunchAgent)");
        }
        ScheduleAction::Disable => {
            if registered()? {
                checked(
                    Command::new("/bin/launchctl")
                        .args(["bootout", &target])
                        .output()?,
                )?;
            }
            if plist.exists() {
                fs::remove_file(plist)?;
            }
            println!("Schedule: disabled");
        }
    }
    Ok(())
}

#[cfg(windows)]
fn platform(label: &str, executable: &Path, args: &[&str], action: ScheduleAction) -> Result<()> {
    // All values are data passed in the environment. The PowerShell program is constant.
    let quote = |arg: &str| {
        let trailing = arg.bytes().rev().take_while(|byte| *byte == b'\\').count();
        format!("\"{arg}{}\"", "\\".repeat(trailing))
    };
    ensure!(
        args.iter().all(|arg| !arg.contains('"')),
        "Invalid quote in Windows scheduler argument"
    );
    let arguments = args
        .iter()
        .map(|arg| quote(arg))
        .collect::<Vec<_>>()
        .join(" ");
    let script = match action {
        ScheduleAction::Enable => {
            r#"
          $principal = New-ScheduledTaskPrincipal -UserId ([Security.Principal.WindowsIdentity]::GetCurrent().Name) -LogonType Interactive -RunLevel Limited
          $action = New-ScheduledTaskAction -Execute $env:SEDX_SCHEDULE_EXE -Argument $env:SEDX_SCHEDULE_ARGS
          $trigger = New-ScheduledTaskTrigger -Daily -At '00:00'
          $settings = New-ScheduledTaskSettingsSet -StartWhenAvailable -MultipleInstances IgnoreNew -AllowStartIfOnBatteries -DontStopIfGoingOnBatteries
          Register-ScheduledTask -TaskName $env:SEDX_SCHEDULE_NAME -Action $action -Trigger $trigger -Settings $settings -Principal $principal -Force | Out-Null
          Write-Output 'Schedule: enabled (Task Scheduler)'
        "#
        }
        ScheduleAction::Disable => {
            r#"
          if (Get-ScheduledTask -TaskName $env:SEDX_SCHEDULE_NAME -ErrorAction SilentlyContinue) {
            Unregister-ScheduledTask -TaskName $env:SEDX_SCHEDULE_NAME -Confirm:$false
          }
          Write-Output 'Schedule: disabled'
        "#
        }
        ScheduleAction::Status => {
            r#"
          $task = Get-ScheduledTask -TaskName $env:SEDX_SCHEDULE_NAME -ErrorAction SilentlyContinue
          if ($task) {
            $task | Select-Object State | Format-List
            $task | Get-ScheduledTaskInfo | Select-Object LastRunTime, LastTaskResult, NextRunTime | Format-List
          } else {
            Write-Output 'Schedule: disabled'
          }
        "#
        }
    };
    let output = checked(
        Command::new("powershell.exe")
            .args(["-NoProfile", "-NonInteractive", "-Command"])
            .arg(format!("$ErrorActionPreference = 'Stop'; {script}"))
            .env("SEDX_SCHEDULE_EXE", executable)
            .env("SEDX_SCHEDULE_ARGS", arguments)
            .env("SEDX_SCHEDULE_NAME", label)
            .output()?,
    )?;
    print!(
        "{}",
        visible_lines(&String::from_utf8_lossy(&output.stdout))
    );
    Ok(())
}

#[cfg(not(any(target_os = "linux", target_os = "macos", windows)))]
fn platform(_: &str, _: &Path, _: &[&str], action: ScheduleAction) -> Result<()> {
    ensure!(
        !matches!(action, ScheduleAction::Enable),
        "No supported user scheduler on this platform"
    );
    println!("Schedule: unavailable");
    Ok(())
}
