//! Configuration management for SedX
//!
//! SedX stores configuration in ~/.sedx/config.toml

use crate::path_policy::{self, FileIdentity};
use crate::terminal_text::{visible, visible_path};
use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};
use std::fs::{File, Permissions};
use std::io::{ErrorKind, Write};
use std::path::{Path, PathBuf};
use tempfile::NamedTempFile;

const CONFIG_BYTES: u64 = 1024 * 1024;

/// SedX configuration
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Config {
    /// Backup settings
    #[serde(default)]
    pub backup: BackupConfig,

    /// Compatibility settings
    #[serde(default)]
    pub compatibility: CompatibilityConfig,

    /// Processing settings
    #[serde(default)]
    pub processing: ProcessingConfig,
}

#[allow(clippy::derivable_impls)]
impl Default for Config {
    fn default() -> Self {
        Self {
            backup: BackupConfig::default(),
            compatibility: CompatibilityConfig::default(),
            processing: ProcessingConfig::default(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BackupConfig {
    /// Maximum total backup size in decimal GB
    #[serde(default = "default_max_size_gb")]
    pub max_size_gb: Option<f64>,

    /// Legacy setting accepted for existing configurations. Backup staging uses actual available bytes.
    #[serde(default = "default_max_disk_usage_percent")]
    pub max_disk_usage_percent: Option<f64>,

    /// Maximum age of a snapshot in days.
    #[serde(default = "default_keep_days")]
    pub keep_days: u32,

    /// Maximum number of snapshots.
    #[serde(default = "default_keep_operations")]
    pub keep_operations: usize,

    /// Custom backup directory
    #[serde(default)]
    pub backup_dir: Option<String>,
}

impl Default for BackupConfig {
    fn default() -> Self {
        Self {
            max_size_gb: Some(2.0),
            max_disk_usage_percent: Some(60.0),
            keep_days: default_keep_days(),
            keep_operations: default_keep_operations(),
            backup_dir: None,
        }
    }
}

impl BackupConfig {
    pub fn max_bytes(&self) -> u64 {
        (self.max_size_gb.unwrap_or(2.0) * 1_000_000_000.0) as u64
    }
}

fn default_keep_days() -> u32 {
    7
}

fn default_keep_operations() -> usize {
    50
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CompatibilityConfig {
    /// Regex mode: "pcre", "ere", or "bre"
    #[serde(default = "default_mode")]
    pub mode: Option<String>,

    /// Show incompatibility warnings
    #[serde(default = "default_show_warnings")]
    pub show_warnings: Option<bool>,
}

impl Default for CompatibilityConfig {
    fn default() -> Self {
        Self {
            mode: Some("pcre".to_string()),
            show_warnings: Some(true),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ProcessingConfig {
    /// Number of context lines to show
    #[serde(default = "default_context_lines")]
    pub context_lines: Option<usize>,

    /// File streaming threshold and buffered-stdin byte limit in MiB
    #[serde(default = "default_max_memory_mb")]
    pub max_memory_mb: Option<usize>,

    /// Enable streaming mode
    #[serde(default = "default_streaming")]
    pub streaming: Option<bool>,

    /// Enable debug logging to file
    #[serde(default)]
    pub debug: Option<bool>,
}

impl Default for ProcessingConfig {
    fn default() -> Self {
        Self {
            context_lines: Some(2),
            max_memory_mb: Some(100),
            streaming: Some(true),
            debug: Some(false),
        }
    }
}

// Default functions for serde
fn default_max_size_gb() -> Option<f64> {
    Some(2.0)
}
fn default_max_disk_usage_percent() -> Option<f64> {
    Some(60.0)
}
fn default_mode() -> Option<String> {
    Some("pcre".to_string())
}
fn default_show_warnings() -> Option<bool> {
    Some(true)
}
fn default_context_lines() -> Option<usize> {
    Some(2)
}
fn default_max_memory_mb() -> Option<usize> {
    Some(100)
}
fn default_streaming() -> Option<bool> {
    Some(true)
}

/// Get the configuration file path
pub fn config_file_path() -> Result<PathBuf> {
    Ok(config_directory_at(&crate::backup_manager::sedx_home()?)?.join("config.toml"))
}

fn config_directory_at(state_dir: &Path) -> Result<PathBuf> {
    let directory =
        path_policy::resolve_system_directory_alias(&std::path::absolute(state_dir)?.join(".sedx"));
    #[cfg(unix)]
    path_policy::trusted_store_path(&directory, true).with_context(|| {
        format!(
            "Cannot use configuration directory {}",
            visible_path(&directory)
        )
    })?;
    #[cfg(not(unix))]
    path_policy::create_directory(&directory)?;
    Ok(directory)
}

fn stage_config(path: &Path, content: &str) -> Result<NamedTempFile> {
    crate::metadata_limits::check_bytes(path, content.len() as u64, CONFIG_BYTES)?;
    let mut staged = NamedTempFile::new_in(path.parent().context("Config path has no parent")?)?;
    // Drop inherited entries before setting the final mode, which can unmask them.
    #[cfg(target_os = "linux")]
    {
        use std::os::unix::fs::PermissionsExt;

        linux_acl::replace(staged.as_file(), None)
            .context("Cannot clear inherited configuration ACL")?;
        // A default ACL can also remove the owner's access at creation.
        staged
            .as_file()
            .set_permissions(Permissions::from_mode(0o600))?;
    }
    staged.write_all(content.as_bytes())?;
    Ok(staged)
}

fn create_default_if_missing(path: &Path) -> Result<()> {
    if path_policy::validate_file(path)?.is_none() {
        let staged = stage_config(path, get_default_config_content())?;
        staged.as_file().sync_all()?;
        if let Err(error) = staged.persist_noclobber(path)
            && error.error.kind() != ErrorKind::AlreadyExists
        {
            return Err(error.into());
        }
    }
    Ok(())
}

#[derive(PartialEq)]
struct ConfigSnapshot {
    text: String,
    identity: FileIdentity,
    permissions: Permissions,
    modified: std::time::SystemTime,
    #[cfg(unix)]
    group: u32,
    #[cfg(unix)]
    changed: (i64, i64),
    #[cfg(target_os = "linux")]
    acl: Option<Vec<u8>>,
}

#[cfg(target_os = "linux")]
pub(crate) mod linux_acl {
    use std::fs::File;
    use std::io;
    use std::os::fd::AsRawFd;
    use std::os::unix::ffi::OsStrExt;
    use std::path::Path;

    const ACCESS_ACL: &std::ffi::CStr = c"system.posix_acl_access";

    fn acl_unavailable(error: &io::Error) -> bool {
        matches!(error.raw_os_error(), Some(libc::ENODATA | libc::EOPNOTSUPP))
    }

    pub(super) fn clear_default(directory: &Path) -> io::Result<()> {
        let path = std::ffi::CString::new(directory.as_os_str().as_bytes())?;
        // SAFETY: both strings are NUL-terminated. Do not follow a final symlink.
        if unsafe { libc::lremovexattr(path.as_ptr(), c"system.posix_acl_default".as_ptr()) } < 0 {
            let error = io::Error::last_os_error();
            if !acl_unavailable(&error) {
                return Err(error);
            }
        }
        Ok(())
    }

    pub(crate) fn read(file: &File) -> io::Result<Option<Vec<u8>>> {
        let fd = file.as_raw_fd();
        // SAFETY: the descriptor and name are valid. A null buffer asks for the size.
        let size = unsafe { libc::fgetxattr(fd, ACCESS_ACL.as_ptr(), std::ptr::null_mut(), 0) };
        if size < 0 {
            let error = io::Error::last_os_error();
            return if acl_unavailable(&error) {
                Ok(None)
            } else {
                Err(error)
            };
        }

        let mut acl = vec![0_u8; size as usize];
        // SAFETY: the buffer is writable for its full length and the descriptor is live.
        let read =
            unsafe { libc::fgetxattr(fd, ACCESS_ACL.as_ptr(), acl.as_mut_ptr().cast(), acl.len()) };
        if read < 0 {
            return Err(io::Error::last_os_error());
        }
        acl.truncate(read as usize);
        Ok(Some(acl))
    }

    pub(crate) fn replace(file: &File, acl: Option<&[u8]>) -> io::Result<()> {
        let fd = file.as_raw_fd();
        if let Some(acl) = acl {
            // SAFETY: the descriptor, name and input buffer are valid for the call.
            if unsafe {
                libc::fsetxattr(fd, ACCESS_ACL.as_ptr(), acl.as_ptr().cast(), acl.len(), 0)
            } < 0
            {
                return Err(io::Error::last_os_error());
            }
        // SAFETY: the descriptor and attribute name are valid.
        } else if unsafe { libc::fremovexattr(fd, ACCESS_ACL.as_ptr()) } < 0 {
            let error = io::Error::last_os_error();
            if !acl_unavailable(&error) {
                return Err(error);
            }
        }
        Ok(())
    }
}

fn read_snapshot(path: &Path) -> Result<Option<ConfigSnapshot>> {
    #[cfg(unix)]
    use std::os::unix::fs::MetadataExt;

    let Some(_) = path_policy::validate_file(path)? else {
        return Ok(None);
    };
    let file = path_policy::open_regular_file(path)?;
    let metadata = file.metadata()?;
    #[cfg(unix)]
    path_policy::validate_config_access(path, &metadata)?;
    let bytes = crate::metadata_limits::read_open_file(&file, path, CONFIG_BYTES)
        .with_context(|| format!("Cannot read configuration {}", visible_path(path)))?;
    let text = String::from_utf8(bytes)
        .with_context(|| format!("Invalid UTF-8 in configuration {}", visible_path(path)))?;
    Ok(Some(ConfigSnapshot {
        text,
        identity: FileIdentity::of(&file)?,
        permissions: metadata.permissions(),
        modified: metadata.modified()?,
        #[cfg(unix)]
        group: metadata.gid(),
        #[cfg(unix)]
        changed: (metadata.ctime(), metadata.ctime_nsec()),
        #[cfg(target_os = "linux")]
        acl: linux_acl::read(&file)
            .with_context(|| format!("Cannot read configuration ACL at {}", visible_path(path)))?,
    }))
}

impl ConfigSnapshot {
    fn apply_access(&self, file: &File) -> Result<()> {
        #[cfg(unix)]
        {
            use std::os::fd::AsRawFd;
            use std::os::unix::fs::MetadataExt;

            if file.metadata()?.gid() != self.group {
                // SAFETY: the descriptor is live. The uid sentinel keeps the owner.
                let result =
                    unsafe { libc::fchown(file.as_raw_fd(), libc::uid_t::MAX, self.group) };
                if result < 0 {
                    return Err(std::io::Error::last_os_error())
                        .context("Cannot preserve configuration group");
                }
            }
        }
        #[cfg(target_os = "linux")]
        // Install named entries before exposing the original mode's group class.
        linux_acl::replace(file, self.acl.as_deref())
            .context("Cannot preserve configuration ACL")?;
        file.set_permissions(self.permissions.clone())
            .context("Cannot preserve configuration mode")?;
        ensure!(
            file.metadata()?.permissions() == self.permissions,
            "Cannot preserve configuration mode"
        );
        #[cfg(target_os = "linux")]
        ensure!(
            linux_acl::read(file).context("Cannot verify staged configuration ACL")? == self.acl,
            "Cannot preserve configuration ACL"
        );
        Ok(())
    }
}

fn parse_config(path: &Path, text: &str) -> Result<Config> {
    toml::from_str(text)
        .with_context(|| format!("Cannot read configuration {}", visible_path(path)))
}

fn validate_config_text(path: &Path, text: &str) -> Result<()> {
    let config = parse_config(path, text)?;
    validate_config(&config)
        .with_context(|| format!("Invalid configuration {}", visible_path(path)))
}

fn save_config_text(path: &Path, original: Option<&ConfigSnapshot>, text: &str) -> Result<()> {
    let parent = path.parent().context("Config path has no parent")?;
    #[cfg(unix)]
    ensure!(
        path_policy::trusted_store_path(parent, false)?,
        "Config directory disappeared during editing"
    );
    if original.is_some_and(|snapshot| snapshot.text == text) {
        return ensure_current_config(path, original);
    }

    // Use a stable lock path because successful saves replace the config inode.
    let lock_path = parent.join(".config.lock");
    #[cfg(target_os = "linux")]
    if path_policy::validate_file(&lock_path)?.is_none() {
        // Publish the lock only after restoring owner access so other editors
        // can open it as soon as it appears.
        let staged = stage_config(&lock_path, "")?;
        if let Err(error) = staged.persist_noclobber(&lock_path)
            && error.error.kind() != ErrorKind::AlreadyExists
        {
            return Err(error.into());
        }
    }
    let lock = path_policy::open_private_output(&lock_path)?;
    fs2::FileExt::lock_exclusive(&lock).context("Failed to lock the configuration")?;
    ensure_current_config(path, original)?;

    let staged = stage_config(path, text)?;
    if let Some(snapshot) = original {
        snapshot.apply_access(staged.as_file())?;
    }
    staged.as_file().sync_all()?;
    // Check again after staging to detect edits from programs outside SedX.
    ensure_current_config(path, original)?;
    if original.is_some() {
        staged.persist(path)?;
    } else {
        staged.persist_noclobber(path)?;
    }
    Ok(())
}

fn ensure_current_config(path: &Path, original: Option<&ConfigSnapshot>) -> Result<()> {
    ensure!(
        read_snapshot(path)?.as_ref() == original,
        "Configuration changed during editing: {}",
        visible_path(path)
    );
    Ok(())
}

#[allow(dead_code, reason = "used by the CLI build of this module")]
pub(crate) fn edit_config_at(
    state_dir: &Path,
    edit: impl FnOnce(&Path) -> Result<()>,
) -> Result<()> {
    let directory = config_directory_at(state_dir)?;
    let path = directory.join("config.toml");
    let original = read_snapshot(&path)?;
    let initial_text = original
        .as_ref()
        .map(|snapshot| snapshot.text.as_str())
        .unwrap_or(get_default_config_content());
    let mut builder = tempfile::Builder::new();
    builder.prefix(".config-edit-");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        builder.permissions(Permissions::from_mode(0o700));
    }
    let workspace = builder.tempdir_in(&directory)?;
    #[cfg(target_os = "linux")]
    {
        use std::os::unix::fs::PermissionsExt;

        // Restore owner traversal and prevent the draft and the editor's
        // replacement files from inheriting the configuration directory's ACL.
        std::fs::set_permissions(workspace.path(), Permissions::from_mode(0o700))
            .context("Cannot set configuration draft directory permissions")?;
        linux_acl::clear_default(workspace.path())
            .context("Cannot clear inherited configuration draft directory ACL")?;
    }
    let draft = workspace.path().join("config.toml");
    path_policy::open_private_output(&draft)?.write_all(initial_text.as_bytes())?;

    edit(&draft).with_context(|| format!("Cannot edit configuration {}", visible_path(&path)))?;
    let edited = read_snapshot(&draft)?
        .with_context(|| format!("Editor removed the draft for {}", visible_path(&path)))?;
    validate_config_text(&path, &edited.text)?;
    workspace.close()?;

    save_config_text(&path, original.as_ref(), &edited.text)
        .with_context(|| format!("Cannot save configuration {}", visible_path(&path)))
}

/// Get the default configuration file content with comments
fn get_default_config_content() -> &'static str {
    r#"# SedX Configuration File
#
# This file controls default behavior for SedX. Values set here can be
# overridden by command-line flags.
#
# For more information, run: sedx config --help

[backup]
# Total backup size limit in decimal GB (2 GB = 2,000,000,000 bytes).
max_size_gb = 2
keep_days = 7
keep_operations = 50

# Custom backup directory (optional)
# Uncomment to use a custom backup location instead of ~/.sedx/backups/
# Useful when your home directory has limited space.
#backup_dir = "/mnt/backups/sedx"

[compatibility]
# Regex mode: "pcre" (default), "ere", or "bre"
# pcre - Perl-Compatible Regular Expressions (most modern, powerful)
# ere  - Extended Regular Expressions (like sed -E)
# bre  - Basic Regular Expressions (like GNU sed, maximum compatibility)
mode = "pcre"

# Show incompatibility warnings (default: true)
# Display warnings when using features that differ from GNU sed.
show_warnings = true

[processing]
# Number of context lines to show around changes (default: 2, max: 10)
# More context makes it easier to understand changes, but uses more memory.
context_lines = 2

# Compatible scripts use streaming at or above this file size in MiB (default: 100).
# Buffered stdin input is rejected above this many bytes.
max_memory_mb = 100

# Request streaming below the threshold too (default: true).
# Branching and file I/O still use the in-memory processor.
streaming = true

# Enable debug logging (default: false)
# When true, operations are logged to the path shown by sedx config --log-path
# Logs include: expression, status, files processed, errors, and execution time
debug = false
"#
}

/// Save the default commented configuration file
#[allow(dead_code, reason = "public library API")]
pub fn save_default_config() -> Result<()> {
    let config_path = config_file_path()?;

    create_default_if_missing(&config_path)?;
    read_config_file(&config_path)?;
    Ok(())
}

/// Load configuration from file, creating default if needed
///
/// If the config file doesn't exist, creates it with defaults and returns them.
/// Invalid configuration is reported to prevent silent policy changes.
pub fn load_config() -> Result<Config> {
    load_config_at(&crate::backup_manager::sedx_home()?)
}

pub fn load_config_at(state_dir: &Path) -> Result<Config> {
    let path = config_directory_at(state_dir)?.join("config.toml");
    create_default_if_missing(&path)?;
    read_config_file(&path)
}

/// Read an existing configuration without creating the directory or defaults.
pub(crate) fn read_config_at(state_dir: &Path) -> Result<Option<Config>> {
    let directory = crate::path_policy::resolve_system_directory_alias(
        &std::path::absolute(state_dir)?.join(".sedx"),
    );
    #[cfg(unix)]
    let recovery_hint = || {
        format!(
            "Cannot use SedX configuration at {}. To recover verified backups, set SEDX_HOME to a new directory you own with no group or other write access and pass --backup-dir with the protected recovery store.",
            directory.display()
        )
    };
    #[cfg(unix)]
    if !crate::path_policy::trusted_store_path(&directory, false).with_context(recovery_hint)? {
        return Ok(None);
    }

    let path = directory.join("config.toml");
    match crate::path_policy::validate_file(&path) {
        Ok(Some(metadata)) => {
            #[cfg(unix)]
            crate::path_policy::validate_config_access(&path, &metadata)
                .with_context(recovery_hint)?;
            #[cfg(not(unix))]
            let _ = metadata;
            read_config_file(&path).map(Some)
        }
        Ok(None) => Ok(None),
        Err(error)
            if error
                .downcast_ref::<std::io::Error>()
                .is_some_and(|error| error.kind() == std::io::ErrorKind::NotFound) =>
        {
            Ok(None)
        }
        #[cfg(unix)]
        Err(error) => Err(error).with_context(recovery_hint),
        #[cfg(not(unix))]
        Err(error) => Err(error),
    }
}

#[allow(dead_code, reason = "used by the CLI build of this module")]
pub(crate) fn read_config_text(path: &Path) -> Result<String> {
    let snapshot = read_snapshot(path)?
        .with_context(|| format!("Configuration file missing: {}", visible_path(path)))?;
    Ok(snapshot.text)
}

fn read_config_file(path: &Path) -> Result<Config> {
    parse_config(path, &read_config_text(path)?)
}

/// Ensure a configuration exists and can be parsed, without rewriting it.
#[allow(dead_code, reason = "public library API")]
pub fn ensure_complete_config() -> Result<()> {
    load_config()?;
    Ok(())
}

/// Save configuration to file
#[allow(dead_code, reason = "public library API")]
pub fn save_config(config: &Config) -> Result<()> {
    let path = config_file_path()?;
    validate_config(config)?;
    let original = read_snapshot(&path)?;
    let text = toml::to_string_pretty(config).context("Failed to serialize config")?;
    save_config_text(&path, original.as_ref(), &text)
        .with_context(|| format!("Cannot save configuration {}", visible_path(&path)))
}

/// Validate configuration values
pub fn validate_config(config: &Config) -> Result<()> {
    // Validate backup settings
    if let Some(max_gb) = config.backup.max_size_gb
        && (!max_gb.is_finite() || max_gb < 0.0 || max_gb * 1_000_000_000.0 >= u64::MAX as f64)
    {
        anyhow::bail!(
            "Invalid max_size_gb: {} (must be finite, nonnegative and fit in a byte count)",
            max_gb
        );
    }

    if let Some(max_percent) = config.backup.max_disk_usage_percent
        && !(0.0..=100.0).contains(&max_percent)
    {
        anyhow::bail!(
            "Invalid max_disk_usage_percent: {} (must be 0-100)",
            max_percent
        );
    }

    // Validate compatibility mode
    if let Some(mode) = &config.compatibility.mode
        && !["pcre", "ere", "bre"].contains(&mode.as_str())
    {
        anyhow::bail!(
            "Invalid mode: {} (must be 'pcre', 'ere', or 'bre')",
            visible(mode)
        );
    }

    // Validate processing settings
    if let Some(context) = config.processing.context_lines
        && context > 10
    {
        anyhow::bail!("Invalid context_lines: {} (max 10)", context);
    }

    if let Some(max_mb) = config.processing.max_memory_mb
        && max_mb < 10
    {
        anyhow::bail!("Invalid max_memory_mb: {} (min 10 MB)", max_mb);
    }

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use tempfile::TempDir;

    // Helper function to create a temporary config directory for testing
    fn setup_temp_config_dir() -> TempDir {
        TempDir::new().expect("Failed to create temp dir")
    }

    // =========================================================================
    // Config::default() and Default trait tests
    // =========================================================================

    #[test]
    fn test_default_config() {
        let config = Config::default();
        assert_eq!(config.backup.max_size_gb, Some(2.0));
        assert_eq!(config.backup.max_disk_usage_percent, Some(60.0));
        assert_eq!(config.compatibility.mode, Some("pcre".to_string()));
        assert_eq!(config.compatibility.show_warnings, Some(true));
        assert_eq!(config.processing.context_lines, Some(2));
        assert_eq!(config.processing.max_memory_mb, Some(100));
        assert_eq!(config.processing.streaming, Some(true));
        assert_eq!(config.processing.debug, Some(false));
    }

    // =========================================================================
    // validate_config() tests
    // =========================================================================

    #[test]
    fn test_validate_config_valid() {
        let config = Config::default();
        assert!(validate_config(&config).is_ok());
    }

    #[test]
    fn test_validate_config_valid_boundary_values() {
        let mut config = Config::default();
        // Test boundary values that should be valid
        config.backup.max_size_gb = Some(0.0); // Zero is allowed (no limit)
        config.backup.max_disk_usage_percent = Some(0.0); // Zero is allowed
        config.backup.max_disk_usage_percent = Some(100.0); // 100% is allowed
        config.processing.context_lines = Some(10); // Max is allowed
        config.processing.max_memory_mb = Some(10); // Min is allowed
        assert!(validate_config(&config).is_ok());
    }

    #[test]
    fn test_validate_config_invalid_max_size_gb_negative() {
        let mut config = Config::default();
        config.backup.max_size_gb = Some(-1.0);
        let result = validate_config(&config);
        assert!(result.is_err());
        assert!(result.unwrap_err().to_string().contains("max_size_gb"));
    }

    #[test]
    fn test_validate_config_invalid_max_size_gb_very_negative() {
        let mut config = Config::default();
        config.backup.max_size_gb = Some(-999.0);
        let result = validate_config(&config);
        assert!(result.is_err());
    }

    #[test]
    fn test_validate_config_invalid_max_disk_usage_percent_negative() {
        let mut config = Config::default();
        config.backup.max_disk_usage_percent = Some(-1.0);
        let result = validate_config(&config);
        assert!(result.is_err());
        assert!(
            result
                .unwrap_err()
                .to_string()
                .contains("max_disk_usage_percent")
        );
    }

    #[test]
    fn test_validate_config_invalid_max_disk_usage_percent_over_100() {
        let mut config = Config::default();
        config.backup.max_disk_usage_percent = Some(101.0);
        let result = validate_config(&config);
        assert!(result.is_err());
        assert!(
            result
                .unwrap_err()
                .to_string()
                .contains("max_disk_usage_percent")
        );
    }

    #[test]
    fn test_validate_config_invalid_max_disk_usage_percent_very_large() {
        let mut config = Config::default();
        config.backup.max_disk_usage_percent = Some(9999.0);
        let result = validate_config(&config);
        assert!(result.is_err());
    }

    #[test]
    fn test_validate_config_invalid_mode() {
        let mut config = Config::default();
        config.compatibility.mode = Some("invalid".to_string());
        let result = validate_config(&config);
        assert!(result.is_err());
        assert!(result.unwrap_err().to_string().contains("mode"));
    }

    #[test]
    fn test_validate_config_all_valid_modes() {
        let modes = vec!["pcre", "ere", "bre"];
        for mode in modes {
            let mut config = Config::default();
            config.compatibility.mode = Some(mode.to_string());
            assert!(
                validate_config(&config).is_ok(),
                "Mode '{}' should be valid",
                mode
            );
        }
    }

    #[test]
    fn test_validate_config_invalid_mode_empty() {
        let mut config = Config::default();
        config.compatibility.mode = Some("".to_string());
        let result = validate_config(&config);
        assert!(result.is_err());
    }

    #[test]
    fn test_validate_config_invalid_mode_case_sensitive() {
        let mut config = Config::default();
        config.compatibility.mode = Some("PCRE".to_string()); // uppercase
        let result = validate_config(&config);
        assert!(result.is_err());
    }

    #[test]
    fn test_validate_config_invalid_context_lines() {
        let mut config = Config::default();
        config.processing.context_lines = Some(11); // Max is 10
        let result = validate_config(&config);
        assert!(result.is_err());
        assert!(result.unwrap_err().to_string().contains("context_lines"));
    }

    #[test]
    fn test_validate_config_invalid_context_lines_very_large() {
        let mut config = Config::default();
        config.processing.context_lines = Some(9999);
        let result = validate_config(&config);
        assert!(result.is_err());
    }

    #[test]
    fn test_validate_config_invalid_max_memory_mb() {
        let mut config = Config::default();
        config.processing.max_memory_mb = Some(9); // Min is 10
        let result = validate_config(&config);
        assert!(result.is_err());
        assert!(result.unwrap_err().to_string().contains("max_memory_mb"));
    }

    #[test]
    fn test_validate_config_multiple_invalid_fields() {
        let mut config = Config::default();
        config.backup.max_size_gb = Some(-1.0);
        config.compatibility.mode = Some("bad".to_string());
        // Should fail on first error (max_size_gb)
        let result = validate_config(&config);
        assert!(result.is_err());
        assert!(result.unwrap_err().to_string().contains("max_size_gb"));
    }

    #[test]
    fn test_validate_config_optional_fields_none() {
        // All Optional fields can be None
        let config = Config {
            backup: BackupConfig {
                max_size_gb: None,
                max_disk_usage_percent: None,
                backup_dir: None,
                ..BackupConfig::default()
            },
            compatibility: CompatibilityConfig {
                mode: None,
                show_warnings: None,
            },
            processing: ProcessingConfig {
                context_lines: None,
                max_memory_mb: None,
                streaming: None,
                debug: None,
            },
        };
        assert!(validate_config(&config).is_ok());
    }

    // =========================================================================
    // save_config() and round-trip tests
    // =========================================================================

    #[test]
    fn test_config_to_toml() {
        let config = Config::default();
        let toml_str = toml::to_string_pretty(&config).unwrap();
        assert!(toml_str.contains("[backup]"));
        assert!(toml_str.contains("[compatibility]"));
        assert!(toml_str.contains("[processing]"));
    }

    #[test]
    fn test_config_serialize_deserialize_roundtrip() {
        let original = Config::default();
        let toml_str = toml::to_string_pretty(&original).unwrap();
        let deserialized: Config = toml::from_str(&toml_str).unwrap();
        assert_eq!(original.backup.max_size_gb, deserialized.backup.max_size_gb);
        assert_eq!(
            original.backup.max_disk_usage_percent,
            deserialized.backup.max_disk_usage_percent
        );
        assert_eq!(original.compatibility.mode, deserialized.compatibility.mode);
        assert_eq!(
            original.compatibility.show_warnings,
            deserialized.compatibility.show_warnings
        );
        assert_eq!(
            original.processing.context_lines,
            deserialized.processing.context_lines
        );
        assert_eq!(
            original.processing.max_memory_mb,
            deserialized.processing.max_memory_mb
        );
        assert_eq!(
            original.processing.streaming,
            deserialized.processing.streaming
        );
    }

    #[test]
    fn test_config_serialize_with_custom_values() {
        let config = Config {
            backup: BackupConfig {
                max_size_gb: Some(5.5),
                max_disk_usage_percent: Some(80.0),
                backup_dir: Some("/custom/path".to_string()),
                ..BackupConfig::default()
            },
            compatibility: CompatibilityConfig {
                mode: Some("ere".to_string()),
                show_warnings: Some(false),
            },
            processing: ProcessingConfig {
                context_lines: Some(5),
                max_memory_mb: Some(200),
                streaming: Some(false),
                debug: Some(false),
            },
        };
        let toml_str = toml::to_string_pretty(&config).unwrap();
        assert!(toml_str.contains("max_size_gb = 5.5"));
        assert!(toml_str.contains("max_disk_usage_percent = 80"));
        assert!(toml_str.contains("backup_dir = \"/custom/path\""));
        assert!(toml_str.contains("mode = \"ere\""));
        assert!(toml_str.contains("show_warnings = false"));
        assert!(toml_str.contains("context_lines = 5"));
        assert!(toml_str.contains("max_memory_mb = 200"));
        assert!(toml_str.contains("streaming = false"));
    }

    #[test]
    fn test_config_parse_partial_toml_uses_defaults() {
        let partial_toml = r#"
            [backup]
            max_size_gb = 10.0

            [compatibility]
            mode = "bre"
        "#;
        let config: Config = toml::from_str(partial_toml).unwrap();
        // Custom values
        assert_eq!(config.backup.max_size_gb, Some(10.0));
        assert_eq!(config.compatibility.mode, Some("bre".to_string()));
        // Default values for unspecified fields
        assert_eq!(config.backup.max_disk_usage_percent, Some(60.0)); // default
        assert_eq!(config.compatibility.show_warnings, Some(true)); // default
        assert_eq!(config.processing.context_lines, Some(2)); // default
    }

    #[test]
    fn test_config_parse_empty_toml_all_defaults() {
        let empty_toml = "";
        let config: Config = toml::from_str(empty_toml).unwrap();
        assert_eq!(config.backup.max_size_gb, Some(2.0)); // default
        assert_eq!(config.backup.max_disk_usage_percent, Some(60.0)); // default
        assert_eq!(config.compatibility.mode, Some("pcre".to_string())); // default
        assert_eq!(config.compatibility.show_warnings, Some(true)); // default
        assert_eq!(config.processing.context_lines, Some(2)); // default
        assert_eq!(config.processing.max_memory_mb, Some(100)); // default
        assert_eq!(config.processing.streaming, Some(true)); // default
    }

    #[test]
    fn test_config_parse_invalid_toml_fails() {
        let invalid_toml = r#"
            [backup
            max_size_gb = this is not valid
        "#;
        let result: Result<Config, _> = toml::from_str(invalid_toml);
        assert!(result.is_err());
    }

    #[test]
    fn test_config_parse_invalid_value_type_fails() {
        let invalid_toml = r#"
            [backup]
            max_size_gb = "not a number"
        "#;
        let result: Result<Config, _> = toml::from_str(invalid_toml);
        assert!(result.is_err());
    }

    #[test]
    fn edit_config_repairs_original_and_loads_custom_backup_settings() -> Result<()> {
        let home = setup_temp_config_dir();
        let directory = config_directory_at(home.path())?;
        let path = directory.join("config.toml");
        let repaired = "# retained\n[backup]\nbackup_dir = '/custom/backups'\nkeep_days = 3\n";
        let broken = format!("{repaired}broken = [");
        fs::write(&path, &broken)?;

        let error = edit_config_at(home.path(), |draft| {
            assert_eq!(fs::read_to_string(draft)?, broken);
            Ok(())
        })
        .unwrap_err();
        assert!(format!("{error:#}").contains("TOML parse error"));
        assert_eq!(fs::read_to_string(&path)?, broken);

        edit_config_at(home.path(), |draft| {
            assert_eq!(fs::read_to_string(draft)?, broken);
            fs::write(draft, repaired)?;
            Ok(())
        })?;
        assert_eq!(fs::read_to_string(&path)?, repaired);
        let config = load_config_at(home.path())?;
        assert_eq!(config.backup.keep_days, 3);
        assert_eq!(config.backup.backup_dir.as_deref(), Some("/custom/backups"));
        assert_eq!(fs::read_dir(directory)?.count(), 2);
        Ok(())
    }

    #[cfg(unix)]
    #[test]
    fn failed_staging_preserves_original_and_permissions() -> Result<()> {
        use std::os::unix::fs::PermissionsExt;

        // SAFETY: geteuid reads process credentials and takes no arguments.
        if unsafe { libc::geteuid() } == 0 {
            return Ok(());
        }
        let home = setup_temp_config_dir();
        let directory = config_directory_at(home.path())?;
        let path = directory.join("config.toml");
        fs::write(&path, "[backup]\nkeep_days = 3\n")?;
        fs::set_permissions(&path, Permissions::from_mode(0o640))?;
        path_policy::open_private_output(&directory.join(".config.lock"))?;
        let original = read_snapshot(&path)?.unwrap();

        fs::set_permissions(&directory, Permissions::from_mode(0o500))?;
        let result = save_config_text(&path, Some(&original), "[backup]\nkeep_days = 4\n");
        fs::set_permissions(&directory, Permissions::from_mode(0o700))?;

        assert_eq!(
            result
                .unwrap_err()
                .downcast_ref::<std::io::Error>()
                .unwrap()
                .kind(),
            ErrorKind::PermissionDenied
        );
        assert!(read_snapshot(&path)?.as_ref() == Some(&original));
        assert_eq!(fs::read_dir(directory)?.count(), 2);
        Ok(())
    }

    #[test]
    fn test_partial_config_fills_missing_fields() {
        // Test that partial config uses serde defaults
        let partial = r#"
            [backup]
            max_size_gb = 10.0
        "#;
        let config: Config = toml::from_str(partial).unwrap();

        assert_eq!(config.backup.max_size_gb, Some(10.0)); // Custom
        assert_eq!(config.backup.max_disk_usage_percent, Some(60.0)); // Default
        assert_eq!(config.compatibility.mode, Some("pcre".to_string())); // Default
        assert_eq!(config.processing.context_lines, Some(2)); // Default
    }

    // =========================================================================
    // load_config() behavior tests (simulated)
    // =========================================================================

    #[test]
    fn test_load_config_parses_valid_toml() {
        let valid_toml = r#"
            [backup]
            max_size_gb = 8.0
            max_disk_usage_percent = 70.0

            [compatibility]
            mode = "bre"
            show_warnings = false

            [processing]
            context_lines = 3
            max_memory_mb = 150
            streaming = true
        "#;

        let config: Config = toml::from_str(valid_toml).unwrap();
        assert_eq!(config.backup.max_size_gb, Some(8.0));
        assert_eq!(config.backup.max_disk_usage_percent, Some(70.0));
        assert_eq!(config.compatibility.mode, Some("bre".to_string()));
        assert_eq!(config.compatibility.show_warnings, Some(false));
        assert_eq!(config.processing.context_lines, Some(3));
        assert_eq!(config.processing.max_memory_mb, Some(150));
        assert_eq!(config.processing.streaming, Some(true));
    }

    #[test]
    fn test_load_config_handles_invalid_toml() {
        let invalid_toml = r#"
            [backup
            this is not valid toml syntax
        "#;

        let result: Result<Config, _> = toml::from_str(invalid_toml);
        assert!(result.is_err(), "Invalid TOML should fail to parse");
    }

    #[test]
    fn test_load_config_empty_section_uses_defaults() {
        let empty_sections = r#"
            [backup]

            [compatibility]

            [processing]
        "#;

        let config: Config = toml::from_str(empty_sections).unwrap();
        // All should use defaults
        assert_eq!(config.backup.max_size_gb, Some(2.0));
        assert_eq!(config.compatibility.mode, Some("pcre".to_string()));
        assert_eq!(config.processing.context_lines, Some(2));
    }

    // =========================================================================
    // Backup config tests
    // =========================================================================

    #[test]
    fn test_backup_config_default() {
        let config = BackupConfig::default();
        assert_eq!(config.max_size_gb, Some(2.0));
        assert_eq!(config.max_disk_usage_percent, Some(60.0));
        assert_eq!(config.backup_dir, None);
    }

    #[test]
    fn test_backup_config_with_custom_dir() {
        let config = BackupConfig {
            max_size_gb: Some(5.0),
            max_disk_usage_percent: Some(80.0),
            backup_dir: Some("/mnt/backups".to_string()),
            ..BackupConfig::default()
        };
        assert_eq!(config.max_size_gb, Some(5.0));
        assert_eq!(config.max_disk_usage_percent, Some(80.0));
        assert_eq!(config.backup_dir, Some("/mnt/backups".to_string()));
    }

    // =========================================================================
    // Compatibility config tests
    // =========================================================================

    #[test]
    fn test_compatibility_config_default() {
        let config = CompatibilityConfig::default();
        assert_eq!(config.mode, Some("pcre".to_string()));
        assert_eq!(config.show_warnings, Some(true));
    }

    #[test]
    fn test_compatibility_config_all_modes() {
        for mode in &["pcre", "ere", "bre"] {
            let config = CompatibilityConfig {
                mode: Some(mode.to_string()),
                show_warnings: Some(false),
            };
            assert_eq!(config.mode, Some(mode.to_string()));
        }
    }

    // =========================================================================
    // Processing config tests
    // =========================================================================

    #[test]
    fn test_processing_config_default() {
        let config = ProcessingConfig::default();
        assert_eq!(config.context_lines, Some(2));
        assert_eq!(config.max_memory_mb, Some(100));
        assert_eq!(config.streaming, Some(true));
    }

    #[test]
    fn test_processing_config_custom_values() {
        let config = ProcessingConfig {
            context_lines: Some(8),
            max_memory_mb: Some(500),
            streaming: Some(false),
            debug: Some(true),
        };
        assert_eq!(config.context_lines, Some(8));
        assert_eq!(config.max_memory_mb, Some(500));
        assert_eq!(config.streaming, Some(false));
        assert_eq!(config.debug, Some(true));
    }

    // =========================================================================
    // Edge case tests
    // =========================================================================

    #[test]
    fn test_config_with_floating_point_precision() {
        let toml_str = r#"
            [backup]
            max_size_gb = 2.5
            max_disk_usage_percent = 66.6666666667
        "#;
        let config: Config = toml::from_str(toml_str).unwrap();
        assert_eq!(config.backup.max_size_gb, Some(2.5));
        assert!((config.backup.max_disk_usage_percent.unwrap() - 66.6666666667).abs() < 0.0001);
    }

    #[test]
    fn test_config_zero_values() {
        let toml_str = r#"
            [backup]
            max_size_gb = 0.0
            max_disk_usage_percent = 0.0
        "#;
        let config: Config = toml::from_str(toml_str).unwrap();
        assert_eq!(config.backup.max_size_gb, Some(0.0));
        assert_eq!(config.backup.max_disk_usage_percent, Some(0.0));
        // Zero values should be valid
        assert!(validate_config(&config).is_ok());
    }

    #[test]
    fn test_config_very_large_values() {
        let mut config = Config::default();
        config.backup.max_size_gb = Some(999999.0);
        config.backup.max_disk_usage_percent = Some(100.0); // Max valid
        config.processing.max_memory_mb = Some(999999);
        assert!(validate_config(&config).is_ok());
    }

    #[test]
    fn test_config_mode_variations_invalid() {
        let invalid_modes = vec![
            "PCRE",
            "PCre",
            "ERE",
            "BRE",
            "pcre2",
            "regex",
            "javascript",
            "",
            "pcre ", // trailing space
            " pcre", // leading space
        ];
        for mode in invalid_modes {
            let mut config = Config::default();
            config.compatibility.mode = Some(mode.to_string());
            assert!(
                validate_config(&config).is_err(),
                "Mode '{}' should be invalid",
                mode
            );
        }
    }

    #[test]
    fn test_config_comment_preservation_in_output() {
        // When we save config, comments are lost (TOML limitation)
        // But the values should be preserved
        let commented_toml = r#"
            # This is a comment
            [backup]
            max_size_gb = 5.0  # inline comment

            [compatibility]
            # Mode selection
            mode = "ere"
        "#;
        let config: Config = toml::from_str(commented_toml).unwrap();
        assert_eq!(config.backup.max_size_gb, Some(5.0));
        assert_eq!(config.compatibility.mode, Some("ere".to_string()));

        // Serialize and deserialize - values preserved, comments lost
        let toml_out = toml::to_string_pretty(&config).unwrap();
        let config2: Config = toml::from_str(&toml_out).unwrap();
        assert_eq!(config.backup.max_size_gb, config2.backup.max_size_gb);
        assert_eq!(config.compatibility.mode, config2.compatibility.mode);
    }

    #[test]
    fn test_config_serialize_order() {
        // TOML doesn't guarantee order, but all fields should be present
        let config = Config::default();
        let toml_str = toml::to_string_pretty(&config).unwrap();

        // Check all sections are present
        assert!(toml_str.contains("[backup]"));
        assert!(toml_str.contains("[compatibility]"));
        assert!(toml_str.contains("[processing]"));

        // Check key fields are present
        assert!(toml_str.contains("max_size_gb"));
        assert!(toml_str.contains("max_disk_usage_percent"));
        assert!(toml_str.contains("mode"));
        assert!(toml_str.contains("show_warnings"));
        assert!(toml_str.contains("context_lines"));
        assert!(toml_str.contains("max_memory_mb"));
        assert!(toml_str.contains("streaming"));
    }

    #[test]
    fn test_config_with_extra_fields_is_ignored() {
        // TOML with extra unknown fields should be ignored (flexible parsing)
        let toml_with_extra = r#"
            [backup]
            max_size_gb = 3.0
            unknown_field = "should be ignored"

            [compatibility]
            mode = "pcre"
            also_unknown = 123

            [processing]
            context_lines = 2
            another_unknown = true
        "#;
        let config: Config = toml::from_str(toml_with_extra).unwrap();
        assert_eq!(config.backup.max_size_gb, Some(3.0));
        assert_eq!(config.compatibility.mode, Some("pcre".to_string()));
        assert_eq!(config.processing.context_lines, Some(2));
    }

    #[test]
    fn test_config_all_option_none() {
        // Config where all Optional fields are None via Rust struct
        // In TOML, absent fields with serde(default) will use the default function values
        // To get None values, we create the struct directly
        let config = Config {
            backup: BackupConfig {
                max_size_gb: None,
                max_disk_usage_percent: None,
                backup_dir: None,
                ..BackupConfig::default()
            },
            compatibility: CompatibilityConfig {
                mode: None,
                show_warnings: None,
            },
            processing: ProcessingConfig {
                context_lines: None,
                max_memory_mb: None,
                streaming: None,
                debug: None,
            },
        };

        // Verify all fields are None
        assert_eq!(config.backup.max_size_gb, None);
        assert_eq!(config.backup.max_disk_usage_percent, None);
        assert_eq!(config.backup.backup_dir, None);
        assert_eq!(config.compatibility.mode, None);
        assert_eq!(config.compatibility.show_warnings, None);
        assert_eq!(config.processing.context_lines, None);
        assert_eq!(config.processing.max_memory_mb, None);
        assert_eq!(config.processing.streaming, None);

        // Verify it serializes correctly
        let toml_str = toml::to_string_pretty(&config).unwrap();
        // None values serialize as absent fields or with defaults
        let parsed: Config = toml::from_str(&toml_str).unwrap();
        // When parsed back, serde(default) functions provide default values
        assert!(parsed.backup.max_size_gb.is_some());
    }

    #[test]
    fn test_config_empty_sections_use_defaults() {
        // Empty sections in TOML should use default functions
        let toml_str = r#"
            [backup]
            [compatibility]
            [processing]
        "#;
        let config: Config = toml::from_str(toml_str).unwrap();
        // All fields should have their default values from default functions
        assert_eq!(config.backup.max_size_gb, Some(2.0));
        assert_eq!(config.backup.max_disk_usage_percent, Some(60.0));
        assert_eq!(config.compatibility.mode, Some("pcre".to_string()));
        assert_eq!(config.compatibility.show_warnings, Some(true));
        assert_eq!(config.processing.context_lines, Some(2));
        assert_eq!(config.processing.max_memory_mb, Some(100));
        assert_eq!(config.processing.streaming, Some(true));
    }
}
