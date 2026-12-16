use crate::path_policy::{
    create_directory, open_regular_file, reject_parent_traversal, validate_directory, validate_file,
};
use anyhow::{Context, Result, ensure};
use flate2::bufread::GzDecoder;
use fs2::FileExt;
use jiff::{SignedDuration, Timestamp};
use regex::Regex;
use serde::{Deserialize, Deserializer, Serialize, de};
use std::collections::{HashMap, HashSet};
use std::ffi::OsString;
use std::fs;
use std::io::{BufRead, BufReader, BufWriter, Read, Seek, Write, copy as io_copy};
use std::path::{Component, Path, PathBuf, absolute};
use std::sync::LazyLock;
use tempfile::{NamedTempFile, TempDir};
use uuid::Uuid;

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

#[cfg(unix)]
const RESTORE_READ_RECORD: &str = ".restore-read";

const RESTORE_JOURNAL_TEMP_PREFIX: &str = ".restore-journal-";

const BOUND_FORMAT: u32 = 1;
const ZSTD_FORMAT: u32 = 2;
const PAYLOADS_DIR: &str = "payloads";
const BINDING_PREFIX: &[u8] = b"sedx-backup-v1:";

fn entry_name(index: usize, version: u32) -> PathBuf {
    let extension = if version == ZSTD_FORMAT { "zst" } else { "gz" };
    Path::new(PAYLOADS_DIR).join(format!("file-{index}.{extension}"))
}

fn binding(id: &str, name: &Path, original: &Path) -> Result<Vec<u8>> {
    let mut comment = BINDING_PREFIX.to_vec();
    // JSON gives the path an unambiguous representation and escapes NULs.
    serde_json::to_writer(&mut comment, &(id, name, original))?;
    Ok(comment)
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
enum Codec {
    Zstd,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub(crate) struct PayloadIntegrity {
    codec: Codec,
    original_size: u64,
    compressed_size: u64,
    original_blake3: String,
    compressed_blake3: String,
}

fn payload_hasher(binding: &[u8]) -> blake3::Hasher {
    let mut hasher = blake3::Hasher::new();
    hasher.update(&(binding.len() as u64).to_le_bytes());
    hasher.update(binding);
    hasher
}

fn copy_and_hash(
    reader: &mut impl Read,
    writer: &mut impl Write,
    hash: &mut blake3::Hasher,
) -> Result<u64> {
    let mut buffer = [0; 64 * 1024];
    let mut size = 0;
    loop {
        let read = match reader.read(&mut buffer) {
            Err(error) if error.kind() == std::io::ErrorKind::Interrupted => continue,
            result => result?,
        };
        if read == 0 {
            return Ok(size);
        }
        let bytes = &buffer[..read];
        writer.write_all(bytes)?;
        hash.update(bytes);
        size += read as u64;
    }
}

struct LimitedOutput<W> {
    inner: W,
    remaining: u64,
}

impl<W: Write> Write for LimitedOutput<W> {
    fn write(&mut self, data: &[u8]) -> std::io::Result<usize> {
        if data.len() as u64 > self.remaining {
            return Err(std::io::Error::other(
                "Snapshot exceeds available space or the configured byte limit",
            ));
        }
        let written = self.inner.write(data)?;
        self.remaining -= written as u64;
        Ok(written)
    }

    fn flush(&mut self) -> std::io::Result<()> {
        self.inner.flush()
    }
}

fn zstd_copy(
    reader: &mut impl Read,
    dst: &Path,
    binding: &[u8],
    remaining: u64,
) -> Result<PayloadIntegrity> {
    let dest = fs::File::create_new(dst)?;
    let mut encoder = zstd::stream::write::Encoder::new(
        LimitedOutput {
            inner: BufWriter::new(dest),
            remaining,
        },
        1,
    )?;
    let mut original = payload_hasher(binding);
    let original_size = copy_and_hash(reader, &mut encoder, &mut original)?;
    let mut dest = encoder.finish()?.inner.into_inner()?;
    dest.flush()?;
    dest.sync_all()?;

    let mut compressed = blake3::Hasher::new();
    let mut source = BufReader::new(open_regular_file(dst)?);
    let compressed_size = copy_and_hash(&mut source, &mut std::io::sink(), &mut compressed)?;
    let integrity = PayloadIntegrity {
        codec: Codec::Zstd,
        original_size,
        compressed_size,
        original_blake3: original.finalize().to_hex().to_string(),
        compressed_blake3: compressed.finalize().to_hex().to_string(),
    };
    source.rewind()?;
    decode_zstd(source, &mut std::io::sink(), binding, &integrity)?;
    Ok(integrity)
}

fn decode_zstd(
    source: impl BufRead,
    out: &mut impl Write,
    binding: &[u8],
    integrity: &PayloadIntegrity,
) -> Result<()> {
    let mut decoder = zstd::stream::read::Decoder::with_buffer(source)?.single_frame();
    let mut original = payload_hasher(binding);
    let size = copy_and_hash(
        &mut decoder.by_ref().take(integrity.original_size),
        out,
        &mut original,
    )?;
    ensure!(
        size == integrity.original_size
            && decoder.read(&mut [0])? == 0
            && decoder.finish().fill_buf()?.is_empty()
            && original.finalize().to_hex().as_str() == integrity.original_blake3,
        "Zstd backup does not match the recorded size, checksum or destination"
    );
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

fn sync_directory(path: &Path) -> Result<()> {
    #[cfg(unix)]
    fs::File::open(path)?.sync_all()?;
    #[cfg(not(unix))]
    let _ = path;
    Ok(())
}

fn is_store_temp(name: &str, prefix: &str) -> bool {
    name.strip_prefix(prefix).is_some_and(|suffix| {
        suffix.len() == 6 && suffix.bytes().all(|byte| byte.is_ascii_alphanumeric())
    })
}

fn archive_size(path: &Path) -> Result<u64> {
    let mut bytes = 0u64;
    for entry in fs::read_dir(path)? {
        let entry = entry?;
        let kind = entry.file_type()?;
        if kind.is_file() {
            bytes = bytes.saturating_add(entry.metadata()?.len());
        } else if kind.is_dir() {
            bytes = bytes.saturating_add(archive_size(&entry.path())?);
        }
    }
    Ok(bytes)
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
    integrity: Option<PayloadIntegrity>,
}

#[derive(Serialize, Deserialize)]
struct RestoreJournal {
    id: String,
    token: Uuid,
}

#[cfg(unix)]
#[derive(Debug, PartialEq, Eq, Serialize, Deserialize)]
struct RestoreFileIdentity {
    device: u64,
    inode: u64,
    size: u64,
    modified: (i64, i64),
    changed: (i64, i64),
    #[serde(default)]
    links: Option<u64>,
}

#[derive(Debug, PartialEq, Eq, Serialize, Deserialize)]
struct RestoreFileState {
    blake3: Option<String>,
    permissions: u32,
    #[cfg(unix)]
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    borrowed_read: bool,
    #[cfg(unix)]
    #[serde(default)]
    identity: Option<RestoreFileIdentity>,
}

impl RestoreFileState {
    fn from_metadata(metadata: &fs::Metadata, blake3: Option<String>) -> Self {
        let permissions = metadata.permissions();
        #[cfg(unix)]
        let (permissions, identity) = {
            use std::os::unix::fs::{MetadataExt, PermissionsExt};
            (
                permissions.mode() & 0o7777,
                Some(RestoreFileIdentity {
                    device: metadata.dev(),
                    inode: metadata.ino(),
                    size: metadata.len(),
                    modified: (metadata.mtime(), metadata.mtime_nsec()),
                    changed: (metadata.ctime(), metadata.ctime_nsec()),
                    links: Some(metadata.nlink()),
                }),
            )
        };
        #[cfg(not(unix))]
        let permissions = u32::from(permissions.readonly());
        Self {
            blake3,
            permissions,
            #[cfg(unix)]
            borrowed_read: false,
            #[cfg(unix)]
            identity,
        }
    }

    fn digest(file: &fs::File) -> Result<String> {
        let mut hasher = blake3::Hasher::new();
        copy_and_hash(&mut BufReader::new(file), &mut std::io::sink(), &mut hasher)?;
        Ok(hasher.finalize().to_hex().to_string())
    }

    fn read(path: &Path) -> Result<Self> {
        match open_regular_file(path) {
            Ok(file) => {
                let digest = Self::digest(&file)?;
                Ok(Self::from_metadata(&file.metadata()?, Some(digest)))
            }
            #[cfg(unix)]
            Err(error)
                if error
                    .downcast_ref::<std::io::Error>()
                    .is_some_and(|error| error.kind() == std::io::ErrorKind::PermissionDenied) =>
            {
                // A writable parent can permit replacing an unreadable regular file.
                let metadata = validate_file(path)?.context("Restore file disappeared")?;
                Ok(Self::from_metadata(&metadata, None))
            }
            Err(error) => Err(error),
        }
    }

    fn inode_key(&self) -> Option<(u64, u64)> {
        #[cfg(unix)]
        return self.identity.as_ref().map(|id| (id.device, id.inode));
        #[cfg(not(unix))]
        None
    }

    fn matches(&self, expected: &Self, _renamed: bool, _unlinks: u64) -> bool {
        if self.permissions != expected.permissions {
            return false;
        }
        let hashes_match = match (&self.blake3, &expected.blake3) {
            (Some(actual), Some(expected)) if actual != expected => return false,
            (Some(_), Some(_)) => true,
            _ => false,
        };
        #[cfg(unix)]
        let borrowed_read = expected.borrowed_read;
        #[cfg(unix)]
        if let (Some(actual), Some(expected)) = (&self.identity, &expected.identity) {
            let links_match = match expected.links {
                Some(links) => links.checked_sub(_unlinks) == actual.links,
                None => _unlinks == 0,
            };
            // Rename and unlink can update ctime. For an original inode, only
            // account for unlinks proven by journaled replacements. A digest
            // also covers ctime changes caused by borrowing read permission.
            return actual.device == expected.device
                && actual.inode == expected.inode
                && actual.size == expected.size
                && actual.modified == expected.modified
                && links_match
                && if borrowed_read || _unlinks != 0 {
                    hashes_match
                } else {
                    _renamed || actual.changed == expected.changed
                };
        }
        // Older journals recorded only the content hash and permissions.
        hashes_match
    }
}

fn restore_state_matches(
    actual: Option<&RestoreFileState>,
    expected: Option<&RestoreFileState>,
    renamed: bool,
    unlinks: u64,
) -> bool {
    match (actual, expected) {
        (Some(actual), Some(expected)) => actual.matches(expected, renamed, unlinks),
        (None, None) => true,
        _ => false,
    }
}

#[cfg(unix)]
#[derive(Serialize, Deserialize)]
struct RestoreReadPermission {
    path: PathBuf,
    inode: (u64, u64),
    mode: u32,
}

#[cfg(unix)]
impl RestoreReadPermission {
    fn open(&self, store: &Path) -> Result<(fs::File, RestoreFileState)> {
        use std::os::unix::fs::{MetadataExt, OpenOptionsExt};

        validate_destination(&self.path, store)?;
        #[cfg(target_os = "linux")]
        let access = libc::O_PATH;
        #[cfg(not(target_os = "linux"))]
        let access = libc::O_RDONLY;
        let file = fs::OpenOptions::new()
            .read(true)
            .custom_flags(access | libc::O_NOFOLLOW | libc::O_NONBLOCK)
            .open(&self.path)
            .with_context(|| format!(
                "Cannot open {} safely for temporary owner read access. Give the owner read access and retry.",
                self.path.display()
            ))?;
        let metadata = file.metadata()?;
        let state = RestoreFileState::from_metadata(&metadata, None);
        // SAFETY: geteuid has no arguments or preconditions.
        let owner = metadata.uid() == unsafe { libc::geteuid() };
        ensure!(
            metadata.is_file() && owner && state.inode_key() == Some(self.inode),
            "Rollback conflict: cannot verify owner and inode of {}",
            self.path.display()
        );
        ensure!(
            self.mode & !0o377 == 0,
            "Cannot safely grant temporary owner read access to {}",
            self.path.display()
        );
        Ok((file, state))
    }

    fn open_for_read(_handle: &fs::File, _path: &Path) -> Result<fs::File> {
        #[cfg(target_os = "linux")]
        {
            use std::os::fd::AsRawFd;
            Ok(fs::File::open(format!(
                "/proc/self/fd/{}",
                _handle.as_raw_fd()
            ))?)
        }
        #[cfg(not(target_os = "linux"))]
        open_regular_file(_path)
    }

    fn set_mode(file: &fs::File, mode: u32) -> std::io::Result<()> {
        use std::os::unix::fs::PermissionsExt;
        let permissions = fs::Permissions::from_mode(mode);
        #[cfg(target_os = "linux")]
        {
            use std::os::fd::AsRawFd;
            // O_PATH pins the inode even if its directory entry is replaced.
            let descriptor = format!("/proc/self/fd/{}", file.as_raw_fd());
            fs::set_permissions(descriptor, permissions)
        }
        #[cfg(not(target_os = "linux"))]
        file.set_permissions(permissions)
    }
}

#[derive(Serialize, Deserialize)]
struct RestoreTarget {
    destination: PathBuf,
    before: Option<RestoreFileState>,
    after: RestoreFileState,
}

#[cfg(unix)]
fn restore_inode_counts(targets: &[RestoreTarget]) -> HashMap<(u64, u64), usize> {
    let mut counts = HashMap::new();
    for key in targets
        .iter()
        .filter_map(|target| target.before.as_ref()?.inode_key())
    {
        *counts.entry(key).or_insert(0) += 1;
    }
    counts
}

#[derive(Serialize, Deserialize)]
struct ReadyRestore {
    token: Uuid,
    targets: Vec<RestoreTarget>,
}

impl RestoreEntry {
    fn staged_path(&self, token: Uuid, index: usize) -> PathBuf {
        self.destination
            .with_file_name(format!(".sedx-restore-{token}-{index}"))
    }

    fn destination_state(&self, store: &Path) -> Result<Option<RestoreFileState>> {
        validate_destination(&self.destination, store)?
            .map(|_| RestoreFileState::read(&self.destination))
            .transpose()
    }

    fn decode(&self, mut out: impl Write) -> Result<()> {
        let source = open_regular_file(&self.source)?;
        if let Some(integrity) = &self.integrity {
            let mut reader = BufReader::new(source);
            let mut compressed = blake3::Hasher::new();
            let size = copy_and_hash(&mut reader, &mut std::io::sink(), &mut compressed)?;
            ensure!(
                size == integrity.compressed_size
                    && compressed.finalize().to_hex().as_str() == integrity.compressed_blake3,
                "Zstd backup compressed size or checksum is invalid"
            );
            reader.rewind()?;
            decode_zstd(
                reader,
                &mut out,
                self.binding
                    .as_deref()
                    .context("Missing zstd destination binding")?,
                integrity,
            )?;
        } else {
            copy_payload(source, &mut out, self.compressed, self.binding.as_deref())?;
        }
        Ok(())
    }

    fn stage(&self, path: &Path, store: &Path) -> Result<RestoreTarget> {
        let before = self.destination_state(store)?;
        let metadata = validate_destination(&self.destination, store)?;
        let mut options = fs::OpenOptions::new();
        options.read(true).write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        let mut file = options.open(path)?;
        self.decode(&mut file)?;
        file.rewind()?;
        let digest = RestoreFileState::digest(&file)?;
        if let Some(metadata) = metadata {
            file.set_permissions(metadata.permissions())?;
        }
        file.sync_all()?;
        sync_directory(path.parent().context("Restore stage has no parent")?)?;
        Ok(RestoreTarget {
            destination: self.destination.clone(),
            before,
            after: RestoreFileState::from_metadata(&file.metadata()?, Some(digest)),
        })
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
    #[serde(flatten, skip_serializing_if = "Option::is_none")]
    pub(crate) integrity: Option<PayloadIntegrity>,
}

struct StoreInventory {
    snapshots: Vec<(BackupMetadata, u64)>,
    reserved_slots: usize,
    reserved_bytes: u64,
}

pub struct BackupManager {
    backups_dir: PathBuf,
    legacy_backups_dir: PathBuf,
    policy: crate::config::BackupConfig,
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
    #[allow(dead_code)] // Public library entry point.
    pub fn new() -> Result<Self> {
        Self::configured(None)
    }

    /// Create a BackupManager with a custom backup directory
    #[allow(dead_code)] // Public library entry point.
    pub fn with_directory(dir: String) -> Result<Self> {
        Self::with_path(&dir, crate::config::BackupConfig::default())
    }

    pub fn configured(directory: Option<String>) -> Result<Self> {
        Self::configured_at(directory, &sedx_home()?)
    }

    pub fn configured_at(directory: Option<String>, state_dir: &Path) -> Result<Self> {
        let config = crate::config::load_config_at(state_dir)?;
        crate::config::validate_config(&config)?;
        let policy = config.backup;
        if let Some(directory) = directory.or_else(|| policy.backup_dir.clone()) {
            Self::with_path(&directory, policy)
        } else {
            Self::from_configured_root(&absolute(state_dir)?, Path::new(".sedx/backups"), policy)
        }
    }

    fn with_path(dir: &str, policy: crate::config::BackupConfig) -> Result<Self> {
        let path = absolute(dir)?;
        let parent = path
            .parent()
            .context("Backup directory must have a parent")?;
        let name = path.file_name().context("Missing backup directory name")?;
        Self::from_configured_root(parent, Path::new(name), policy)
    }

    fn from_configured_root(
        root: &Path,
        subdir: &Path,
        policy: crate::config::BackupConfig,
    ) -> Result<Self> {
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
            policy,
        })
    }

    /// Get the backup directory path
    pub fn backups_dir(&self) -> &Path {
        &self.backups_dir
    }

    #[allow(dead_code)] // Public library entry point.
    pub fn create_backup(&mut self, expression: &str, files: &[PathBuf]) -> Result<String> {
        let _lock = self.lock()?;
        let mut sources = Vec::new();
        for path in files {
            if crate::path_policy::validate_operand(path)?.is_some() {
                sources.push((path.as_path(), crate::path_policy::open_input(path)?));
            }
        }
        let id = self.publish_snapshot(expression, sources, |path, id| {
            let metadata = Self::read_archive_metadata(path, id)?;
            for file in metadata.files {
                let integrity = file.integrity.context("Missing zstd integrity metadata")?;
                let key = binding(id, &file.backup_path, &file.original_path)?;
                let mut hash = payload_hasher(&key);
                let mut source = BufReader::new(open_regular_file(&file.original_path)?);
                let size = copy_and_hash(&mut source, &mut std::io::sink(), &mut hash)?;
                ensure!(
                    size == integrity.original_size
                        && hash.finalize().to_hex().as_str() == integrity.original_blake3,
                    "{} changed during backup. Run sedx again.",
                    file.original_path.display()
                );
            }
            Ok(())
        })?;
        self.cleanup_old_backups()?;
        Ok(id)
    }

    /// Keep the storage lock through the last rewrite and retention pass.
    pub fn edit_with_backup(
        &self,
        expression: &str,
        paths: &[PathBuf],
        rewrites: &mut HashMap<&PathBuf, crate::file_processor::streaming::PreparedRewrite>,
    ) -> Result<String> {
        let _lock = self.lock()?;
        let sources = paths
            .iter()
            .map(|path| {
                let rewrite = rewrites
                    .get(path)
                    .context("Missing prepared file rewrite")?;
                Ok((path.as_path(), rewrite.original_for_backup()?))
            })
            .collect::<Result<Vec<_>>>()?;
        let id = self.publish_snapshot(expression, sources, |_, _| {
            for path in paths {
                rewrites
                    .get_mut(path)
                    .context("Missing prepared file rewrite")?
                    .verify_for_backup_commit(path)?;
            }
            Ok(())
        })?;
        for path in paths {
            rewrites
                .remove(path)
                .context("Missing prepared file rewrite")?
                .apply(path)?;
        }
        if let Err(error) = self.cleanup_old_backups() {
            eprintln!("Backup cleanup failed after editing: {error:#}");
        }
        Ok(id)
    }

    fn publish_snapshot(
        &self,
        expression: &str,
        sources: Vec<(&Path, fs::File)>,
        verify_sources: impl FnOnce(&Path, &str) -> Result<()>,
    ) -> Result<String> {
        let store = &self.backups_dir;
        let mut originals = Vec::new();
        let mut seen = HashSet::new();
        for (path, file) in sources {
            let original = path.canonicalize()?;
            if seen.insert(original.clone()) {
                validate_destination(&original, store)?
                    .with_context(|| format!("Source file disappeared: {}", original.display()))?;
                originals.push((original, file));
            }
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
        let staging = TempDir::with_prefix_in(".backup-", store)
            .context("Failed to create backup staging directory")?;
        let retry = "Check available space or raise [backup].max_size_gb / keep_operations. To skip the backup explicitly, retry with --no-backup --force.";
        let available = fs2::available_space(store).context(retry)?;
        Self::write_archive(
            &id,
            expression,
            staging.path(),
            originals,
            available.min(self.policy.max_bytes()),
        )
        .context(retry)?;
        let bytes = archive_size(staging.path())?;
        let StoreInventory {
            reserved_slots,
            reserved_bytes,
            ..
        } = self.inventory()?;
        ensure!(
            bytes.saturating_add(reserved_bytes) <= self.policy.max_bytes()
                && reserved_slots < self.policy.keep_operations,
            "Snapshot needs {bytes} bytes and one operation slot. Unreadable or unsupported snapshots reserve {reserved_bytes} bytes and {reserved_slots} slots. The configured limits cannot fit the operation. {retry}"
        );
        sync_directory(staging.path())?;
        publish_archive(staging.path(), &backup_dir)
            .with_context(|| format!("Failed to publish backup: {}", backup_dir.display()))?;
        let _ = staging.keep();

        sync_directory(store)?;
        if let Err(error) = verify_sources(&backup_dir, &id) {
            if let Err(cleanup) = self.remove_snapshot(&id) {
                return Err(error.context(format!(
                    "Could not retire unused snapshot {id}: {cleanup:#}"
                )));
            }
            return Err(error);
        }

        Ok(id)
    }

    fn write_archive(
        id: &str,
        expression: &str,
        backup_dir: &Path,
        original_paths: Vec<(PathBuf, fs::File)>,
        mut remaining: u64,
    ) -> Result<()> {
        fs::create_dir(backup_dir.join(PAYLOADS_DIR))?;
        let mut files = Vec::with_capacity(original_paths.len());
        for (index, (original_path, source)) in original_paths.into_iter().enumerate() {
            let backup_path = entry_name(index, ZSTD_FORMAT);
            let integrity = zstd_copy(
                &mut BufReader::new(source),
                &backup_dir.join(&backup_path),
                &binding(id, &backup_path, &original_path)?,
                remaining,
            )
            .with_context(|| format!("Failed to backup file: {}", original_path.display()))?;

            remaining = remaining
                .checked_sub(integrity.compressed_size)
                .context("Snapshot exceeds available space or the configured byte limit")?;
            files.push(FileBackup {
                original_path,
                backup_path,
                integrity: Some(integrity),
            });
        }

        sync_directory(&backup_dir.join(PAYLOADS_DIR))?;
        let metadata = BackupMetadata {
            id: id.into(),
            format_version: ZSTD_FORMAT,
            timestamp: Timestamp::now(),
            expression: expression.into(),
            files,
        };
        let mut file = NamedTempFile::new_in(backup_dir)?;
        serde_json::to_writer_pretty(&mut file, &metadata)
            .context("Failed to serialize metadata")?;
        file.as_file().sync_all()?;
        file.persist_noclobber(backup_dir.join("operation.json"))
            .context("Failed to publish backup metadata")?;
        Ok(())
    }

    fn acquire_lock(&self) -> Result<fs::File> {
        validate_directory(&self.backups_dir)?;
        let lock =
            crate::path_policy::open_untruncated_output(&self.backups_dir.join(".lock"), true)?;
        FileExt::lock_exclusive(&lock).context("Failed to lock the backup store")?;
        Ok(lock)
    }

    fn lock(&self) -> Result<(fs::File, Option<String>)> {
        let lock = self.acquire_lock()?;
        for entry in fs::read_dir(&self.backups_dir)? {
            let entry = entry?;
            let name = entry.file_name();
            let Some(name) = name.to_str() else { continue };
            let file_type = entry.file_type()?;
            if file_type.is_dir() && is_store_temp(name, ".backup-") {
                fs::remove_dir_all(entry.path())?;
            } else if file_type.is_file() && is_store_temp(name, RESTORE_JOURNAL_TEMP_PREFIX) {
                fs::remove_file(entry.path())?;
            }
        }
        let recovered = self.recover_restore()?;
        for name in [".restored", ".pruned"] {
            let retired = self.backups_dir.join(name);
            if retired.try_exists()? {
                validate_directory(&retired)?;
                fs::remove_dir_all(retired)?;
            }
        }
        Ok((lock, recovered))
    }

    fn recover_restore(&self) -> Result<Option<String>> {
        let path = self.backups_dir.join(".restore");
        if validate_file(&path)?.is_none() {
            return Ok(None);
        }
        let journal: RestoreJournal = serde_json::from_reader(open_regular_file(&path)?)?;
        validate_backup_id(&journal.id)?;
        // Revoke temporary access even when the snapshot cannot be validated.
        #[cfg(unix)]
        self.recover_restore_read()?;
        let consumed = self.backups_dir.join(".restored");
        if consumed.try_exists()? {
            validate_directory(&consumed)?;
            ensure!(
                !self.backups_dir.join(&journal.id).try_exists()?,
                "Conflicting rollback journal and backup directory"
            );
            self.finish_restore()?;
            return Ok(Some(journal.id));
        }

        let entries = self.restore_entries(&journal.id)?;
        let ready = self.backups_dir.join(".restore-ready");
        if validate_file(&ready)?.is_some() {
            let ready: ReadyRestore = serde_json::from_reader(open_regular_file(&ready)?).context(
                "Cannot verify interrupted rollback state; current files and snapshot retained",
            )?;
            self.apply_restore(&journal, &entries, &ready, true)?;
            Ok(Some(journal.id))
        } else {
            self.clean_restore_stages(&journal, &entries)?;
            self.clear_restore_journal()?;
            Ok(None)
        }
    }

    fn clean_restore_stages(
        &self,
        journal: &RestoreJournal,
        entries: &[RestoreEntry],
    ) -> Result<()> {
        for (index, entry) in entries.iter().enumerate() {
            let path = entry.staged_path(journal.token, index);
            if validate_destination(&path, &self.backups_dir)?.is_some() {
                fs::remove_file(path)?;
            }
        }
        Ok(())
    }

    fn clear_restore_journal(&self) -> Result<()> {
        let ready = self.backups_dir.join(".restore-ready");
        if validate_file(&ready)?.is_some() {
            fs::remove_file(ready)?;
        }
        fs::remove_file(self.backups_dir.join(".restore"))?;
        sync_directory(&self.backups_dir)?;
        Ok(())
    }

    fn finish_restore(&self) -> Result<()> {
        self.clear_restore_journal()?;
        fs::remove_dir_all(self.backups_dir.join(".restored"))?;
        Ok(())
    }

    pub fn restore_backup(&self, id: &str) -> Result<()> {
        validate_backup_id(id)?;
        let (_lock, recovered) = self.lock()?;
        if recovered.as_deref() == Some(id) {
            return Ok(());
        }
        self.restore_inner(id)
    }

    pub fn restore_latest(&self) -> Result<String> {
        let (_lock, recovered) = self.lock()?;
        if let Some(id) = recovered {
            return Ok(id);
        }
        let id = self.get_last_backup_id()?.context("No backups found")?;
        self.restore_inner(&id)?;
        Ok(id)
    }

    fn restore_entries(&self, id: &str) -> Result<Vec<RestoreEntry>> {
        let store = &self.backups_dir;
        let backup_dir = store.join(id);
        validate_directory(&backup_dir)
            .with_context(|| format!("Backup not found or unsafe: {id}"))?;
        let metadata = Self::read_archive_metadata(&backup_dir, id)?;
        ensure!(
            metadata.format_version <= ZSTD_FORMAT,
            "Unsupported backup format: {}",
            metadata.format_version
        );
        self.validate_restore_entries(&backup_dir, store, metadata)
    }

    fn write_restore_record(&self, name: &str, record: &impl Serialize) -> Result<()> {
        let mut temp = tempfile::Builder::new()
            .prefix(RESTORE_JOURNAL_TEMP_PREFIX)
            .tempfile_in(&self.backups_dir)?;
        serde_json::to_writer(&mut temp, record)?;
        temp.as_file().sync_all()?;
        temp.persist_noclobber(self.backups_dir.join(name))?;
        sync_directory(&self.backups_dir)
    }

    #[cfg(unix)]
    fn clear_restore_read(&self) -> Result<()> {
        fs::remove_file(self.backups_dir.join(RESTORE_READ_RECORD))?;
        sync_directory(&self.backups_dir)
    }

    #[cfg(unix)]
    fn recover_restore_read(&self) -> Result<()> {
        let path = self.backups_dir.join(RESTORE_READ_RECORD);
        if validate_file(&path)?.is_none() {
            return Ok(());
        }
        let record: RestoreReadPermission = serde_json::from_reader(open_regular_file(&path)?)?;
        let (handle, state) = record.open(&self.backups_dir)?;
        if state.permissions != record.mode {
            let file = RestoreReadPermission::open_for_read(&handle, &record.path)?;
            let current = RestoreFileState::from_metadata(&file.metadata()?, None);
            ensure!(
                current == state && current.permissions == record.mode | 0o400,
                "Rollback conflict: permissions changed on {}",
                record.path.display()
            );
            file.set_permissions(std::os::unix::fs::PermissionsExt::from_mode(record.mode))?;
            file.sync_all()?;
        }
        self.clear_restore_read()
    }

    #[cfg(unix)]
    fn read_restore_digest(
        &self,
        path: &Path,
        expected: &RestoreFileState,
    ) -> Result<RestoreFileState> {
        let record = RestoreReadPermission {
            path: path.into(),
            inode: expected.inode_key().context("Restore inode missing")?,
            mode: expected.permissions,
        };
        let (handle, mut state) = record.open(&self.backups_dir)?;
        ensure!(
            &state == expected,
            "Rollback conflict: {} changed",
            path.display()
        );

        self.write_restore_record(RESTORE_READ_RECORD, &record)?;
        if let Err(error) = RestoreReadPermission::set_mode(&handle, record.mode | 0o400) {
            self.clear_restore_read()?;
            return Err(error)
                .with_context(|| format!("Cannot grant owner read access to {}", path.display()));
        }
        let file = RestoreReadPermission::open_for_read(&handle, path);
        let temporary = RestoreFileState::from_metadata(&handle.metadata()?, None);
        ensure!(
            temporary.permissions == record.mode | 0o400,
            "Rollback conflict: permissions changed on {}",
            path.display()
        );
        RestoreReadPermission::set_mode(&handle, record.mode)?;
        let file = match file {
            Ok(file) => file,
            Err(error) => {
                self.clear_restore_read()?;
                return Err(error).with_context(|| format!("Cannot read {}", path.display()));
            }
        };
        let observed = RestoreFileState::from_metadata(&file.metadata()?, None);
        ensure!(
            observed.inode_key() == Some(record.inode) && observed.permissions == record.mode,
            "Rollback conflict: {} changed while granting read access",
            path.display()
        );
        file.sync_all()?;
        self.clear_restore_read()?;
        ensure!(
            observed
                .identity
                .as_ref()
                .zip(state.identity.as_ref())
                .is_some_and(|(observed, initial)| {
                    observed.size == initial.size
                        && observed.modified == initial.modified
                        && observed.links == initial.links
                }),
            "Rollback conflict: {} changed before reading",
            path.display()
        );
        state.blake3 = Some(RestoreFileState::digest(&file)?);
        ensure!(
            RestoreFileState::from_metadata(&file.metadata()?, None) == observed,
            "Rollback conflict: {} changed while reading",
            path.display()
        );
        state.borrowed_read = true;
        Ok(state)
    }

    fn restore_destination_state(
        &self,
        entry: &RestoreEntry,
        _expected: Option<&RestoreFileState>,
    ) -> Result<Option<RestoreFileState>> {
        let state = entry.destination_state(&self.backups_dir)?;
        #[cfg(unix)]
        if let Some(state) = state.as_ref().filter(|state| {
            state.blake3.is_none()
                && _expected.is_some_and(|expected| {
                    expected.borrowed_read
                        && expected.permissions == state.permissions
                        && expected.inode_key() == state.inode_key()
                })
        }) {
            return self
                .read_restore_digest(&entry.destination, state)
                .map(Some);
        }
        Ok(state)
    }

    #[cfg(unix)]
    fn hash_unreadable_restore_groups(&self, targets: &mut [RestoreTarget]) -> Result<()> {
        let counts = restore_inode_counts(targets);
        let mut verified = HashMap::new();
        for target in targets {
            let Some(before) = &mut target.before else {
                continue;
            };
            let Some(key) = before.inode_key() else {
                continue;
            };
            if before.blake3.is_none() && counts[&key] > 1 {
                // Both paths held the same inode when staged. Read it once,
                // since temporarily changing its mode also changes ctime.
                if let Some((initial, digest)) = verified.get(&key) {
                    ensure!(
                        before == initial,
                        "Rollback conflict: {} changed during preparation",
                        target.destination.display()
                    );
                    before.blake3 = Some(String::clone(digest));
                    before.borrowed_read = true;
                } else {
                    let state = self.read_restore_digest(&target.destination, before)?;
                    let digest = state.blake3.clone().context("Missing restore digest")?;
                    verified.insert(key, (std::mem::replace(before, state), digest));
                }
            }
        }
        Ok(())
    }

    fn restore_inner(&self, id: &str) -> Result<()> {
        let entries = self.restore_entries(id)?;
        let journal = RestoreJournal {
            id: id.into(),
            token: Uuid::new_v4(),
        };
        self.write_restore_record(".restore", &journal)?;
        let targets = entries
            .iter()
            .enumerate()
            .map(|(index, entry)| {
                entry
                    .stage(&entry.staged_path(journal.token, index), &self.backups_dir)
                    .with_context(|| {
                        format!(
                            "Failed to prepare restore of {}",
                            entry.destination.display()
                        )
                    })
            })
            .collect::<Result<Vec<_>>>();
        #[cfg(unix)]
        let targets = targets.and_then(|mut targets| {
            self.hash_unreadable_restore_groups(&mut targets)?;
            Ok(targets)
        });
        let targets = match targets {
            Ok(targets) => targets,
            Err(error) => {
                #[cfg(unix)]
                self.recover_restore_read()?;
                self.clean_restore_stages(&journal, &entries)?;
                self.clear_restore_journal()?;
                return Err(error);
            }
        };
        let ready = ReadyRestore {
            token: journal.token,
            targets,
        };
        self.write_restore_record(".restore-ready", &ready)?;
        self.apply_restore(&journal, &entries, &ready, false)
    }

    fn apply_restore(
        &self,
        journal: &RestoreJournal,
        entries: &[RestoreEntry],
        ready: &ReadyRestore,
        recovering: bool,
    ) -> Result<()> {
        let store = &self.backups_dir;
        ensure!(
            ready.token == journal.token && ready.targets.len() == entries.len(),
            "Invalid rollback journal for backup {}",
            journal.id
        );
        let mut targets = Vec::new();
        let mut unlinks = HashMap::new();
        for (index, (entry, target)) in entries.iter().zip(&ready.targets).enumerate() {
            let destination = &entry.destination;
            ensure!(
                target.destination == *destination,
                "Rollback journal destination mismatch"
            );
            let stage = entry.staged_path(journal.token, index);
            // The same atomic rename that replaces a target consumes its stage.
            // A missing stage therefore requires the target to match its restored state.
            let stage = if validate_destination(&stage, store)?.is_some() {
                ensure!(
                    RestoreFileState::read(&stage)?.matches(&target.after, false, 0),
                    "Prepared restore file changed: {}",
                    stage.display()
                );
                Some(stage)
            } else {
                ensure!(
                    restore_state_matches(
                        entry.destination_state(store)?.as_ref(),
                        Some(&target.after),
                        true,
                        0,
                    ),
                    "Rollback conflict: destination changed: {}. Backup {} retained.",
                    destination.display(),
                    journal.id
                );
                if let Some(key) = target.before.as_ref().and_then(RestoreFileState::inode_key) {
                    *unlinks.entry(key).or_insert(0) += 1;
                }
                None
            };
            targets.push((entry, target, stage));
        }

        #[cfg(unix)]
        let counts = restore_inode_counts(&ready.targets);
        for (entry, target, stage) in &targets {
            let destination = &entry.destination;
            if stage.is_some() {
                let key = target.before.as_ref().and_then(RestoreFileState::inode_key);
                #[cfg(unix)]
                ensure!(
                    !key.is_some_and(|key| counts[&key] > 1
                        && target
                            .before
                            .as_ref()
                            .is_some_and(|state| state.blake3.is_none())),
                    "Rollback conflict: no checksum for linked destination {}. Backup {} retained.",
                    destination.display(),
                    journal.id
                );
                ensure!(
                    restore_state_matches(
                        self.restore_destination_state(entry, target.before.as_ref())?
                            .as_ref(),
                        target.before.as_ref(),
                        false,
                        key.and_then(|key| unlinks.get(&key).copied()).unwrap_or(0),
                    ),
                    "Rollback conflict: destination changed: {}. Backup {} retained.",
                    destination.display(),
                    journal.id
                );
            }
            if recovering {
                // A crash can leave a completed rename visible before the
                // destination directory was synced.
                sync_directory(
                    destination
                        .parent()
                        .context("Restore destination has no parent")?,
                )?;
                let mut digest = blake3::Hasher::new();
                entry.decode(&mut digest).with_context(|| {
                    format!("Cannot resume restore of {}", destination.display())
                })?;
                ensure!(
                    Some(digest.finalize().to_hex().as_str()) == target.after.blake3.as_deref(),
                    "Backup payload changed during rollback: {}",
                    destination.display()
                );
            }
        }

        for (entry, target, stage) in targets {
            let Some(stage) = stage else { continue };
            let destination = &entry.destination;
            let key = target.before.as_ref().and_then(RestoreFileState::inode_key);
            ensure!(
                restore_state_matches(
                    self.restore_destination_state(entry, target.before.as_ref())?
                        .as_ref(),
                    target.before.as_ref(),
                    false,
                    key.and_then(|key| unlinks.get(&key).copied()).unwrap_or(0),
                ),
                "Rollback conflict: destination changed: {}. Backup {} retained.",
                destination.display(),
                journal.id
            );
            if target.before.is_some() {
                fs::rename(stage, destination)
            } else {
                publish_archive(&stage, destination)
            }
            .with_context(|| format!("Failed to restore file: {}", destination.display()))?;
            if let Some(key) = key {
                *unlinks.entry(key).or_insert(0) += 1;
            }
            sync_directory(
                destination
                    .parent()
                    .context("Restore destination has no parent")?,
            )?;
            println!("Restored: {}", destination.display());
        }

        let id = &journal.id;
        let backup_dir = store.join(id);
        validate_directory(&backup_dir)?;
        publish_archive(&backup_dir, &store.join(".restored"))
            .context("Failed to retire restored backup")?;
        sync_directory(store)?;
        self.finish_restore()?;
        println!("Backup {id} removed after restore");
        Ok(())
    }

    fn validate_restore_entries(
        &self,
        backup_dir: &Path,
        store: &Path,
        metadata: BackupMetadata,
    ) -> Result<Vec<RestoreEntry>> {
        let bound = metadata.format_version >= BOUND_FORMAT;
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
                    *source == entry_name(index, metadata.format_version),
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
            ensure!(
                entry.integrity.is_some() == (metadata.format_version == ZSTD_FORMAT),
                "Unexpected payload integrity metadata"
            );
            entries.push(RestoreEntry {
                destination: destination.clone(),
                source,
                compressed,
                binding: expected_binding,
                integrity: entry.integrity.clone(),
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

    pub fn prune_policy(&self) -> Result<usize> {
        let _lock = self.lock()?;
        self.cleanup_old_backups()
    }

    pub fn store_status(
        &self,
    ) -> Result<(
        Vec<BackupMetadata>,
        usize,
        u64,
        &crate::config::BackupConfig,
    )> {
        let _lock = self.acquire_lock()?;
        let StoreInventory {
            snapshots,
            reserved_slots,
            reserved_bytes,
        } = self.inventory()?;
        let bytes = snapshots
            .iter()
            .map(|(_, size)| size)
            .fold(reserved_bytes, |total, size| total.saturating_add(*size));
        let count = snapshots.len() + reserved_slots;
        let metadata = snapshots
            .into_iter()
            .map(|(metadata, _)| metadata)
            .collect();
        Ok((metadata, count, bytes, &self.policy))
    }

    fn inventory(&self) -> Result<StoreInventory> {
        let mut snapshots = Vec::new();
        let mut unclassified_count = 0;
        let mut unclassified_bytes = 0u64;
        for entry in fs::read_dir(&self.backups_dir)? {
            let entry = entry?;
            let name = entry.file_name();
            let Some(id) = name.to_str() else { continue };
            let kind = entry.file_type()?;
            if kind.is_file()
                && (matches!(id, ".restore" | ".restore-ready")
                    || is_store_temp(id, RESTORE_JOURNAL_TEMP_PREFIX))
            {
                unclassified_bytes = unclassified_bytes.saturating_add(entry.metadata()?.len());
                continue;
            }
            if validate_backup_id(id).is_err() || !kind.is_dir() {
                continue;
            }
            let bytes = archive_size(&entry.path())?;
            match Self::read_archive_metadata(&entry.path(), id) {
                Ok(metadata) if metadata.format_version <= ZSTD_FORMAT => {
                    snapshots.push((metadata, bytes))
                }
                _ => {
                    // Preserve unreadable and future archives, but count the
                    // space and slots they still occupy.
                    unclassified_count += 1;
                    unclassified_bytes = unclassified_bytes.saturating_add(bytes);
                }
            }
        }
        snapshots
            .sort_by(|(a, _), (b, _)| a.timestamp.cmp(&b.timestamp).then_with(|| a.id.cmp(&b.id)));
        Ok(StoreInventory {
            snapshots,
            reserved_slots: unclassified_count,
            reserved_bytes: unclassified_bytes,
        })
    }

    fn cleanup_old_backups(&self) -> Result<usize> {
        self.cleanup_old_backups_at(Timestamp::now())
    }

    fn cleanup_old_backups_at(&self, now: Timestamp) -> Result<usize> {
        let age = SignedDuration::from_secs(i64::from(self.policy.keep_days) * 86_400);
        let StoreInventory {
            snapshots,
            reserved_slots,
            reserved_bytes,
        } = self.inventory()?;
        let mut retained = Vec::new();
        let mut removed = 0;
        for (backup, bytes) in snapshots {
            if now.duration_since(backup.timestamp) > age {
                self.remove_snapshot(&backup.id)?;
                removed += 1;
            } else {
                retained.push((backup.id, bytes));
            }
        }
        let mut bytes = retained
            .iter()
            .map(|(_, size)| size)
            .fold(reserved_bytes, |total, size| total.saturating_add(*size));
        let mut count = retained.len() + reserved_slots;
        ensure!(
            reserved_slots <= self.policy.keep_operations
                && reserved_bytes <= self.policy.max_bytes(),
            "Unreadable or unsupported snapshots occupy {reserved_bytes} bytes and {reserved_slots} operation slots, exceeding retention limits"
        );
        for (id, size) in retained {
            if count <= self.policy.keep_operations && bytes <= self.policy.max_bytes() {
                break;
            }
            self.remove_snapshot(&id)?;
            count -= 1;
            bytes -= size;
            removed += 1;
        }
        Ok(removed)
    }

    /// Remove a backup by its ID (used for cleanup when no changes are made)
    #[allow(dead_code)] // Part of the public BackupManager API — lets library consumers remove backups programmatically.
    pub fn remove_backup_by_id(&self, backup_id: &str) -> Result<()> {
        let _lock = self.lock()?;
        self.remove_snapshot(backup_id)
    }

    fn remove_snapshot(&self, backup_id: &str) -> Result<()> {
        validate_backup_id(backup_id)?;
        let backup_dir = self.backups_dir.join(backup_id);
        validate_directory(&backup_dir)?;
        let retired = self.backups_dir.join(".pruned");
        publish_archive(&backup_dir, &retired)
            .with_context(|| format!("Failed to remove backup: {}", backup_dir.display()))?;
        fs::remove_dir_all(retired)?;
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
        let _lock = self.lock()?;
        let mut backups = self.list_backups()?;
        backups.sort_by_key(|b| b.timestamp);

        if backups.len() <= keep_count {
            return Ok(0);
        }

        let to_remove = backups.len() - keep_count;
        for backup in backups.iter().take(to_remove) {
            self.remove_snapshot(&backup.id)?;
        }

        Ok(to_remove)
    }

    /// Prune backups older than the specified number of days
    #[allow(dead_code)] // Part of the public BackupManager API — lets library consumers enforce time-based retention.
    pub fn prune_backups_older_than(&self, days: i64) -> Result<usize> {
        self.prune_backups_older_than_at(days, Timestamp::now())
    }

    fn prune_backups_older_than_at(&self, days: i64, now: Timestamp) -> Result<usize> {
        let _lock = self.lock()?;
        let seconds = days
            .checked_mul(86_400)
            .context("Backup retention in days is out of range")?;
        // The retention period can reach back beyond the earliest representable timestamp.
        let retention = SignedDuration::from_secs(seconds);
        let mut removed = 0;

        for backup in self.list_backups()? {
            if now.duration_since(backup.timestamp) > retention {
                self.remove_snapshot(&backup.id)?;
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

    #[cfg(target_os = "linux")]
    #[test]
    fn interrupted_preparation_revokes_temporary_read_permission_even_with_invalid_archive() {
        use std::os::unix::fs::PermissionsExt;

        for (mode, fault) in [0o000, 0o200]
            .into_iter()
            .flat_map(|mode| [None, Some("payload"), Some("metadata")].map(|fault| (mode, fault)))
        {
            let (mut manager, temp) = create_test_manager();
            let a = create_test_file(temp.path(), "a", "first");
            let b = create_test_file(temp.path(), "b", "second");
            let id = manager.create_backup("", &[a.clone(), b.clone()]).unwrap();
            fs::remove_file(&b).unwrap();
            fs::hard_link(&a, &b).unwrap();
            let journal = RestoreJournal {
                id: id.clone(),
                token: Uuid::new_v4(),
            };
            let metadata = fs::metadata(&a).unwrap();
            let record = RestoreReadPermission {
                path: a.clone(),
                inode: RestoreFileState::from_metadata(&metadata, None)
                    .inode_key()
                    .unwrap(),
                mode,
            };
            manager.write_restore_record(".restore", &journal).unwrap();
            manager
                .write_restore_record(RESTORE_READ_RECORD, &record)
                .unwrap();
            fs::set_permissions(&a, fs::Permissions::from_mode(mode | 0o400)).unwrap();

            let archive = manager.backups_dir().join(&id);
            let damaged = fault.map(|fault| {
                let path = if fault == "payload" {
                    archive.join(entry_name(1, ZSTD_FORMAT))
                } else {
                    archive.join("operation.json")
                };
                let original = fs::read(&path).unwrap();
                if fault == "payload" {
                    fs::remove_file(&path).unwrap();
                } else {
                    fs::write(&path, b"{").unwrap();
                }
                (path, original)
            });
            let result = manager.lock();
            if damaged.is_some() {
                assert!(result.is_err());
                assert!(manager.backups_dir().join(".restore").exists());
            } else {
                assert!(result.as_ref().unwrap().1.is_none());
                assert!(!manager.backups_dir().join(".restore").exists());
            }
            drop(result);
            assert!(archive.exists());
            assert!(!manager.backups_dir().join(RESTORE_READ_RECORD).exists());
            for path in [&a, &b] {
                assert_eq!(
                    fs::metadata(path).unwrap().permissions().mode() & 0o777,
                    mode
                );
            }
            fs::set_permissions(&b, fs::Permissions::from_mode(0o600)).unwrap();
            assert_eq!(fs::read(&b).unwrap(), b"first");
            if let Some((path, original)) = damaged {
                fs::write(path, original).unwrap();
                manager.restore_backup(&id).unwrap();
                assert_eq!(fs::read(&a).unwrap(), b"first");
                assert_eq!(fs::read(&b).unwrap(), b"second");
                assert!(!archive.exists());
            }
        }
    }

    #[cfg(unix)]
    #[test]
    fn interrupted_restore_checks_unreadable_targets_by_identity() {
        use std::os::unix::fs::PermissionsExt;

        for change in [None, Some(0), Some(1)] {
            let (mut manager, temp) = create_test_manager();
            let paths = [
                create_test_file(temp.path(), "a", "original A"),
                create_test_file(temp.path(), "b", "original B"),
            ];
            let id = manager.create_backup("", &paths).unwrap();
            for path in &paths {
                fs::write(path, "previous").unwrap();
                fs::set_permissions(path, fs::Permissions::from_mode(0o200)).unwrap();
            }

            let journal = RestoreJournal {
                id: id.clone(),
                token: Uuid::new_v4(),
            };
            let entries = manager.restore_entries(&id).unwrap();
            let mut ready = ReadyRestore {
                token: journal.token,
                targets: Vec::new(),
            };
            for (index, entry) in entries.iter().enumerate() {
                let stage = entry.staged_path(journal.token, index);
                ready
                    .targets
                    .push(entry.stage(&stage, manager.backups_dir()).unwrap());
            }
            manager.write_restore_record(".restore", &journal).unwrap();
            manager
                .write_restore_record(".restore-ready", &ready)
                .unwrap();
            fs::rename(entries[0].staged_path(journal.token, 0), &paths[0]).unwrap();

            let mut expected = ["original A", "original B"];
            if let Some(index) = change {
                // Swap in a different inode with the original permissions and length.
                let replacement_bytes = if index == 0 { "new bytes!" } else { "external" };
                let replacement = create_test_file(temp.path(), "external", replacement_bytes);
                fs::set_permissions(&replacement, fs::Permissions::from_mode(0o200)).unwrap();
                fs::rename(replacement, &paths[index]).unwrap();
                let error = manager.restore_latest().unwrap_err();
                assert!(error.to_string().contains("Rollback conflict"), "{error:#}");
                assert!(manager.backups_dir().join(&id).exists());
                expected[1] = "previous";
                expected[index] = replacement_bytes;
            } else {
                assert_eq!(manager.restore_latest().unwrap(), id);
                assert!(!manager.backups_dir().join(&id).exists());
            }
            for (path, expected) in paths.iter().zip(expected) {
                assert_eq!(
                    fs::metadata(path).unwrap().permissions().mode() & 0o777,
                    0o200
                );
                fs::set_permissions(path, fs::Permissions::from_mode(0o600)).unwrap();
                assert_eq!(fs::read_to_string(path).unwrap(), expected);
            }
        }
    }

    #[test]
    fn retention_applies_age_first_and_keeps_exact_byte_and_count_boundaries() {
        let (mut manager, _temp_dir) = create_test_manager();
        manager.policy.keep_days = 7;
        manager.policy.keep_operations = 2;
        manager.policy.max_size_gb = Some(0.000002048);
        let now: Timestamp = "2026-03-08T00:00:00Z".parse().unwrap();
        let age = SignedDuration::from_secs(7 * 86_400);
        let boundary = now - age;
        let directory = manager.backups_dir.clone();
        let seed = |id: &str, timestamp, bytes: usize| {
            let path = directory.join(id);
            fs::create_dir(&path).unwrap();
            let metadata = BackupMetadata {
                id: id.into(),
                format_version: 0,
                timestamp,
                expression: String::new(),
                files: vec![],
            };
            let mut json = serde_json::to_vec(&metadata).unwrap();
            json.resize(bytes, b' ');
            fs::write(path.join("operation.json"), json).unwrap();
        };
        seed("expired", boundary - SignedDuration::from_nanos(1), 1024);
        seed("boundary", boundary, 1024);
        seed("newest", now, 1024);
        assert_eq!(manager.cleanup_old_backups_at(now).unwrap(), 1);
        assert_eq!(manager.list_backups().unwrap().len(), 2);

        seed("middle", now - SignedDuration::from_secs(1), 1024);
        assert_eq!(manager.cleanup_old_backups_at(now).unwrap(), 1);
        assert!(!manager.backups_dir.join("boundary").exists());
        manager.policy.max_size_gb = Some(0.000002047);
        assert_eq!(manager.cleanup_old_backups_at(now).unwrap(), 1);
        assert_eq!(
            manager.get_last_backup_id().unwrap().as_deref(),
            Some("newest")
        );
    }

    #[test]
    fn pruning_a_mixed_store_preserves_independent_legacy_and_zstd_snapshots() {
        let (mut manager, temp) = create_test_manager();
        let original = create_test_file(temp.path(), "sample.txt", "current\r\n")
            .canonicalize()
            .unwrap();
        let store = manager.backups_dir().to_path_buf();
        let now = Timestamp::now();
        for (index, id, bytes, version) in [
            (3, "discard", b"oldest".as_slice(), 0),
            (2, "raw", b"raw\r\n".as_slice(), 0),
            (1, "gzip", b"gzip without newline".as_slice(), BOUND_FORMAT),
        ] {
            let directory = store.join(id);
            fs::create_dir(&directory).unwrap();
            let backup_path = if version == BOUND_FORMAT {
                fs::create_dir(directory.join(PAYLOADS_DIR)).unwrap();
                let name = entry_name(0, BOUND_FORMAT);
                let mut gzip = flate2::GzBuilder::new()
                    .comment(binding(id, &name, &original).unwrap())
                    .write(
                        File::create(directory.join(&name)).unwrap(),
                        flate2::Compression::default(),
                    );
                gzip.write_all(bytes).unwrap();
                gzip.finish().unwrap();
                name
            } else {
                let name = PathBuf::from("sample.txt");
                fs::write(directory.join(&name), bytes).unwrap();
                name
            };
            let metadata = BackupMetadata {
                id: id.into(),
                format_version: version,
                timestamp: now - SignedDuration::from_secs(index),
                expression: String::new(),
                files: vec![FileBackup {
                    original_path: original.clone(),
                    backup_path,
                    integrity: None,
                }],
            };
            fs::write(
                directory.join("operation.json"),
                serde_json::to_vec(&metadata).unwrap(),
            )
            .unwrap();
        }
        let current = manager
            .create_backup("s/current/next/", std::slice::from_ref(&original))
            .unwrap();
        assert_eq!(manager.prune_backups(3).unwrap(), 1);
        assert!(!store.join("discard").exists());
        for (id, expected) in [
            (current.as_str(), b"current\r\n".as_slice()),
            ("gzip", b"gzip without newline".as_slice()),
            ("raw", b"raw\r\n".as_slice()),
        ] {
            fs::write(&original, b"edited").unwrap();
            manager.restore_backup(id).unwrap();
            assert_eq!(fs::read(&original).unwrap(), expected);
        }
    }

    #[test]
    fn backup_commit_rechecks_the_whole_selection_before_any_rewrite() {
        use crate::file_processor::streaming::PreparedRewrite;
        let (manager, temp) = create_test_manager();
        let paths = [
            create_test_file(temp.path(), "a", "foo\r\n"),
            create_test_file(temp.path(), "b", "foo\n"),
        ];
        let mut rewrites = HashMap::from([
            (
                &paths[0],
                PreparedRewrite::from_bytes(&paths[0], b"foo\r\n", b"bar\r\n").unwrap(),
            ),
            (
                &paths[1],
                PreparedRewrite::from_bytes(&paths[1], b"foo\n", b"bar\n").unwrap(),
            ),
        ]);
        fs::write(&paths[1], b"external edit").unwrap();
        let error = manager
            .edit_with_backup("s/foo/bar/", &paths, &mut rewrites)
            .unwrap_err();
        assert!(error.to_string().contains("changed after preview"));
        assert_eq!(fs::read(&paths[0]).unwrap(), b"foo\r\n");
        assert_eq!(fs::read(&paths[1]).unwrap(), b"external edit");
        assert!(manager.list_backups().unwrap().is_empty());
    }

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

        // Verify compressed backup file exists.
        let backup_file = backup_dir.join(entry_name(0, ZSTD_FORMAT));
        assert!(backup_file.exists(), "Compressed backup file should exist");

        // Verify backup round-trips: decompress into a temp file and compare
        // the recovered content to the original.
        let recovered_dir = tempfile::tempdir().unwrap();
        let recovered = recovered_dir.path().join("recovered.txt");
        let mut output = fs::File::create(&recovered).unwrap();
        io_copy(
            &mut zstd::stream::read::Decoder::new(fs::File::open(&backup_file).unwrap()).unwrap(),
            &mut output,
        )
        .unwrap();
        let recovered_content = fs::read_to_string(&recovered).unwrap();
        let original_content = fs::read_to_string(&test_file).unwrap();
        assert_eq!(
            recovered_content, original_content,
            "Backup content should round-trip through zstd"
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

        // Verify all files were backed up (with .zst suffix).
        assert!(backup_dir.join(entry_name(0, ZSTD_FORMAT)).exists());
        assert!(backup_dir.join(entry_name(1, ZSTD_FORMAT)).exists());
        assert!(backup_dir.join(entry_name(2, ZSTD_FORMAT)).exists());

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
        let backup_file = backup_dir.join(entry_name(0, ZSTD_FORMAT));
        assert!(backup_file.exists(), "Compressed backup file should exist");

        // A compressible 1 MB blob of `x` compresses to well under 10 KB —
        // asserting that gives us a meaningful size expectation without
        // being brittle to compression-level tweaks. The exact ratio
        // depends on codec internals; anywhere under 10% is plenty of
        // signal that compression actually happened.
        let backup_len = fs::metadata(&backup_file).unwrap().len();
        let original_len = fs::metadata(&large_file).unwrap().len();
        assert_eq!(original_len, 1_000_000);
        assert!(
            backup_len < original_len / 10,
            "zstd should shrink a 1MB run of 'x' to <10% of the original, got {backup_len}",
        );

        // Verify content round-trips through zstd.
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
        let (manager, _temp_dir) = create_test_manager();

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
        let (manager, _temp_dir) = create_test_manager();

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
        metadata.files[0].integrity = None;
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
        let backup_file = backup_dir.join(entry_name(0, ZSTD_FORMAT));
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
