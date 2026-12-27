//! Debug logging support for SedX.

use crate::backup_manager::sedx_home;
use crate::path_policy;
use crate::terminal_text::visible_path;
use anyhow::{Context, Result};
use std::fs::File;
#[cfg(any(unix, test))]
use std::path::Path;
use std::path::PathBuf;
use tracing_subscriber::{EnvFilter, fmt, prelude::*, registry};

const LOG_NAME: &str = "sedx.log";

/// Set up file logging when enabled, returning the path of the opened log.
pub fn init_debug_logging(debug_enabled: bool) -> Result<Option<PathBuf>> {
    let Some((log_path, log_file)) = open_debug_log(debug_enabled, try_current_log_path) else {
        return Ok(None);
    };
    tracing::subscriber::set_global_default(log_subscriber(log_file))
        .context("Failed to set tracing subscriber")?;
    Ok(Some(log_path))
}

fn log_subscriber(log_file: File) -> impl tracing::Subscriber {
    registry()
        .with(
            fmt::layer()
                .with_writer(log_file)
                .with_ansi(false)
                .with_target(false)
                .with_thread_ids(false)
                .with_file(false)
                .with_line_number(false),
        )
        .with(EnvFilter::new("sedx=info"))
}

fn open_debug_log(
    enabled: bool,
    select_path: impl FnOnce() -> Result<PathBuf>,
) -> Option<(PathBuf, File)> {
    if !enabled {
        return None;
    }
    let result = select_path().and_then(|path| {
        let disk_path = path_policy::resolve_system_directory_alias(&path);
        let parent = disk_path.parent().context("Log file must have a parent")?;
        path_policy::create_directory(parent)
            .with_context(|| format!("Failed to create log directory: {}", visible_path(parent)))?;
        let file = path_policy::open_private_append(&disk_path)
            .with_context(|| format!("Failed to open log file: {}", visible_path(&path)))?;
        Ok((path, file))
    });
    match result {
        Ok(log) => Some(log),
        Err(error) => {
            eprintln!("Warning: Could not create log file: {error:#}");
            None
        }
    }
}

/// Select the log path without creating directories or opening a log for write.
///
/// If no home directory can be determined and the system log is unavailable,
/// return the conventional `~/.sedx/sedx.log` placeholder.
///
/// ```no_run
/// let path: std::path::PathBuf = sedx::logger::get_current_log_path();
/// assert!(path.ends_with("sedx.log"));
/// ```
#[allow(dead_code, reason = "public library entry point")]
pub fn get_current_log_path() -> PathBuf {
    try_current_log_path().unwrap_or_else(|_| PathBuf::from("~").join(".sedx").join(LOG_NAME))
}

pub(crate) fn try_current_log_path() -> Result<PathBuf> {
    select_log_path(
        #[cfg(unix)]
        Path::new("/var/log"),
        sedx_home,
    )
}

fn select_log_path(
    #[cfg(unix)] system_dir: &Path,
    home: impl FnOnce() -> Result<PathBuf>,
) -> Result<PathBuf> {
    #[cfg(unix)]
    if let Some(path) = system_log_path(system_dir) {
        return Ok(path);
    }
    Ok(home()?.join(".sedx").join(LOG_NAME))
}

#[cfg(unix)]
fn system_log_path(directory: &Path) -> Option<PathBuf> {
    use std::fs;
    use std::os::unix::fs::MetadataExt;

    let disk_dir = path_policy::resolve_system_directory_alias(directory);
    let disk_log = disk_dir.join(LOG_NAME);
    let existing_log = path_policy::validate_file(&disk_log).ok()?;
    // Respect an explicitly non-writable directory even in a privileged process.
    if fs::metadata(&disk_dir).ok()?.mode() & 0o222 == 0
        || !has_access(&disk_dir, libc::W_OK | libc::X_OK)
    {
        return None;
    }
    if let Some(metadata) = existing_log
        && (metadata.nlink() != 1
            || metadata.mode() & 0o222 == 0
            || !has_access(&disk_log, libc::W_OK))
    {
        return None;
    }
    Some(directory.join(LOG_NAME))
}

#[cfg(unix)]
fn has_access(path: &Path, mode: libc::c_int) -> bool {
    use std::ffi::CString;
    use std::os::unix::ffi::OsStrExt;

    let Ok(path) = CString::new(path.as_os_str().as_bytes()) else {
        return false;
    };
    // The path is NUL-terminated and lives through the call. Use the same
    // credentials as open(), including when effective and real IDs differ.
    unsafe { libc::faccessat(libc::AT_FDCWD, path.as_ptr(), mode, libc::AT_EACCESS) == 0 }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use tempfile::TempDir;

    struct LogDirs {
        _root: TempDir,
        #[cfg(unix)]
        system: PathBuf,
        home: PathBuf,
    }

    impl LogDirs {
        fn new() -> Self {
            let root = tempfile::tempdir().unwrap();
            #[cfg(unix)]
            let system = {
                let directory = root.path().join("system");
                fs::create_dir(&directory).unwrap();
                directory
            };
            let home = root.path().join("isolated-home");
            Self {
                _root: root,
                #[cfg(unix)]
                system,
                home,
            }
        }

        fn query(&self) -> Result<PathBuf> {
            select_log_path(
                #[cfg(unix)]
                &self.system,
                || Ok(self.home.clone()),
            )
        }
    }

    fn names(dir: &Path) -> Vec<std::ffi::OsString> {
        let mut entries: Vec<_> = fs::read_dir(dir)
            .unwrap()
            .map(|entry| entry.unwrap().file_name())
            .collect();
        entries.sort();
        entries
    }

    #[cfg(unix)]
    #[test]
    fn query_preserves_probe_name_and_bytes_with_system_priority() {
        let dirs = LogDirs::new();
        let sentinel = dirs.system.join(".sedx_test_write");
        fs::write(&sentinel, b"sentinel\0\xff").unwrap();
        for _ in 0..2 {
            assert_eq!(dirs.query().unwrap(), dirs.system.join(LOG_NAME));
        }
        assert_eq!(names(&dirs.system), [".sedx_test_write"]);
        assert_eq!(fs::read(sentinel).unwrap(), b"sentinel\0\xff");
        assert!(!dirs.home.exists());
    }

    #[cfg(unix)]
    #[test]
    fn query_preserves_probe_symlink_and_its_target() {
        use std::os::unix::fs::symlink;

        let dirs = LogDirs::new();
        let victim = dirs._root.path().join("victim");
        let probe = dirs.system.join(".sedx_test_write");
        fs::write(&victim, b"preserve me").unwrap();
        symlink(&victim, &probe).unwrap();
        assert_eq!(dirs.query().unwrap(), dirs.system.join(LOG_NAME));
        assert_eq!(names(&dirs.system), [".sedx_test_write"]);
        assert_eq!(fs::read_link(probe).unwrap(), victim);
        assert_eq!(fs::read(victim).unwrap(), b"preserve me");
    }

    #[cfg(unix)]
    #[test]
    fn non_writable_system_directory_selects_and_opens_isolated_home_log() {
        use std::os::unix::fs::PermissionsExt;

        let dirs = LogDirs::new();
        fs::set_permissions(&dirs.system, fs::Permissions::from_mode(0o555)).unwrap();
        let expected = dirs.home.join(".sedx").join(LOG_NAME);
        assert_eq!(dirs.query().unwrap(), expected);
        assert!(!dirs.home.exists());
        let (opened_path, _) = open_debug_log(true, || dirs.query()).unwrap();
        assert_eq!(opened_path, expected);
        assert!(expected.is_file());
        assert_eq!(
            expected.metadata().unwrap().permissions().mode() & 0o777,
            0o600
        );
        assert!(names(&dirs.system).is_empty());
    }

    #[test]
    fn disabled_logging_does_not_resolve_or_create_a_log() {
        assert!(open_debug_log(false, || panic!("resolved log with debug disabled")).is_none());
    }

    #[test]
    fn enabled_logging_creates_then_appends_to_the_reported_log() {
        let dirs = LogDirs::new();
        let reported = dirs.query().unwrap();
        assert!(!reported.exists());
        for message in ["first log message", "second log message"] {
            let (opened_path, file) = open_debug_log(true, || dirs.query()).unwrap();
            assert_eq!(opened_path, reported);
            let before = fs::read(&reported).unwrap();
            tracing::subscriber::with_default(log_subscriber(file), || {
                tracing::info!(target: "sedx", "{message}");
            });
            let after = fs::read(&reported).unwrap();
            assert!(after.starts_with(&before));
            assert!(String::from_utf8_lossy(&after[before.len()..]).contains(message));
        }
    }

    #[cfg(unix)]
    #[test]
    fn unsafe_log_names_are_skipped_or_refused_without_touching_targets() {
        use std::ffi::CString;
        use std::os::unix::{ffi::OsStrExt, fs::symlink};

        let dirs = LogDirs::new();
        let existing = dirs._root.path().join("victim");
        let missing = dirs._root.path().join("absent");
        fs::write(&existing, b"keep original bytes").unwrap();
        let system_log = dirs.system.join(LOG_NAME);
        let home_log = dirs.home.join(".sedx").join(LOG_NAME);
        fs::create_dir_all(home_log.parent().unwrap()).unwrap();

        for target in [&existing, &missing] {
            symlink(target, &system_log).unwrap();
            symlink(target, &home_log).unwrap();
            assert_eq!(dirs.query().unwrap(), home_log);
            assert!(open_debug_log(true, || dirs.query()).is_none());
            assert_eq!(fs::read_link(&system_log).unwrap(), *target);
            assert_eq!(fs::read_link(&home_log).unwrap(), *target);
            assert_eq!(fs::read(&existing).unwrap(), b"keep original bytes");
            assert!(!missing.exists());
            fs::remove_file(&system_log).unwrap();
            fs::remove_file(&home_log).unwrap();
        }

        fs::hard_link(&existing, &system_log).unwrap();
        fs::hard_link(&existing, &home_log).unwrap();
        assert_eq!(dirs.query().unwrap(), home_log);
        assert!(open_debug_log(true, || dirs.query()).is_none());
        assert_eq!(fs::read(&existing).unwrap(), b"keep original bytes");
        assert_eq!(names(&dirs.system), [LOG_NAME]);
        assert_eq!(names(home_log.parent().unwrap()), [LOG_NAME]);
        fs::remove_file(&system_log).unwrap();
        fs::remove_file(&home_log).unwrap();

        for path in [&system_log, &home_log] {
            let path = CString::new(path.as_os_str().as_bytes()).unwrap();
            // The test owns the directory and passes a valid NUL-terminated path.
            assert_eq!(unsafe { libc::mkfifo(path.as_ptr(), 0o600) }, 0);
        }
        assert_eq!(dirs.query().unwrap(), home_log);
        assert!(open_debug_log(true, || dirs.query()).is_none());
        assert_eq!(names(&dirs.system), [LOG_NAME]);
        assert_eq!(names(home_log.parent().unwrap()), [LOG_NAME]);
    }

    #[test]
    fn a_path_that_becomes_unusable_is_refused_without_creating_another_log() {
        let dirs = LogDirs::new();
        let selected = dirs.query().unwrap();
        let parent = selected.parent().unwrap();
        fs::create_dir_all(&selected).unwrap();
        assert!(open_debug_log(true, || Ok(selected.clone())).is_none());
        assert!(selected.is_dir());
        assert_eq!(names(parent), [LOG_NAME]);
    }
}
