#![allow(dead_code)] // Each integration-test binary uses a subset of these helpers.

use assert_cmd::Command;
use std::path::{Path, PathBuf};

/// Returns a `sedx` invocation with ANSI color disabled so stdout/stderr
/// assertions can compare plain text.
pub fn sedx() -> Command {
    let mut cmd = Command::cargo_bin("sedx").expect("sedx binary built by cargo");
    cmd.env("NO_COLOR", "1");
    // Keep panic backtraces in the runner, but compare ordinary CLI diagnostics.
    cmd.env("RUST_LIB_BACKTRACE", "0");
    cmd
}

/// Returns a `sedx` invocation pre-wired to resolve sedx's state dir
/// (normally `~/.sedx/`) to the given directory, on every platform. Use
/// this for any test that exercises file-mode editing, backups, `history`,
/// or `rollback` so real `~/.sedx/` is never touched.
///
/// Uses `SEDX_HOME` rather than `HOME`/`USERPROFILE` because on Windows
/// `dirs::home_dir()` reads the shell API (`SHGetKnownFolderPath`) and
/// ignores env vars. sedx itself checks `SEDX_HOME` before falling back
/// to `dirs::home_dir()` — see `backup_manager::sedx_home`.
pub fn sedx_isolated(home_dir: &Path) -> Command {
    let mut cmd = sedx();
    cmd.env("SEDX_HOME", home_dir);
    cmd
}

/// Writes `content` to `dir/name` and returns the full path.
pub fn write_file(dir: &Path, name: &str, content: &str) -> PathBuf {
    let path = dir.join(name);
    std::fs::write(&path, content).expect("write file");
    path
}

/// Reads a file to a String.
pub fn read_file(path: &Path) -> String {
    std::fs::read_to_string(path).expect("read file")
}

/// Give descriptor-budget tests a consistent starting point even when run
/// from a Git hook or jobserver with extra inherited descriptors.
#[cfg(unix)]
pub fn output_with_file_limit(
    command: &mut std::process::Command,
    limit: libc::rlim_t,
) -> std::io::Result<std::process::Output> {
    use std::io;
    use std::os::unix::process::CommandExt;

    // Enumerate before fork. Mark descriptors close-on-exec only in the
    // child so the test runner and Rust's exec error pipe stay intact.
    #[cfg(target_os = "linux")]
    let mut inherited = Vec::new();
    #[cfg(target_os = "linux")]
    for entry in std::fs::read_dir("/proc/self/fd")? {
        if let Ok(fd) = entry?.file_name().to_string_lossy().parse::<i32>()
            && fd > libc::STDERR_FILENO
        {
            inherited.push(fd);
        }
    }

    // SAFETY: Only async-signal-safe descriptor operations and errno reads
    // run between fork and exec. No allocation or locking in the child.
    unsafe {
        command.pre_exec(move || {
            #[cfg(target_os = "linux")]
            for &fd in &inherited {
                if libc::fcntl(fd, libc::F_SETFD, libc::FD_CLOEXEC) == -1 {
                    let error = io::Error::last_os_error();
                    // The directory handle or a concurrent test may have closed it.
                    if error.raw_os_error() != Some(libc::EBADF) {
                        return Err(error);
                    }
                }
            }
            let limit = libc::rlimit {
                rlim_cur: limit,
                rlim_max: limit,
            };
            if libc::setrlimit(libc::RLIMIT_NOFILE, &limit) != 0 {
                return Err(io::Error::last_os_error());
            }
            Ok(())
        });
    }
    command.output()
}
