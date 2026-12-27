//! Error helper functions for creating actionable error messages

use crate::terminal_text::{shell_path_arg, visible_path};
use std::io;
use std::path::Path;

/// Check if an IO error is a permission denied error
pub fn is_permission_denied(err: &io::Error) -> bool {
    err.kind() == io::ErrorKind::PermissionDenied
}

/// Check if an IO error is a "not found" error
pub fn is_not_found(err: &io::Error) -> bool {
    err.kind() == io::ErrorKind::NotFound
}

/// Create an enhanced error message for file permission issues
pub fn permission_error(path: &Path, operation: &str) -> String {
    let parent_dir = path
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));

    format!(
        "Permission denied when {} '{}'\n\n\
         Possible fixes:\n\
         1. Check file permissions: ls -l -- {}\n\
         2. If directory: Ensure write access with: chmod u+w -- {}\n\
         3. If owned by another user: Try with sudo (not recommended)\n\
         4. For backup operations: Use --no-backup to skip backup creation",
        operation,
        visible_path(path),
        shell_path_arg(path),
        shell_path_arg(parent_dir)
    )
}

/// Create an enhanced error message for file not found issues
pub fn not_found_error(path: &Path, context: &str) -> String {
    format!(
        "File not found: '{}'\n\n\
         Context: {}\n\n\
         Possible fixes:\n\
         1. Check the file path is correct\n\
         2. Use an absolute path if the relative path is ambiguous\n\
         3. Create the file first if it doesn't exist: touch -- {}\n\
         4. Check if the file exists in a different directory",
        visible_path(path),
        context,
        shell_path_arg(path)
    )
}

pub fn file_error(path: &Path, operation: &str, err: &io::Error) -> String {
    if is_permission_denied(err) {
        permission_error(path, operation)
    } else if is_not_found(err) {
        not_found_error(path, operation)
    } else {
        format!("Error when {} '{}': {}", operation, visible_path(path), err)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::ErrorKind;

    #[test]
    fn test_is_permission_denied() {
        let perm_err = io::Error::new(ErrorKind::PermissionDenied, "access denied");
        assert!(is_permission_denied(&perm_err));

        let not_found_err = io::Error::new(ErrorKind::NotFound, "not found");
        assert!(!is_permission_denied(&not_found_err));
    }

    #[test]
    fn test_is_not_found() {
        let not_found_err = io::Error::new(ErrorKind::NotFound, "not found");
        assert!(is_not_found(&not_found_err));

        let perm_err = io::Error::new(ErrorKind::PermissionDenied, "access denied");
        assert!(!is_not_found(&perm_err));
    }

    #[test]
    fn test_permission_error_formatting() {
        let path = Path::new("/tmp/test.txt");
        let msg = permission_error(path, "reading");
        assert!(msg.contains("Permission denied"));
        assert!(msg.contains("reading"));
        assert!(msg.contains("/tmp/test.txt"));
        assert!(msg.contains("Possible fixes"));
    }

    #[test]
    fn test_not_found_error_formatting() {
        let path = Path::new("/home/user/file.txt");
        let msg = not_found_error(path, "processing file");
        assert!(msg.contains("File not found"));
        assert!(msg.contains("/home/user/file.txt"));
        assert!(msg.contains("processing file"));
        assert!(msg.contains("Possible fixes"));
    }

    #[cfg(unix)]
    #[test]
    fn file_error_hints_pass_the_original_paths_to_shell_commands() {
        use std::ffi::OsStr;
        use std::os::unix::ffi::OsStrExt;
        use std::process::Command;
        use tempfile::TempDir;

        let home = TempDir::new().unwrap();
        for name in [
            b"plain".as_slice(),
            b"-option",
            b"quote' and backslash\\",
            "я\x1b[2J\r\t\n\u{9b}".as_bytes(),
            b"invalid-\xff",
        ] {
            let directory = Path::new(OsStr::from_bytes(name));
            // Only decode the shell argument. Filesystems such as APFS
            // cannot create every byte sequence valid in a Unix argument.
            let file = directory.join("file");
            let missing = not_found_error(&file, "reading");
            let denied = permission_error(&file, "reading");
            for (message, command, expected) in [
                (&missing, "touch ", file.as_os_str()),
                (&denied, "ls -l ", file.as_os_str()),
                (&denied, "chmod u+w ", directory.as_os_str()),
            ] {
                assert!(message.chars().all(|ch| ch == '\n' || !ch.is_control()));
                let hint = message
                    .lines()
                    .find_map(|line| line.split_once(command).map(|(_, arg)| arg))
                    .unwrap();
                // Decode just the printed shell argument in the test fixture.
                let output = Command::new("bash")
                    .current_dir(home.path())
                    .args(["-c", &format!("printf '%s\\0' {hint}")])
                    .output()
                    .unwrap();
                assert!(output.status.success(), "{hint:?}");
                assert_eq!(
                    output.stdout,
                    [b"--\0", expected.as_bytes(), b"\0"].concat()
                );
            }
        }

        let relative = permission_error(Path::new("file"), "reading");
        assert!(relative.contains("chmod u+w -- '.'\n"));
    }
}
