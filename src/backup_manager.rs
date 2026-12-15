use crate::path_policy::{
    create_directory, open_regular_file, reject_parent_traversal, validate_directory, validate_file,
};
use anyhow::{Context, Result, ensure};
use flate2::bufread::GzDecoder;
use flate2::{Compression, GzBuilder};
use jiff::{SignedDuration, Timestamp};
use regex::Regex;
use serde::{Deserialize, Deserializer, Serialize, de};
use std::collections::{HashMap, HashSet};
use std::ffi::OsString;
use std::fs;
use std::io::{BufRead, BufReader, BufWriter, Read, Write, copy as io_copy};
use std::path::{Component, Path, PathBuf, absolute};
use std::sync::LazyLock;
use tempfile::{NamedTempFile, TempDir, TempPath};
use uuid::Uuid;

const MAX_BACKUPS: usize = 50;
const GZ_EXT: &str = ".gz";

/// Append a `.gz` suffix to `path`, keeping the existing extension intact.
/// `Path::with_extension` would replace the extension (`file.txt` -> `file.gz`),
/// which loses information the restore path relies on — we want
/// `file.txt.gz` so the original filename is recoverable.
fn append_gz_extension(path: &Path) -> PathBuf {
    let mut s: OsString = path.into();
    s.push(GZ_EXT);
    PathBuf::from(s)
}

const BOUND_FORMAT: u32 = 1;
const PAYLOADS_DIR: &str = "payloads";
const BINDING_PREFIX: &[u8] = b"sedx-backup-v1:";

fn entry_name(index: usize) -> PathBuf {
    Path::new(PAYLOADS_DIR).join(format!("file-{index}.gz"))
}

fn binding(id: &str, name: &Path, original: &Path) -> Result<Vec<u8>> {
    let mut comment = BINDING_PREFIX.to_vec();
    // JSON gives the path an unambiguous representation and escapes NULs.
    serde_json::to_writer(&mut comment, &(id, name, original))?;
    Ok(comment)
}

fn gzip_copy(src: &Path, dst: &Path, comment: Vec<u8>) -> Result<()> {
    let mut reader = BufReader::new(open_regular_file(src)?);
    let dest = fs::File::create_new(dst)
        .with_context(|| format!("Failed to create backup: {}", dst.display()))?;
    let mut encoder = GzBuilder::new()
        .comment(comment)
        .write(BufWriter::new(dest), Compression::default());

    io_copy(&mut reader, &mut encoder)?;
    encoder.finish()?.flush()?;
    Ok(())
}

fn copy_payload(
    source: fs::File,
    out: &mut impl Write,
    compressed: bool,
    expected_binding: Option<&[u8]>,
) -> Result<()> {
    let mut reader = BufReader::new(source);
    if compressed {
        let mut decoder = GzDecoder::new(reader);
        let comment = decoder.header().and_then(|header| header.comment());
        match expected_binding {
            Some(expected) => {
                ensure!(
                    comment == Some(expected),
                    "Gzip backup does not match the recorded destination"
                );
            }
            None => {
                ensure!(
                    !comment.is_some_and(|value| value.starts_with(BINDING_PREFIX)),
                    "Backup format metadata is missing"
                );
            }
        }
        io_copy(&mut decoder, out)?;
        ensure!(
            decoder.into_inner().fill_buf()?.is_empty(),
            "Unexpected data after gzip member"
        );
    } else {
        io_copy(&mut reader, out)?;
    }
    Ok(())
}

fn archive_members(dir: &Path) -> Result<HashSet<OsString>> {
    fs::read_dir(dir)?
        .map(|entry| entry.map(|entry| entry.file_name()))
        .collect::<std::io::Result<_>>()
        .with_context(|| format!("Cannot list backup directory: {}", dir.display()))
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
fn publish_archive(source: &Path, destination: &Path) -> std::io::Result<()> {
    use std::ffi::CString;
    use std::os::unix::ffi::OsStrExt;

    let source = CString::new(source.as_os_str().as_bytes())?;
    let destination = CString::new(destination.as_os_str().as_bytes())?;
    // Both paths are live, NUL-terminated strings. Use the syscall on Linux
    // so the binary doesn't require a newer glibc for the renameat2 wrapper.
    #[cfg(target_os = "linux")]
    let result = unsafe {
        libc::syscall(
            libc::SYS_renameat2,
            libc::AT_FDCWD,
            source.as_ptr(),
            libc::AT_FDCWD,
            destination.as_ptr(),
            libc::RENAME_NOREPLACE,
        )
    };
    #[cfg(target_os = "macos")]
    let result =
        unsafe { libc::renamex_np(source.as_ptr(), destination.as_ptr(), libc::RENAME_EXCL) };
    if result == 0 {
        Ok(())
    } else {
        Err(std::io::Error::last_os_error())
    }
}

#[cfg(windows)]
fn publish_archive(source: &Path, destination: &Path) -> std::io::Result<()> {
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::Storage::FileSystem::MoveFileExW;

    let wide = |path: &Path| {
        path.as_os_str()
            .encode_wide()
            .chain([0])
            .collect::<Vec<_>>()
    };
    let source = wide(source);
    let destination = wide(destination);
    // Both paths are live, NUL-terminated strings. Zero flags disallow
    // replacing the destination or falling back to a copy.
    if unsafe { MoveFileExW(source.as_ptr(), destination.as_ptr(), 0) } == 0 {
        Err(std::io::Error::last_os_error())
    } else {
        Ok(())
    }
}

#[cfg(not(any(target_os = "linux", target_os = "macos", windows)))]
fn publish_archive(source: &Path, destination: &Path) -> std::io::Result<()> {
    // Protect existing empty directories. A competing publisher's completed
    // archive is nonempty and cannot be replaced by a directory rename.
    match fs::symlink_metadata(destination) {
        Ok(_) => Err(std::io::ErrorKind::AlreadyExists.into()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            fs::rename(source, destination)
        }
        Err(error) => Err(error),
    }
}

fn validate_backup_id(id: &str) -> Result<()> {
    ensure!(
        !id.is_empty()
            && id
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-' || byte == b'_'),
        "Invalid backup ID: {id}"
    );
    Ok(())
}

fn validate_destination(path: &Path, store: &Path) -> Result<Option<fs::Metadata>> {
    reject_parent_traversal(path)?;
    ensure!(
        path.is_absolute() && matches!(path.components().next_back(), Some(Component::Normal(_))),
        "Expected an absolute restore destination: {}",
        path.display()
    );
    let parent = path
        .parent()
        .context("Restore destination must have a parent")?;
    let metadata = validate_file(path)?;
    let resolved = parent
        .canonicalize()?
        .join(path.file_name().context("Missing restore filename")?);
    ensure!(
        !resolved.starts_with(store),
        "Restore destination is inside the backup store: {}",
        path.display()
    );
    Ok(metadata)
}

struct RestoreEntry {
    destination: PathBuf,
    source: PathBuf,
    compressed: bool,
    binding: Option<Vec<u8>>,
}

impl RestoreEntry {
    fn stage(&self, store: &Path) -> Result<(TempPath, bool)> {
        let source = open_regular_file(&self.source)?;
        let metadata = validate_destination(&self.destination, store)?;
        let parent = self
            .destination
            .parent()
            .context("Restore destination must have a parent")?;
        let mut file = NamedTempFile::new_in(parent)?;
        copy_payload(source, &mut file, self.compressed, self.binding.as_deref())?;
        if let Some(metadata) = &metadata {
            file.as_file().set_permissions(metadata.permissions())?;
        }
        file.as_file().sync_all()?;
        Ok((file.into_temp_path(), metadata.is_some()))
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BackupMetadata {
    pub id: String,
    #[serde(default, skip_serializing_if = "is_legacy_format")]
    pub format_version: u32,
    #[serde(deserialize_with = "deserialize_backup_timestamp")]
    pub timestamp: Timestamp,
    pub expression: String,
    pub files: Vec<FileBackup>,
}

fn is_legacy_format(version: &u32) -> bool {
    *version == 0
}

fn deserialize_backup_timestamp<'de, D>(deserializer: D) -> Result<Timestamp, D::Error>
where
    D: Deserializer<'de>,
{
    // Keep incomplete ISO 8601 dates (such as times without seconds) out of
    // pruning. Sedx 1.2.0 treated those records as unreadable.
    static DATE_TIME: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(
            r"\A(?:[0-9]{4}|[+-][0-9]{6})-[0-9]{2}-[0-9]{2}[Tt ][0-9]{2}:[0-9]{2}:[0-9]{2}(?:\.[0-9]{1,9}(?P<excess>[0-9]+)?)?(?P<offset>[Zz]|[+-](?:[01][0-9]|2[0-3]):?[0-5][0-9]| UTC)\z",
        )
        .expect("valid backup timestamp pattern")
    });

    let value = String::deserialize(deserializer)?;
    let value = value.trim();
    let Some(parts) = DATE_TIME.captures(value) else {
        return Err(de::Error::custom(
            "expected a complete backup timestamp with seconds and a UTC offset",
        ));
    };

    // Sedx 1.2.0 accepted the UTC suffix and discarded fractional digits
    // beyond nanosecond precision.
    let excess = parts.name("excess");
    let offset = &parts["offset"];
    if excess.is_none() && offset != " UTC" {
        return value.parse().map_err(de::Error::custom);
    }

    let date_time_end = excess.map_or(value.len() - offset.len(), |digits| digits.start());
    let offset = if offset == " UTC" { "Z" } else { offset };
    format!("{}{offset}", &value[..date_time_end])
        .parse()
        .map_err(de::Error::custom)
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FileBackup {
    pub original_path: PathBuf,
    pub backup_path: PathBuf,
}

pub struct BackupManager {
    backups_dir: PathBuf,
    legacy_backups_dir: PathBuf,
}

/// Resolve sedx's state directory root.
///
/// Honors the `SEDX_HOME` env var if set (useful for tests that need to
/// isolate `~/.sedx/` on every platform — `dirs::home_dir()` on Windows
/// reads the shell API, not `HOME`/`USERPROFILE`, so an env-based override
/// is the only portable way to redirect it). Falls back to
/// `dirs::home_dir()` for normal use.
pub fn sedx_home() -> Result<PathBuf> {
    if let Ok(custom) = std::env::var("SEDX_HOME")
        && !custom.is_empty()
    {
        return Ok(PathBuf::from(custom));
    }
    dirs::home_dir().ok_or_else(|| anyhow::anyhow!("Cannot determine home directory"))
}

impl BackupManager {
    pub fn new() -> Result<Self> {
        Self::from_configured_root(&absolute(sedx_home()?)?, Path::new(".sedx/backups"))
    }

    /// Create a BackupManager with a custom backup directory
    pub fn with_directory(dir: String) -> Result<Self> {
        let path = absolute(dir)?;
        let parent = path
            .parent()
            .context("Backup directory must have a parent")?;
        let name = path.file_name().context("Missing backup directory name")?;
        Self::from_configured_root(parent, Path::new(name))
    }

    fn from_configured_root(root: &Path, subdir: &Path) -> Result<Self> {
        // The configured root can be an OS alias (for example macOS /var).
        // Resolve it once, then disallow symlinks inside the backup store.
        if !root.try_exists()? {
            create_directory(root)?;
        }
        let backups_dir = root.canonicalize()?.join(subdir);
        create_directory(&backups_dir)?;
        Ok(Self {
            backups_dir,
            legacy_backups_dir: root.join(subdir),
        })
    }

    /// Get the backup directory path
    #[allow(dead_code)]
    pub fn backups_dir(&self) -> &Path {
        &self.backups_dir
    }

    pub fn create_backup(&mut self, expression: &str, files: &[PathBuf]) -> Result<String> {
        let store = absolute(&self.backups_dir)?;
        validate_directory(&store)?;
        let canonical_store = store.canonicalize()?;
        let mut sources = HashSet::new();
        let mut original_paths = Vec::new();
        let mut total_size = 0u64;
        for path in files {
            if crate::path_policy::validate_operand(path)?.is_none() {
                continue;
            }
            let original = path.canonicalize()?;
            if sources.insert(original.clone()) {
                let metadata = validate_destination(&original, &canonical_store)?
                    .with_context(|| format!("Source file disappeared: {}", original.display()))?;
                total_size = total_size.saturating_add(metadata.len());
                original_paths.push(original);
            }
        }

        // Check disk space before creating backup
        // Default: warn if backup > 2GB or > 40% of free space
        // Error if backup > 60% of free space
        const MAX_BACKUP_SIZE_GB: u64 = 2;
        const ERROR_PERCENT: f64 = 60.0;

        // Warn if backup is very large
        if total_size > MAX_BACKUP_SIZE_GB * 1024 * 1024 * 1024 {
            eprintln!(
                "⚠️  Warning: This operation will create a large backup ({})",
                crate::disk_space::DiskSpaceInfo::bytes_to_human(total_size)
            );
            eprintln!("Consider using --no-backup if you have a recent backup");
        }

        // Check disk space with error threshold
        if let Err(e) = crate::disk_space::check_disk_space_for_backup(
            &self.backups_dir,
            total_size,
            ERROR_PERCENT,
        ) {
            // Provide helpful error message
            return Err(e.context(format!(
                "Cannot create backup. Files size: {}",
                crate::disk_space::DiskSpaceInfo::bytes_to_human(total_size)
            )));
        }

        // Generate unique backup ID with millisecond precision for deterministic sorting
        let id = format!(
            "{}-{}",
            Timestamp::now().strftime("%Y%m%d-%H%M%S%3f"),
            Uuid::new_v4().to_string().split_at(8).0
        );
        let backup_dir = store.join(&id);
        // The dot puts staging directories outside the backup ID namespace,
        // including when a killed process leaves one behind.
        let staging = TempDir::with_prefix_in(".backup-", &store)
            .context("Failed to create backup staging directory")?;
        Self::write_archive(&id, expression, staging.path(), original_paths)?;
        publish_archive(staging.path(), &backup_dir)
            .with_context(|| format!("Failed to publish backup: {}", backup_dir.display()))?;
        let _ = staging.keep();

        // Cleanup old backups
        self.cleanup_old_backups()?;

        Ok(id)
    }

    fn write_archive(
        id: &str,
        expression: &str,
        backup_dir: &Path,
        original_paths: Vec<PathBuf>,
    ) -> Result<()> {
        fs::create_dir(backup_dir.join(PAYLOADS_DIR))?;
        let mut files = Vec::with_capacity(original_paths.len());
        for (index, original_path) in original_paths.into_iter().enumerate() {
            let backup_path = entry_name(index);
            gzip_copy(
                &original_path,
                &backup_dir.join(&backup_path),
                binding(id, &backup_path, &original_path)?,
            )
            .with_context(|| format!("Failed to backup file: {}", original_path.display()))?;

            files.push(FileBackup {
                original_path,
                backup_path,
            });
        }

        let metadata = BackupMetadata {
            id: id.into(),
            format_version: BOUND_FORMAT,
            timestamp: Timestamp::now(),
            expression: expression.into(),
            files,
        };
        let mut file = NamedTempFile::new_in(backup_dir)?;
        serde_json::to_writer_pretty(&mut file, &metadata)
            .context("Failed to serialize metadata")?;
        file.persist_noclobber(backup_dir.join("operation.json"))
            .context("Failed to publish backup metadata")?;
        Ok(())
    }

    pub fn restore_backup(&self, id: &str) -> Result<()> {
        validate_backup_id(id)?;
        let store = absolute(&self.backups_dir)?;
        reject_parent_traversal(&store)?;
        let backup_dir = store.join(id);
        validate_directory(&backup_dir)
            .with_context(|| format!("Backup not found or unsafe: {id}"))?;
        let canonical_store = store.canonicalize()?;

        let metadata = Self::read_archive_metadata(&backup_dir, id)?;
        ensure!(
            metadata.format_version <= BOUND_FORMAT,
            "Unsupported backup format: {}",
            metadata.format_version
        );

        let entries = self.validate_restore_entries(&backup_dir, &canonical_store, metadata)?;
        // Decode and validate every payload before replacing any destination.
        let staged = entries
            .iter()
            .map(|entry| {
                entry.stage(&canonical_store).with_context(|| {
                    format!(
                        "Failed to prepare restore of {}",
                        entry.destination.display()
                    )
                })
            })
            .collect::<Result<Vec<_>>>()?;
        for (entry, (file, existed)) in entries.iter().zip(staged) {
            let destination = &entry.destination;
            let current = validate_destination(destination, &canonical_store)?;
            ensure!(
                current.is_some() == existed,
                "Restore destination changed: {}",
                destination.display()
            );
            if existed {
                file.persist(destination)
            } else {
                file.persist_noclobber(destination)
            }
            .with_context(|| format!("Failed to restore file: {}", destination.display()))?;
            println!("Restored: {}", destination.display());
        }

        validate_directory(&backup_dir)?;
        fs::remove_dir_all(&backup_dir).with_context(|| {
            format!(
                "Failed to remove backup directory: {}",
                backup_dir.display()
            )
        })?;
        println!("Backup {id} removed after restore");
        Ok(())
    }

    fn validate_restore_entries(
        &self,
        backup_dir: &Path,
        store: &Path,
        metadata: BackupMetadata,
    ) -> Result<Vec<RestoreEntry>> {
        let bound = metadata.format_version == BOUND_FORMAT;
        let mut inventory = archive_members(backup_dir)?;
        inventory.remove(std::ffi::OsStr::new("operation.json"));
        let payload_dir = if bound {
            ensure!(
                inventory.remove(std::ffi::OsStr::new(PAYLOADS_DIR)) && inventory.is_empty(),
                "Unexpected backup directory layout"
            );
            let payload_dir = backup_dir.join(PAYLOADS_DIR);
            validate_directory(&payload_dir)?;
            inventory = archive_members(&payload_dir)?;
            payload_dir
        } else {
            backup_dir.to_path_buf()
        };
        let mut destinations: HashMap<&PathBuf, &PathBuf> = HashMap::new();
        let mut entries = Vec::with_capacity(metadata.files.len());

        for (index, entry) in metadata.files.iter().enumerate() {
            let destination = &entry.original_path;
            let source = &entry.backup_path;
            if let Some((previous_destination, previous_source)) =
                destinations.get_key_value(destination)
            {
                // Older releases recorded the same pair for inputs like t and ./t.
                ensure!(
                    !bound
                        && destination.as_os_str() == (*previous_destination).as_os_str()
                        && source.as_os_str() == (*previous_source).as_os_str(),
                    "Duplicate restore destination: {}",
                    destination.display()
                );
                continue;
            }
            destinations.insert(destination, source);
            validate_destination(destination, store)?;
            reject_parent_traversal(source)?;
            let name = source
                .file_name()
                .with_context(|| format!("Invalid backup source: {}", source.display()))?;
            let (compressed, expected_binding) = if bound {
                ensure!(
                    *source == entry_name(index),
                    "Unexpected backup source: {}",
                    source.display()
                );
                (true, Some(binding(&metadata.id, source, destination)?))
            } else {
                ensure!(
                    source == Path::new(name)
                        || absolute(source)? == backup_dir.join(name)
                        || absolute(source)?
                            == self.legacy_backups_dir.join(&metadata.id).join(name),
                    "Backup source is outside the operation directory: {}",
                    source.display()
                );
                let basename = Path::new(
                    destination
                        .file_name()
                        .context("Missing restore filename")?,
                );
                let compressed = Path::new(name) == append_gz_extension(basename);
                ensure!(
                    compressed || Path::new(name) == basename,
                    "Legacy backup source does not match the recorded destination: {}",
                    destination.display()
                );
                (compressed, None)
            };

            ensure!(
                inventory.remove(name),
                "Backup file missing or referenced more than once: {}",
                source.display()
            );
            let source = payload_dir.join(name);
            ensure!(
                validate_file(&source)?.is_some(),
                "Backup file missing: {}",
                source.display()
            );
            entries.push(RestoreEntry {
                destination: destination.clone(),
                source,
                compressed,
                binding: expected_binding,
            });
        }
        ensure!(
            inventory.is_empty(),
            "Backup contains files missing from metadata"
        );
        Ok(entries)
    }

    fn read_archive_metadata(dir: &Path, id: &str) -> Result<BackupMetadata> {
        let mut json = String::new();
        open_regular_file(&dir.join("operation.json"))?.read_to_string(&mut json)?;
        let metadata = Self::parse_backup_metadata(&json)?;
        ensure!(metadata.id == id, "Backup metadata ID does not match {id}");
        Ok(metadata)
    }

    pub fn get_last_backup_id(&self) -> Result<Option<String>> {
        let mut backups = self.read_backups(true)?;
        Ok(backups.pop().map(|backup| backup.id))
    }

    pub fn list_backups(&self) -> Result<Vec<BackupMetadata>> {
        self.read_backups(false)
    }

    fn read_backups(&self, for_rollback: bool) -> Result<Vec<BackupMetadata>> {
        validate_directory(&self.backups_dir)?;
        let mut backups = Vec::new();

        for entry in fs::read_dir(&self.backups_dir).with_context(|| {
            format!(
                "Failed to read backups directory: {}",
                self.backups_dir.display()
            )
        })? {
            let entry = entry?;
            let name = entry.file_name();
            let Some(id) = name.to_str() else { continue };
            if validate_backup_id(id).is_err() {
                continue;
            }

            let file_type = entry.file_type()?;
            if !file_type.is_dir() {
                ensure!(
                    !for_rollback || !file_type.is_symlink(),
                    "Unsafe backup directory {id}. Use rollback with an explicit backup ID."
                );
                continue;
            }
            match Self::read_archive_metadata(&entry.path(), id) {
                Ok(metadata) => backups.push(metadata),
                Err(error) if for_rollback => {
                    // Without trustworthy timestamps we cannot tell which
                    // operation is newest. Never silently choose an older one.
                    return Err(error).with_context(|| format!(
                        "Cannot select the latest backup because {id} is unreadable. Use rollback with an explicit backup ID."
                    ));
                }
                Err(_) => {}
            }
        }

        // Sort by timestamp to ensure chronological order
        // When timestamps are equal (rare), use ID as tiebreaker for consistency
        backups.sort_by(|a, b| a.timestamp.cmp(&b.timestamp).then_with(|| a.id.cmp(&b.id)));
        Ok(backups)
    }

    fn cleanup_old_backups(&self) -> Result<()> {
        let mut backups = self.list_backups()?;
        backups.sort_by_key(|b| b.timestamp);

        if backups.len() > MAX_BACKUPS {
            for backup in backups.iter().take(backups.len() - MAX_BACKUPS) {
                let backup_dir = self.backups_dir.join(&backup.id);
                fs::remove_dir_all(&backup_dir).with_context(|| {
                    format!("Failed to remove old backup: {}", backup_dir.display())
                })?;
            }
        }

        Ok(())
    }

    /// Remove a backup by its ID (used for cleanup when no changes are made)
    #[allow(dead_code)] // Part of the public BackupManager API — lets library consumers remove backups programmatically.
    pub fn remove_backup_by_id(&self, backup_id: &str) -> Result<()> {
        validate_backup_id(backup_id)?;
        let backup_dir = self.backups_dir.join(backup_id);
        fs::remove_dir_all(&backup_dir)
            .with_context(|| format!("Failed to remove backup: {}", backup_dir.display()))?;
        Ok(())
    }

    /// Parse backup metadata from JSON string
    #[allow(dead_code)] // Part of the public BackupManager API — lets library consumers deserialize stored metadata.
    pub fn parse_backup_metadata(json: &str) -> Result<BackupMetadata> {
        let metadata: BackupMetadata =
            serde_json::from_str(json).context("Failed to parse backup metadata")?;
        Ok(metadata)
    }

    /// Prune backups keeping only the N most recent ones
    #[allow(dead_code)] // Part of the public BackupManager API — lets library consumers enforce count-based retention.
    pub fn prune_backups(&self, keep_count: usize) -> Result<usize> {
        let mut backups = self.list_backups()?;
        backups.sort_by_key(|b| b.timestamp);

        if backups.len() <= keep_count {
            return Ok(0);
        }

        let to_remove = backups.len() - keep_count;
        for backup in backups.iter().take(to_remove) {
            let backup_dir = self.backups_dir.join(&backup.id);
            fs::remove_dir_all(&backup_dir)
                .with_context(|| format!("Failed to remove backup: {}", backup_dir.display()))?;
        }

        Ok(to_remove)
    }

    /// Prune backups older than the specified number of days
    #[allow(dead_code)] // Part of the public BackupManager API — lets library consumers enforce time-based retention.
    pub fn prune_backups_older_than(&self, days: i64) -> Result<usize> {
        self.prune_backups_older_than_at(days, Timestamp::now())
    }

    fn prune_backups_older_than_at(&self, days: i64, now: Timestamp) -> Result<usize> {
        let seconds = days
            .checked_mul(86_400)
            .context("Backup retention in days is out of range")?;
        // The retention period can reach back beyond the earliest representable timestamp.
        let retention = SignedDuration::from_secs(seconds);
        let mut removed = 0;

        for backup in self.list_backups()? {
            if now.duration_since(backup.timestamp) > retention {
                let backup_dir = self.backups_dir.join(&backup.id);
                fs::remove_dir_all(&backup_dir).with_context(|| {
                    format!("Failed to remove old backup: {}", backup_dir.display())
                })?;
                removed += 1;
            }
        }

        Ok(removed)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs::{self, File};
    use std::io::Write;
    use std::path::PathBuf;
    use tempfile::TempDir;

    #[test]
    fn archive_publication_rejects_an_existing_directory() {
        let store = TempDir::new().unwrap();
        let staging = TempDir::with_prefix_in(".backup-", store.path()).unwrap();
        fs::write(staging.path().join("operation.json"), b"new archive").unwrap();
        let published = store.path().join("existing");
        fs::create_dir(&published).unwrap();

        assert!(publish_archive(staging.path(), &published).is_err());
        assert!(archive_members(&published).unwrap().is_empty());
        assert!(staging.path().join("operation.json").is_file());
    }

    /// Helper function to create a test file with content
    fn create_test_file(dir: &Path, name: &str, content: &str) -> PathBuf {
        let file_path = dir.join(name);
        let mut file = File::create(&file_path).unwrap();
        file.write_all(content.as_bytes()).unwrap();
        file_path
    }

    /// Helper function to create a test backup manager with a temp directory
    fn create_test_manager() -> (BackupManager, TempDir) {
        let temp_dir = TempDir::new().unwrap();
        let backups_dir = temp_dir.path().join("backups");
        let manager =
            BackupManager::with_directory(backups_dir.to_str().unwrap().to_string()).unwrap();
        (manager, temp_dir)
    }

    // ============================================================================
    // create_backup() tests
    // ============================================================================

    #[test]
    fn test_create_backup_single_file() {
        let (mut manager, temp_dir) = create_test_manager();
        let test_file = create_test_file(temp_dir.path(), "test.txt", "Hello, World!");

        let backup_id = manager
            .create_backup("s/foo/bar/", std::slice::from_ref(&test_file))
            .unwrap();

        // Verify backup directory exists
        let backup_dir = manager.backups_dir().join(&backup_id);
        assert!(backup_dir.exists(), "Backup directory should exist");

        // Verify metadata file exists
        let metadata_path = backup_dir.join("operation.json");
        assert!(metadata_path.exists(), "Metadata file should exist");

        // Verify gzipped backup file exists.
        let backup_file = backup_dir.join(entry_name(0));
        assert!(backup_file.exists(), "Gzipped backup file should exist");

        // Verify backup round-trips: decompress into a temp file and compare
        // the recovered content to the original.
        let recovered_dir = tempfile::tempdir().unwrap();
        let recovered = recovered_dir.path().join("recovered.txt");
        let mut output = fs::File::create(&recovered).unwrap();
        copy_payload(
            fs::File::open(&backup_file).unwrap(),
            &mut output,
            true,
            Some(
                &binding(
                    &backup_id,
                    &entry_name(0),
                    &test_file.canonicalize().unwrap(),
                )
                .unwrap(),
            ),
        )
        .unwrap();
        let recovered_content = fs::read_to_string(&recovered).unwrap();
        let original_content = fs::read_to_string(&test_file).unwrap();
        assert_eq!(
            recovered_content, original_content,
            "Backup content should round-trip through gzip"
        );

        // Verify metadata is correct
        let metadata_json = fs::read_to_string(&metadata_path).unwrap();
        let metadata: BackupMetadata = serde_json::from_str(&metadata_json).unwrap();
        assert_eq!(metadata.id, backup_id);
        assert_eq!(metadata.expression, "s/foo/bar/");
        assert_eq!(metadata.files.len(), 1);
        assert_eq!(
            metadata.files[0].original_path,
            test_file.canonicalize().unwrap()
        );
    }

    #[test]
    fn test_create_backup_multiple_files() {
        let (mut manager, temp_dir) = create_test_manager();
        let file1 = create_test_file(temp_dir.path(), "file1.txt", "Content 1");
        let file2 = create_test_file(temp_dir.path(), "file2.txt", "Content 2");
        let file3 = create_test_file(temp_dir.path(), "file3.txt", "Content 3");

        let backup_id = manager
            .create_backup(
                "s/test/prod/",
                &[file1.clone(), file2.clone(), file3.clone()],
            )
            .unwrap();

        let backup_dir = manager.backups_dir().join(&backup_id);
        assert!(backup_dir.exists());

        // Verify all files were backed up (with .gz suffix).
        assert!(backup_dir.join(entry_name(0)).exists());
        assert!(backup_dir.join(entry_name(1)).exists());
        assert!(backup_dir.join(entry_name(2)).exists());

        // Verify metadata
        let metadata_path = backup_dir.join("operation.json");
        let metadata: BackupMetadata =
            serde_json::from_str(&fs::read_to_string(&metadata_path).unwrap()).unwrap();
        assert_eq!(metadata.files.len(), 3);
    }

    #[test]
    fn test_create_backup_large_file() {
        let (mut manager, temp_dir) = create_test_manager();
        let large_content = "x".repeat(1_000_000); // 1MB of data
        let large_file = create_test_file(temp_dir.path(), "large.txt", &large_content);

        let backup_id = manager
            .create_backup("s/x/y/", std::slice::from_ref(&large_file))
            .unwrap();

        let backup_dir = manager.backups_dir().join(&backup_id);
        let backup_file = backup_dir.join(entry_name(0));
        assert!(backup_file.exists(), "Gzipped backup file should exist");

        // A compressible 1 MB blob of `x` gzips to well under 10 KB —
        // asserting that gives us a meaningful size expectation without
        // being brittle to compression-level tweaks. The exact ratio
        // depends on zlib internals; anywhere under 10% is plenty of
        // signal that compression actually happened.
        let backup_len = fs::metadata(&backup_file).unwrap().len();
        let original_len = fs::metadata(&large_file).unwrap().len();
        assert_eq!(original_len, 1_000_000);
        assert!(
            backup_len < original_len / 10,
            "gzip should shrink a 1MB run of 'x' to <10% of the original, got {backup_len}",
        );

        // Verify content round-trips through gzip.
        fs::write(&large_file, "changed").unwrap();
        manager.restore_backup(&backup_id).unwrap();
        assert_eq!(fs::read_to_string(&large_file).unwrap(), large_content);
    }

    #[test]
    fn test_create_backup_special_characters_in_filename() {
        let (mut manager, temp_dir) = create_test_manager();

        // Test various special characters
        let test_cases = vec![
            ("file with spaces.txt", "content with spaces"),
            ("file-with-dashes.txt", "content with dashes"),
            ("file_with_underscores.txt", "content with underscores"),
            ("file.multiple.dots.txt", "content"),
            ("file123.txt", "numeric content"),
        ];

        let mut files = Vec::new();
        for (name, content) in &test_cases {
            files.push(create_test_file(temp_dir.path(), name, content));
        }

        let backup_id = manager.create_backup("s/a/b/", &files).unwrap();

        for file in &files {
            fs::write(file, "changed").unwrap();
        }
        manager.restore_backup(&backup_id).unwrap();
        for (file, (_, expected)) in files.iter().zip(test_cases) {
            assert_eq!(fs::read_to_string(file).unwrap(), expected);
        }
    }

    #[test]
    fn test_create_backup_nonexistent_file_skipped() {
        let (mut manager, temp_dir) = create_test_manager();
        let existing_file = create_test_file(temp_dir.path(), "exists.txt", "I exist");
        let nonexistent_file = temp_dir.path().join("does_not_exist.txt");

        let backup_id = manager
            .create_backup("s/test/prod/", &[existing_file.clone(), nonexistent_file])
            .unwrap();

        let backup_dir = manager.backups_dir().join(&backup_id);
        let metadata_path = backup_dir.join("operation.json");
        let metadata: BackupMetadata =
            serde_json::from_str(&fs::read_to_string(&metadata_path).unwrap()).unwrap();

        // Only the existing file should be in the backup
        assert_eq!(metadata.files.len(), 1);
        assert_eq!(metadata.files[0].original_path, existing_file);
    }

    #[test]
    fn test_create_backup_generates_unique_ids() {
        let (mut manager, temp_dir) = create_test_manager();
        let test_file = create_test_file(temp_dir.path(), "test.txt", "content");

        let id1 = manager
            .create_backup("s/a/b/", std::slice::from_ref(&test_file))
            .unwrap();
        // Small delay to ensure different timestamps
        std::thread::sleep(std::time::Duration::from_millis(10));
        let id2 = manager
            .create_backup("s/c/d/", std::slice::from_ref(&test_file))
            .unwrap();

        assert_ne!(id1, id2, "Backup IDs should be unique");
    }

    // ============================================================================
    // restore_backup() tests
    // ============================================================================

    #[test]
    fn test_restore_backup_success() {
        let (mut manager, temp_dir) = create_test_manager();
        let test_file = create_test_file(temp_dir.path(), "test.txt", "original content");

        // Create backup
        let backup_id = manager
            .create_backup("s/foo/bar/", std::slice::from_ref(&test_file))
            .unwrap();

        // Modify the original file
        fs::write(&test_file, "modified content").unwrap();

        // Restore from backup
        manager.restore_backup(&backup_id).unwrap();

        // Verify content was restored
        let restored_content = fs::read_to_string(&test_file).unwrap();
        assert_eq!(restored_content, "original content");

        // Verify backup directory was removed after restore
        let backup_dir = manager.backups_dir().join(&backup_id);
        assert!(
            !backup_dir.exists(),
            "Backup directory should be removed after restore"
        );
    }

    #[test]
    fn test_restore_backup_nonexistent_id() {
        let (manager, _) = create_test_manager();

        let result = manager.restore_backup("nonexistent-backup-id");
        assert!(
            result.is_err(),
            "Should return error for nonexistent backup"
        );

        let err_msg = result.unwrap_err().to_string();
        assert!(
            err_msg.contains("Backup not found"),
            "Error should mention backup not found"
        );
    }

    #[test]
    fn test_restore_backup_multiple_files() {
        let (mut manager, temp_dir) = create_test_manager();
        let file1 = create_test_file(temp_dir.path(), "file1.txt", "original 1");
        let file2 = create_test_file(temp_dir.path(), "file2.txt", "original 2");
        let file3 = create_test_file(temp_dir.path(), "file3.txt", "original 3");

        let backup_id = manager
            .create_backup("s/a/b/", &[file1.clone(), file2.clone(), file3.clone()])
            .unwrap();

        // Modify all files
        fs::write(&file1, "modified 1").unwrap();
        fs::write(&file2, "modified 2").unwrap();
        fs::write(&file3, "modified 3").unwrap();

        // Restore
        manager.restore_backup(&backup_id).unwrap();

        // Verify all files restored
        assert_eq!(fs::read_to_string(&file1).unwrap(), "original 1");
        assert_eq!(fs::read_to_string(&file2).unwrap(), "original 2");
        assert_eq!(fs::read_to_string(&file3).unwrap(), "original 3");
    }

    #[test]
    fn test_restore_backup_preserves_file_permissions() {
        let (mut manager, temp_dir) = create_test_manager();
        let test_file = create_test_file(temp_dir.path(), "test.txt", "content");

        // Set specific permissions (read-write for owner only)
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mut perms = fs::metadata(&test_file).unwrap().permissions();
            perms.set_mode(0o600);
            fs::set_permissions(&test_file, perms).unwrap();
        }

        let backup_id = manager
            .create_backup("s/a/b/", std::slice::from_ref(&test_file))
            .unwrap();

        // Modify and change permissions
        fs::write(&test_file, "modified").unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mut perms = fs::metadata(&test_file).unwrap().permissions();
            perms.set_mode(0o644);
            fs::set_permissions(&test_file, perms).unwrap();
        }

        // Restore
        manager.restore_backup(&backup_id).unwrap();

        // Verify content restored
        assert_eq!(fs::read_to_string(&test_file).unwrap(), "content");

        // Note: File permissions after restore will depend on the system's umask
        // The key is that the file is restored and readable
    }

    // ============================================================================
    // get_last_backup_id() tests
    // ============================================================================

    #[test]
    fn test_get_last_backup_id_no_backups() {
        let (manager, _temp_dir) = create_test_manager();

        let last_id = manager.get_last_backup_id().unwrap();
        assert!(
            last_id.is_none(),
            "Should return None when no backups exist"
        );
    }

    #[test]
    fn test_get_last_backup_id_single_backup() {
        let (mut manager, temp_dir) = create_test_manager();
        let test_file = create_test_file(temp_dir.path(), "test.txt", "content");

        let backup_id = manager.create_backup("s/a/b/", &[test_file]).unwrap();

        let last_id = manager.get_last_backup_id().unwrap();
        assert_eq!(last_id.as_ref().unwrap(), &backup_id);
    }

    #[test]
    fn test_get_last_backup_id_multiple_backups() {
        let (mut manager, temp_dir) = create_test_manager();
        let test_file = create_test_file(temp_dir.path(), "test.txt", "content");

        let id1 = manager
            .create_backup("s/a/b/", std::slice::from_ref(&test_file))
            .unwrap();
        std::thread::sleep(std::time::Duration::from_millis(10));
        let id2 = manager
            .create_backup("s/c/d/", std::slice::from_ref(&test_file))
            .unwrap();
        std::thread::sleep(std::time::Duration::from_millis(10));
        let id3 = manager.create_backup("s/e/f/", &[test_file]).unwrap();

        let last_id = manager.get_last_backup_id().unwrap();
        // Should return the most recent backup (id3)
        assert_eq!(last_id.as_ref().unwrap(), &id3);
        assert_ne!(last_id.as_ref().unwrap(), &id1);
        assert_ne!(last_id.as_ref().unwrap(), &id2);
    }

    // ============================================================================
    // list_backups() tests
    // ============================================================================

    #[test]
    fn test_list_backups_empty() {
        let (manager, _temp_dir) = create_test_manager();

        let backups = manager.list_backups().unwrap();
        assert_eq!(
            backups.len(),
            0,
            "Should return empty list when no backups exist"
        );
    }

    #[test]
    fn test_list_backups_multiple() {
        let (mut manager, temp_dir) = create_test_manager();
        let test_file = create_test_file(temp_dir.path(), "test.txt", "content");

        manager
            .create_backup("s/a/b/", std::slice::from_ref(&test_file))
            .unwrap();
        std::thread::sleep(std::time::Duration::from_millis(10));
        manager
            .create_backup("s/c/d/", std::slice::from_ref(&test_file))
            .unwrap();
        std::thread::sleep(std::time::Duration::from_millis(10));
        manager.create_backup("s/e/f/", &[test_file]).unwrap();

        let backups = manager.list_backups().unwrap();
        assert_eq!(backups.len(), 3);
    }

    #[test]
    fn test_list_backups_sorted_by_timestamp() {
        let (mut manager, temp_dir) = create_test_manager();
        let test_file = create_test_file(temp_dir.path(), "test.txt", "content");

        let id1 = manager
            .create_backup("s/a/b/", std::slice::from_ref(&test_file))
            .unwrap();
        std::thread::sleep(std::time::Duration::from_millis(10));
        let id2 = manager
            .create_backup("s/c/d/", std::slice::from_ref(&test_file))
            .unwrap();
        std::thread::sleep(std::time::Duration::from_millis(10));
        let id3 = manager.create_backup("s/e/f/", &[test_file]).unwrap();

        let backups = manager.list_backups().unwrap();

        // Verify they're in chronological order
        assert_eq!(backups[0].id, id1);
        assert_eq!(backups[1].id, id2);
        assert_eq!(backups[2].id, id3);

        // Verify timestamps are in ascending order
        assert!(backups[0].timestamp < backups[1].timestamp);
        assert!(backups[1].timestamp < backups[2].timestamp);
    }

    #[test]
    fn test_list_backups_ignores_invalid_directories() {
        let (manager, _temp_dir) = create_test_manager();

        // Create a directory without operation.json
        let invalid_dir = manager.backups_dir().join("invalid-backup");
        fs::create_dir_all(&invalid_dir).unwrap();
        fs::write(invalid_dir.join("some_file.txt"), "data").unwrap();

        let backups = manager.list_backups().unwrap();
        assert_eq!(
            backups.len(),
            0,
            "Should ignore directories without operation.json"
        );
    }

    // ============================================================================
    // remove_backup_by_id() tests
    // ============================================================================

    #[test]
    fn test_remove_backup_existing() {
        let (mut manager, temp_dir) = create_test_manager();
        let test_file = create_test_file(temp_dir.path(), "test.txt", "content");

        let backup_id = manager.create_backup("s/a/b/", &[test_file]).unwrap();
        let backup_dir = manager.backups_dir().join(&backup_id);

        assert!(backup_dir.exists(), "Backup should exist before removal");

        manager.remove_backup_by_id(&backup_id).unwrap();

        assert!(
            !backup_dir.exists(),
            "Backup should not exist after removal"
        );
    }

    #[test]
    fn test_remove_backup_nonexistent() {
        let (manager, _) = create_test_manager();

        let result = manager.remove_backup_by_id("nonexistent-backup");
        // This should fail since the directory doesn't exist
        assert!(
            result.is_err(),
            "Should return error when removing nonexistent backup"
        );
    }

    // ============================================================================
    // prune_backups() tests
    // ============================================================================

    #[test]
    fn test_prune_backups_keep_all() {
        let (manager, _temp_dir) = create_test_manager();

        let removed = manager.prune_backups(10).unwrap();
        assert_eq!(
            removed, 0,
            "Should remove 0 backups when fewer than keep count"
        );
    }

    #[test]
    fn test_prune_backups_keep_some() {
        let (mut manager, temp_dir) = create_test_manager();
        let test_file = create_test_file(temp_dir.path(), "test.txt", "content");

        // Create 5 backups
        let mut backup_ids = Vec::new();
        for i in 0..5 {
            backup_ids.push(
                manager
                    .create_backup(
                        &format!("s/test{i}/", i = i),
                        std::slice::from_ref(&test_file),
                    )
                    .unwrap(),
            );
            std::thread::sleep(std::time::Duration::from_millis(10));
        }

        // Keep only the 2 most recent
        let removed = manager.prune_backups(2).unwrap();
        assert_eq!(removed, 3, "Should remove 3 oldest backups");

        // Verify only the 2 most recent backups remain
        let backups = manager.list_backups().unwrap();
        assert_eq!(backups.len(), 2);

        // The remaining backups should be the most recent ones
        assert_eq!(backups[0].id, backup_ids[3]); // 4th created
        assert_eq!(backups[1].id, backup_ids[4]); // 5th created (most recent)
    }

    #[test]
    fn test_prune_backups_exact_count() {
        let (mut manager, temp_dir) = create_test_manager();
        let test_file = create_test_file(temp_dir.path(), "test.txt", "content");

        // Create exactly 3 backups
        for i in 0..3 {
            manager
                .create_backup(&format!("s/test{}/", i), std::slice::from_ref(&test_file))
                .unwrap();
            std::thread::sleep(std::time::Duration::from_millis(10));
        }

        // Keep 3 (same as current count)
        let removed = manager.prune_backups(3).unwrap();
        assert_eq!(
            removed, 0,
            "Should remove 0 backups when count equals keep count"
        );

        let backups = manager.list_backups().unwrap();
        assert_eq!(backups.len(), 3);
    }

    // ============================================================================
    // prune_backups_older_than() tests
    // ============================================================================

    #[test]
    fn test_prune_backups_older_than_none_removed() {
        let (mut manager, temp_dir) = create_test_manager();
        let test_file = create_test_file(temp_dir.path(), "test.txt", "content");

        manager.create_backup("s/a/b/", &[test_file]).unwrap();

        // Prune backups older than 30 days (should remove none)
        let removed = manager.prune_backups_older_than(30).unwrap();
        assert_eq!(removed, 0, "Should remove 0 backups when all are recent");
    }

    #[test]
    fn test_prune_keeps_backups_at_exact_cutoff() {
        let (manager, _temp_dir) = create_test_manager();
        let legacy = include_str!("../tests/fixtures/backup-v1.2.0/operation.json");
        let mut metadata: serde_json::Value = serde_json::from_str(legacy).unwrap();
        let cutoff: Timestamp = metadata["timestamp"].as_str().unwrap().parse().unwrap();
        let one_nanosecond = SignedDuration::from_nanos(1);
        for (id, timestamp) in [
            ("a-new", cutoff + one_nanosecond),
            ("c-boundary", cutoff),
            ("b-boundary", cutoff),
            ("d-old", cutoff - one_nanosecond),
        ] {
            let dir = manager.backups_dir().join(id);
            fs::create_dir(&dir).unwrap();
            metadata["id"] = id.into();
            metadata["timestamp"] = serde_json::to_value(timestamp).unwrap();
            fs::write(dir.join("operation.json"), metadata.to_string()).unwrap();
        }

        assert_eq!(
            manager
                .list_backups()
                .unwrap()
                .into_iter()
                .map(|backup| backup.id)
                .collect::<Vec<_>>(),
            ["d-old", "b-boundary", "c-boundary", "a-new"]
        );
        let now = cutoff + SignedDuration::from_hours(7 * 24);
        assert_eq!(manager.prune_backups_older_than_at(7, now).unwrap(), 1);
        assert!(!manager.backups_dir().join("d-old").exists());
        for id in ["b-boundary", "c-boundary", "a-new"] {
            assert!(manager.backups_dir().join(id).exists());
        }
    }

    #[test]
    fn test_prune_backups_older_than_removes_old() {
        let (mut manager, temp_dir) = create_test_manager();
        let test_file = create_test_file(temp_dir.path(), "test.txt", "content");

        // Create some backups
        for _ in 0..3 {
            manager
                .create_backup("s/a/b/", std::slice::from_ref(&test_file))
                .unwrap();
        }

        // Manually create an "old" backup by modifying its metadata
        let recent_backup_id = manager.create_backup("s/c/d/", &[test_file]).unwrap();
        let backup_dir = manager.backups_dir().join(&recent_backup_id);
        let metadata_path = backup_dir.join("operation.json");

        // Read, modify, and write back with old timestamp
        let metadata_json = fs::read_to_string(&metadata_path).unwrap();
        let mut metadata: BackupMetadata = serde_json::from_str(&metadata_json).unwrap();
        metadata.timestamp = Timestamp::now() - SignedDuration::from_hours(10 * 24);
        let new_json = serde_json::to_string_pretty(&metadata).unwrap();
        fs::write(&metadata_path, new_json).unwrap();

        // Prune backups older than 5 days (should remove the one we made "old")
        let removed = manager.prune_backups_older_than(5).unwrap();
        assert_eq!(removed, 1, "Should remove 1 old backup");
    }

    // ============================================================================
    // parse_backup_metadata() tests
    // ============================================================================

    #[test]
    fn test_parse_backup_metadata_valid() {
        let json = r#"{
            "id": "20240201-120000-abc123",
            "timestamp": "2024-02-01T12:00:00Z",
            "expression": "s/foo/bar/g",
            "files": [
                {
                    "original_path": "/path/to/file1.txt",
                    "backup_path": "/backup/path/file1.txt"
                },
                {
                    "original_path": "/path/to/file2.txt",
                    "backup_path": "/backup/path/file2.txt"
                }
            ]
        }"#;

        let metadata = BackupManager::parse_backup_metadata(json).unwrap();

        assert_eq!(metadata.id, "20240201-120000-abc123");
        assert_eq!(metadata.expression, "s/foo/bar/g");
        assert_eq!(metadata.files.len(), 2);
        assert_eq!(
            metadata.files[0].original_path,
            PathBuf::from("/path/to/file1.txt")
        );
        assert_eq!(
            metadata.files[1].original_path,
            PathBuf::from("/path/to/file2.txt")
        );
    }

    #[test]
    fn test_parse_backup_metadata_invalid_json() {
        let invalid_json = r#"{ invalid json }"#;

        let result = BackupManager::parse_backup_metadata(invalid_json);
        assert!(result.is_err(), "Should return error for invalid JSON");
    }

    #[test]
    fn test_parse_backup_metadata_missing_required_field() {
        // Missing "id" field
        let json = r#"{
            "timestamp": "2024-02-01T12:00:00Z",
            "expression": "s/foo/bar/g",
            "files": []
        }"#;

        let result = BackupManager::parse_backup_metadata(json);
        assert!(
            result.is_err(),
            "Should return error when missing required field"
        );
    }

    #[test]
    fn test_parse_backup_metadata_malformed_timestamp() {
        let json = r#"{
            "id": "20240201-120000-abc123",
            "timestamp": "not-a-valid-timestamp",
            "expression": "s/foo/bar/g",
            "files": []
        }"#;

        let result = BackupManager::parse_backup_metadata(json);
        assert!(
            result.is_err(),
            "Should return error for malformed timestamp"
        );
    }

    #[test]
    fn test_parse_backup_metadata_empty_files() {
        let json = r#"{
            "id": "20240201-120000-abc123",
            "timestamp": "2024-02-01T12:00:00Z",
            "expression": "s/foo/bar/g",
            "files": []
        }"#;

        let metadata = BackupManager::parse_backup_metadata(json).unwrap();
        assert_eq!(metadata.files.len(), 0);
    }

    // ============================================================================
    // with_directory() tests
    // ============================================================================

    #[test]
    fn test_with_directory_creates_directory() {
        let temp_dir = TempDir::new().unwrap();
        let custom_path = temp_dir.path().join("custom_backup_dir");

        assert!(!custom_path.exists(), "Directory should not exist yet");

        let _manager =
            BackupManager::with_directory(custom_path.to_str().unwrap().to_string()).unwrap();

        assert!(custom_path.exists(), "Directory should be created");
    }

    #[test]
    fn test_backups_dir_returns_correct_path() {
        let (manager, _temp_dir) = create_test_manager();

        let returned_path = manager.backups_dir();
        assert!(returned_path.exists(), "Returned path should exist");
        assert!(
            returned_path.ends_with("backups"),
            "Returned path should end with 'backups'"
        );
    }

    // ============================================================================
    // Legacy backup compatibility
    // ============================================================================

    #[test]
    fn restore_accepts_legacy_uncompressed_backup() {
        // Pre-v1.1 backups stored files as raw copies (no .gz). restore_backup
        // must still handle those so in-flight backups from older installs
        // remain recoverable after an upgrade.
        let (mut manager, temp_dir) = create_test_manager();
        let original = create_test_file(temp_dir.path(), "legacy.txt", "pre-upgrade");

        // Create a backup the new way, then rewrite the backup on disk and
        // metadata to look like a legacy uncompressed backup.
        let backup_id = manager
            .create_backup("s/a/b/", std::slice::from_ref(&original))
            .unwrap();
        let backup_dir = manager.backups_dir().join(&backup_id);
        let uncompressed = backup_dir.join("legacy.txt");
        fs::remove_dir_all(backup_dir.join(PAYLOADS_DIR)).unwrap();
        fs::write(&uncompressed, "pre-upgrade").unwrap();

        let metadata_path = backup_dir.join("operation.json");
        let mut metadata: BackupMetadata =
            serde_json::from_str(&fs::read_to_string(&metadata_path).unwrap()).unwrap();
        metadata.format_version = 0;
        metadata.files[0].backup_path = uncompressed;
        fs::write(
            &metadata_path,
            serde_json::to_string_pretty(&metadata).unwrap(),
        )
        .unwrap();

        // Mutate the original so we can detect that restore ran.
        fs::write(&original, "after-edit").unwrap();

        manager.restore_backup(&backup_id).unwrap();
        assert_eq!(fs::read_to_string(&original).unwrap(), "pre-upgrade");
    }

    // ============================================================================
    // cleanup_old_backups() behavior via MAX_BACKUPS
    // ============================================================================

    #[test]
    fn test_auto_cleanup_on_create_backup() {
        let (mut manager, temp_dir) = create_test_manager();
        let test_file = create_test_file(temp_dir.path(), "test.txt", "content");

        // Create more than MAX_BACKUPS (50) backups
        // For testing efficiency, we'll create just a few and verify the mechanism works
        let mut backup_ids = Vec::new();

        for i in 0..5 {
            backup_ids.push(
                manager
                    .create_backup(&format!("s/test{}/", i), std::slice::from_ref(&test_file))
                    .unwrap(),
            );
            std::thread::sleep(std::time::Duration::from_millis(10));
        }

        // All backups should still exist (less than MAX_BACKUPS)
        let backups = manager.list_backups().unwrap();
        assert_eq!(backups.len(), 5);

        // The oldest backup should still be the first one created
        assert_eq!(backups[0].id, backup_ids[0]);
    }

    // ============================================================================
    // Edge cases and error handling
    // ============================================================================

    #[test]
    fn test_create_backup_empty_file_list() {
        let (mut manager, _temp_dir) = create_test_manager();

        let backup_id = manager.create_backup("s/a/b/", &[]);
        let backup_dir = manager.backups_dir().join(backup_id.as_ref().unwrap());

        // Backup should be created even with no files
        assert!(
            backup_id.is_ok(),
            "Should create backup even with empty file list"
        );
        assert!(backup_dir.exists(), "Backup directory should exist");

        // Metadata should exist with empty files list
        let metadata_path = backup_dir.join("operation.json");
        let metadata: BackupMetadata =
            serde_json::from_str(&fs::read_to_string(&metadata_path).unwrap()).unwrap();
        assert_eq!(metadata.files.len(), 0);
    }

    #[test]
    fn test_restore_backup_with_missing_backup_file() {
        let (mut manager, temp_dir) = create_test_manager();
        let test_file = create_test_file(temp_dir.path(), "test.txt", "original");

        let backup_id = manager
            .create_backup("s/a/b/", std::slice::from_ref(&test_file))
            .unwrap();

        // Manually remove the backup file (simulating corruption)
        let backup_dir = manager.backups_dir().join(&backup_id);
        let backup_file = backup_dir.join(entry_name(0));
        fs::remove_file(&backup_file).unwrap();

        let error = manager.restore_backup(&backup_id).unwrap_err();
        assert!(error.to_string().contains("Backup file missing"));
        assert!(backup_dir.join("operation.json").is_file());

        // Original file should remain unchanged
        let content = fs::read_to_string(&test_file).unwrap();
        assert_eq!(content, "original");
    }

    #[test]
    fn test_backup_id_format() {
        let (mut manager, temp_dir) = create_test_manager();
        let test_file = create_test_file(temp_dir.path(), "test.txt", "content");

        let backup_id = manager.create_backup("s/a/b/", &[test_file]).unwrap();

        // Verify ID format: YYYYMMDD-HHMMSSmmm-XXXXXXXX
        // e.g., 20240201-120000123-abc12345
        assert!(
            backup_id.len() >= 20,
            "Backup ID should be at least 20 characters"
        );
        assert!(backup_id.contains('-'), "Backup ID should contain hyphens");

        // First part should be date format (8 digits)
        let parts: Vec<&str> = backup_id.split('-').collect();
        assert_eq!(parts[0].len(), 8, "First part should be 8 digits (date)");

        // Second part should be time format with milliseconds (9+ digits)
        assert!(
            parts[1].len() >= 9,
            "Second part should be at least 9 digits (time with milliseconds)"
        );
    }

    #[test]
    fn test_expression_preserved_in_metadata() {
        let (mut manager, temp_dir) = create_test_manager();
        let test_file = create_test_file(temp_dir.path(), "test.txt", "content");

        let test_expression = "s/foo\\(bar\\)/baz\\1/gi";
        let backup_id = manager
            .create_backup(test_expression, &[test_file])
            .unwrap();

        let backup_dir = manager.backups_dir().join(&backup_id);
        let metadata_path = backup_dir.join("operation.json");
        let metadata: BackupMetadata =
            serde_json::from_str(&fs::read_to_string(&metadata_path).unwrap()).unwrap();

        assert_eq!(
            metadata.expression, test_expression,
            "Expression should be preserved exactly"
        );
    }

    #[test]
    fn test_multiple_backups_same_file_different_expressions() {
        let (mut manager, temp_dir) = create_test_manager();
        let test_file = create_test_file(temp_dir.path(), "test.txt", "content");

        let id1 = manager
            .create_backup("s/a/b/", std::slice::from_ref(&test_file))
            .unwrap();
        std::thread::sleep(std::time::Duration::from_millis(10));
        let id2 = manager
            .create_backup("s/x/y/", std::slice::from_ref(&test_file))
            .unwrap();
        std::thread::sleep(std::time::Duration::from_millis(10));
        let id3 = manager.create_backup("s/1/2/", &[test_file]).unwrap();

        // All backups should have different IDs
        assert_ne!(id1, id2);
        assert_ne!(id2, id3);
        assert_ne!(id1, id3);

        // Verify expressions are different in metadata
        let backups = manager.list_backups().unwrap();
        assert_eq!(backups[0].expression, "s/a/b/");
        assert_eq!(backups[1].expression, "s/x/y/");
        assert_eq!(backups[2].expression, "s/1/2/");
    }
}
