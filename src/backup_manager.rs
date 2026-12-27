use crate::batch_resources::{ClosedScratch, HashingReader};
use crate::metadata_limits::{MetadataLimit, check_bytes, read_open_file};
use crate::path_policy::{self, FileIdentity, reject_parent_traversal};
use crate::terminal_text::{visible, visible_lines, visible_path};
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
use std::sync::{Arc, LazyLock};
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

const ARCHIVE_METADATA_BYTES: u64 = 64 * 1024 * 1024;
const RESTORE_JOURNAL_BYTES: u64 = 64 * 1024;
const RESTORE_PARENT_RECORD: &str = ".restore-parents";
const RESTORE_PARENT_BYTES: u64 = 2 * 1024 * 1024;
const READY_RESTORE_BYTES: u64 = 64 * 1024 * 1024;
const MAX_METADATA_ENTRIES: usize = 32_768;
const ENTRY_LIMIT_MESSAGE: &str = "Metadata entry limit exceeded";

fn read_json_record_in<T: de::DeserializeOwned>(
    file: &fs::File,
    path: &Path,
    limit: u64,
    kind: &str,
) -> Result<T> {
    let bytes = read_open_file(file, path, limit)
        .with_context(|| format!("Cannot read {}", visible_path(path)))?;
    let json = std::str::from_utf8(&bytes)
        .with_context(|| format!("Invalid UTF-8 in {}", visible_path(path)))?;
    serde_json::from_str(json)
        .map_err(|error| {
            if error.to_string().starts_with(ENTRY_LIMIT_MESSAGE) {
                MetadataLimit(format!(
                    "{} exceeds its limit of {MAX_METADATA_ENTRIES} entries. Preserve the record for manual recovery.",
                    visible_path(path)
                ))
                .into()
            } else {
                anyhow::Error::from(error)
            }
        })
        .with_context(|| format!("Failed to parse {kind} at {}", visible_path(path)))
}

#[cfg(test)]
fn read_json_record<T: de::DeserializeOwned>(path: &Path, limit: u64, kind: &str) -> Result<T> {
    read_json_record_in(
        &crate::path_policy::open_regular_file(path)?,
        path,
        limit,
        kind,
    )
}

fn deserialize_metadata_entries<'de, D, T>(deserializer: D) -> Result<Vec<T>, D::Error>
where
    D: Deserializer<'de>,
    T: Deserialize<'de>,
{
    struct Entries<T>(std::marker::PhantomData<T>);
    struct RejectExtra;

    impl<'de> de::DeserializeSeed<'de> for RejectExtra {
        type Value = ();

        fn deserialize<D: Deserializer<'de>>(self, _: D) -> Result<(), D::Error> {
            Err(de::Error::custom(ENTRY_LIMIT_MESSAGE))
        }
    }

    impl<'de, T: Deserialize<'de>> de::Visitor<'de> for Entries<T> {
        type Value = Vec<T>;

        fn expecting(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            write!(
                formatter,
                "an array with at most {MAX_METADATA_ENTRIES} entries"
            )
        }

        fn visit_seq<A: de::SeqAccess<'de>>(self, mut seq: A) -> Result<Self::Value, A::Error> {
            let mut entries = Vec::new();
            while entries.len() < MAX_METADATA_ENTRIES {
                let Some(entry) = seq.next_element()? else {
                    return Ok(entries);
                };
                entries.push(entry);
            }
            seq.next_element_seed(RejectExtra)?;
            Ok(entries)
        }
    }

    deserializer.deserialize_seq(Entries(std::marker::PhantomData))
}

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

fn copy_and_hash<R: Read + ?Sized>(
    reader: &mut R,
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
            return Err(std::io::Error::other(format!(
                "Snapshot needs {} more bytes, {} bytes remain in its budget",
                data.len(),
                self.remaining
            )));
        }
        let written = self.inner.write(data)?;
        self.remaining -= written as u64;
        Ok(written)
    }

    fn flush(&mut self) -> std::io::Result<()> {
        self.inner.flush()
    }
}

struct HashingOutput<W> {
    inner: W,
    hash: blake3::Hasher,
}

impl<W: Write> Write for HashingOutput<W> {
    fn write(&mut self, data: &[u8]) -> std::io::Result<usize> {
        let written = self.inner.write(data)?;
        self.hash.update(&data[..written]);
        Ok(written)
    }

    fn flush(&mut self) -> std::io::Result<()> {
        self.inner.flush()
    }
}

pub(crate) enum BackupSource<'a> {
    File(BufReader<fs::File>),
    Scratch(&'a ClosedScratch),
}

impl BackupSource<'_> {
    fn copy_and_hash(self, writer: &mut impl Write, hash: &mut blake3::Hasher) -> Result<u64> {
        match self {
            Self::File(mut reader) => copy_and_hash(&mut reader, writer, hash),
            Self::Scratch(scratch) => {
                scratch.read_verified(|reader| copy_and_hash(reader, writer, hash))
            }
        }
    }
}

fn zstd_copy(
    source: BackupSource<'_>,
    dest: fs::File,
    binding: &[u8],
    remaining: u64,
) -> Result<PayloadIntegrity> {
    let mut encoder = zstd::stream::write::Encoder::new(
        LimitedOutput {
            inner: HashingOutput {
                inner: BufWriter::new(dest),
                hash: blake3::Hasher::new(),
            },
            remaining,
        },
        1,
    )?;
    let mut original = payload_hasher(binding);
    let original_size = source.copy_and_hash(&mut encoder, &mut original)?;
    let output = encoder.finish()?;
    let compressed_size = remaining - output.remaining;
    let compressed_blake3 = output.inner.hash.finalize().to_hex().to_string();
    let mut dest = output.inner.inner.into_inner()?;
    dest.flush()?;
    dest.sync_all()?;

    let integrity = PayloadIntegrity {
        codec: Codec::Zstd,
        original_size,
        compressed_size,
        original_blake3: original.finalize().to_hex().to_string(),
        compressed_blake3,
    };
    dest.rewind()?;
    validate_zstd(dest, &mut std::io::sink(), binding, &integrity)?;
    Ok(integrity)
}

fn validate_zstd(
    source: fs::File,
    out: &mut impl Write,
    binding: &[u8],
    integrity: &PayloadIntegrity,
) -> Result<()> {
    let mut reader = BufReader::new(HashingReader::new(source));
    let decoded = decode_zstd(&mut reader, out, binding, integrity);
    if decoded.is_err() {
        // Preserve the compressed checksum diagnostic even if the decoder
        // stopped before reaching the end of a corrupt or substituted frame.
        std::io::copy(&mut reader, &mut std::io::sink())?;
    }
    let compressed = reader.into_inner();
    ensure!(
        compressed.bytes == integrity.compressed_size
            && compressed.hash.finalize().to_hex().as_str() == integrity.compressed_blake3,
        "Zstd backup compressed size or checksum is invalid"
    );
    decoded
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

fn is_store_temp(name: &str, prefix: &str) -> bool {
    name.strip_prefix(prefix).is_some_and(|suffix| {
        suffix.len() == 6 && suffix.bytes().all(|byte| byte.is_ascii_alphanumeric())
    })
}

fn is_store_temp_name(name: &str, prefix: &str) -> bool {
    is_store_temp(name, prefix)
        || name.strip_prefix(prefix).is_some_and(|suffix| {
            suffix.len() == 32 && suffix.bytes().all(|byte| byte.is_ascii_hexdigit())
        })
}

pub(crate) fn apply_prepared(
    paths: &[PathBuf],
    rewrites: &mut HashMap<&PathBuf, crate::file_processor::streaming::PreparedRewrite>,
    id: Option<&str>,
) -> Result<()> {
    for (index, path) in paths.iter().enumerate() {
        let rewrite = rewrites
            .remove(path)
            .context("Missing prepared file rewrite")?;
        if let Err(error) = rewrite.apply(path) {
            let list = |paths: &[PathBuf]| {
                paths
                    .iter()
                    .map(|path| visible_path(path))
                    .collect::<Vec<_>>()
                    .join(", ")
            };
            let recovery = id.map_or_else(String::new, |id| {
                format!(" Backup ID: {id}. Restore with: sedx rollback {id}.")
            });
            return Err(error.context(format!(
                "Apply stopped at {}. Applied: [{}]. Remaining operands: [{}].{recovery}",
                visible_path(path),
                list(&paths[..index]),
                list(&paths[index + 1..])
            )));
        }
    }
    Ok(())
}

fn archive_size(directory: &fs::File, path: &Path) -> Result<u64> {
    let mut bytes = 0u64;
    for name in path_policy::directory_names(directory)? {
        let path = path.join(name);
        let metadata = path_policy::entry_metadata_in(directory, &path)?
            .context("Archive member disappeared")?;
        if metadata.is_file() && !path_policy::is_link(&metadata) {
            bytes = bytes.saturating_add(metadata.len());
        } else if let Some(child) = path_policy::directory_in(directory, &path)? {
            bytes = bytes.saturating_add(archive_size(&child, &path)?);
        }
    }
    Ok(bytes)
}

fn validate_backup_id(id: &str) -> Result<()> {
    ensure!(
        !id.is_empty()
            && id
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-' || byte == b'_'),
        "Invalid backup ID: {}",
        visible(id)
    );
    Ok(())
}

fn restore_directory(path: &Path, store: &Path) -> Result<fs::File> {
    reject_parent_traversal(path)?;
    ensure!(
        path.is_absolute() && matches!(path.components().next_back(), Some(Component::Normal(_))),
        "Expected an absolute restore destination: {}",
        visible_path(path)
    );
    let directory = path_policy::open_output_parent(path)?;
    let resolved = path_policy::verified_output_location(&directory, path)?;
    ensure!(
        !resolved.starts_with(store),
        "Restore destination is inside the backup store: {}",
        visible_path(path)
    );
    Ok(directory)
}

fn validate_destination(path: &Path, store: &Path) -> Result<Option<fs::Metadata>> {
    let directory = restore_directory(path, store)?;
    path_policy::inspect_output_in(&directory, path)?
        .map(|file| file.metadata().map_err(Into::into))
        .transpose()
}

struct LockedStore {
    _lock: fs::File,
    directory: fs::File,
}

struct RestoreArchive {
    directory: fs::File,
    entries: Vec<RestoreEntry>,
}

struct RestoreEntry {
    destination: PathBuf,
    destination_parent: FileIdentity,
    source: PathBuf,
    source_parent: Arc<fs::File>,
    source_identity: FileIdentity,
    compressed: bool,
    binding: Option<Vec<u8>>,
    integrity: Option<PayloadIntegrity>,
}

#[derive(Serialize, Deserialize)]
struct RestoreJournal {
    id: String,
    token: Uuid,
    #[serde(default)]
    bound_parents: bool,
    #[serde(skip)]
    parents: Option<Vec<FileIdentity>>,
}

#[derive(Serialize, Deserialize)]
struct RestoreParents {
    token: Uuid,
    #[serde(deserialize_with = "deserialize_metadata_entries")]
    directories: Vec<FileIdentity>,
}

impl RestoreJournal {
    fn verify_parent(&self, index: usize, directory: &fs::File, destination: &Path) -> Result<()> {
        if let Some(parents) = &self.parents {
            ensure!(
                parents.get(index) == Some(&FileIdentity::of(directory)?),
                "Restore parent changed: {}. Backup {} retained.",
                visible_path(destination),
                self.id
            );
        }
        Ok(())
    }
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
            identity,
        }
    }

    fn digest(file: &fs::File) -> Result<String> {
        let mut hasher = blake3::Hasher::new();
        copy_and_hash(&mut BufReader::new(file), &mut std::io::sink(), &mut hasher)?;
        Ok(hasher.finalize().to_hex().to_string())
    }

    fn read_open_file(file: &fs::File) -> Result<Self> {
        let digest = Self::digest(file)?;
        Ok(Self::from_metadata(&file.metadata()?, Some(digest)))
    }

    fn inode_key(&self) -> Option<(u64, u64)> {
        #[cfg(unix)]
        return self.identity.as_ref().map(|id| (id.device, id.inode));
        #[cfg(not(unix))]
        None
    }

    fn matches(&self, expected: &Self, _renamed: bool, _unlinks: u64) -> bool {
        if self.permissions != expected.permissions
            || self.blake3.is_none()
            || self.blake3 != expected.blake3
        {
            return false;
        }
        #[cfg(unix)]
        if let (Some(actual), Some(expected)) = (&self.identity, &expected.identity) {
            let links_match = match expected.links {
                Some(links) => links.checked_sub(_unlinks) == actual.links,
                None => _unlinks == 0,
            };
            // Rename and unlink can update ctime. For an original inode, only
            // account for unlinks proven by journaled replacements.
            return actual.device == expected.device
                && actual.inode == expected.inode
                && actual.size == expected.size
                && actual.modified == expected.modified
                && links_match
                && (_renamed || _unlinks != 0 || actual.changed == expected.changed);
        }
        // Older journals recorded only the content hash and permissions.
        true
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

#[derive(Serialize, Deserialize)]
struct RestoreTarget {
    destination: PathBuf,
    before: Option<RestoreFileState>,
    after: RestoreFileState,
}

#[derive(Serialize, Deserialize)]
struct ReadyRestore {
    token: Uuid,
    #[serde(deserialize_with = "deserialize_metadata_entries")]
    targets: Vec<RestoreTarget>,
}

impl RestoreEntry {
    fn staged_path(&self, token: Uuid, index: usize) -> PathBuf {
        self.destination
            .with_file_name(format!(".sedx-restore-{token}-{index}"))
    }

    #[cfg(windows)]
    fn displaced_path(&self, token: Uuid, index: usize) -> PathBuf {
        path_policy::displaced_restore_path(&self.staged_path(token, index), &self.destination)
    }

    fn destination_state(
        &self,
        directory: &fs::File,
        pending: bool,
    ) -> Result<Option<RestoreFileState>> {
        path_policy::read_restore_file_in(directory, &self.destination, pending)?
            .map(|file| RestoreFileState::read_open_file(&file))
            .transpose()
    }

    fn decode(&self, mut out: impl Write) -> Result<()> {
        let source =
            path_policy::read_restore_file_in(&self.source_parent, &self.source, false)?
                .with_context(|| format!("Backup file missing: {}", visible_path(&self.source)))?;
        ensure!(
            FileIdentity::of(&source)? == self.source_identity,
            "Backup payload changed: {}",
            visible_path(&self.source)
        );
        if let Some(integrity) = &self.integrity {
            validate_zstd(
                source,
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

    fn stage(
        &self,
        path: &Path,
        store: &Path,
        journal: &RestoreJournal,
        index: usize,
    ) -> Result<(RestoreTarget, FileIdentity)> {
        let directory = restore_directory(&self.destination, store)?;
        journal.verify_parent(index, &directory, &self.destination)?;
        let destination = path_policy::read_restore_file_in(&directory, &self.destination, true)?;
        let before = destination
            .as_ref()
            .map(RestoreFileState::read_open_file)
            .transpose()?;
        let mut file = path_policy::create_restore_file_in(&directory, path)?;
        let identity = FileIdentity::of(&file)?;
        let result = (|| {
            self.decode(&mut file)?;
            file.rewind()?;
            let digest = RestoreFileState::digest(&file)?;
            if let Some(destination) = destination {
                file.set_permissions(destination.metadata()?.permissions())?;
            }
            file.sync_all()?;
            path_policy::sync_open_directory(&directory)?;
            Ok((
                RestoreTarget {
                    destination: self.destination.clone(),
                    before,
                    after: RestoreFileState::from_metadata(&file.metadata()?, Some(digest)),
                },
                identity,
            ))
        })();
        if result.is_err() {
            path_policy::clean_owned_stage(&directory, path, identity)?;
        }
        result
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
    #[serde(deserialize_with = "deserialize_metadata_entries")]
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

pub(crate) struct StoreInventory {
    snapshots: Vec<(BackupMetadata, u64)>,
    reserved_slots: usize,
    reserved_bytes: u64,
    limit_error: Option<anyhow::Error>,
}

type BackupList = (Vec<(BackupMetadata, FileIdentity)>, Option<anyhow::Error>);

fn warn_cleanup(error: &anyhow::Error) {
    eprintln!(
        "Backup cleanup failed after publishing the snapshot: {}",
        visible_lines(&format!("{error:#}"))
    );
}

fn reject_incomplete(error: Option<anyhow::Error>) -> Result<()> {
    match error {
        Some(error) => Err(error).context("Backup inventory is incomplete"),
        None => Ok(()),
    }
}

fn inventory_summary(
    snapshots: Vec<(BackupMetadata, u64)>,
    reserved_slots: usize,
    reserved_bytes: u64,
) -> (Vec<BackupMetadata>, usize, u64) {
    let count = snapshots.len() + reserved_slots;
    let bytes = snapshots.iter().fold(reserved_bytes, |total, (_, size)| {
        total.saturating_add(*size)
    });
    (
        snapshots
            .into_iter()
            .map(|(metadata, _)| metadata)
            .collect(),
        count,
        bytes,
    )
}

impl StoreInventory {
    fn insert_published(&mut self, metadata: BackupMetadata, bytes: u64) {
        let index = self
            .snapshots
            .partition_point(|(existing, _)| snapshot_order(existing, &metadata).is_lt());
        self.snapshots.insert(index, (metadata, bytes));
    }

    #[allow(dead_code, reason = "used by the CLI")]
    pub(crate) fn summarize(self) -> (Vec<BackupMetadata>, usize, u64, Option<anyhow::Error>) {
        let (metadata, count, bytes) =
            inventory_summary(self.snapshots, self.reserved_slots, self.reserved_bytes);
        (metadata, count, bytes, self.limit_error)
    }
}

fn snapshot_order(a: &BackupMetadata, b: &BackupMetadata) -> std::cmp::Ordering {
    a.timestamp.cmp(&b.timestamp).then_with(|| a.id.cmp(&b.id))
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
        let manager = Self::configured(None)?;
        manager.ensure_store()?;
        Ok(manager)
    }

    /// Create a BackupManager with a custom backup directory
    #[allow(dead_code)] // Public library entry point.
    pub fn with_directory(dir: String) -> Result<Self> {
        let manager = Self::with_path(&dir, crate::config::BackupConfig::default())?;
        manager.ensure_store()?;
        Ok(manager)
    }

    pub fn configured(directory: Option<String>) -> Result<Self> {
        Self::configured_at(directory, &sedx_home()?)
    }

    pub fn configured_at(directory: Option<String>, state_dir: &Path) -> Result<Self> {
        let config = crate::config::read_config_at(state_dir)?.unwrap_or_default();
        crate::config::validate_config(&config)?;
        let policy = config.backup;
        if let Some(directory) = directory.or_else(|| policy.backup_dir.clone()) {
            Self::with_path(&directory, policy)
        } else {
            Ok(Self::from_configured_path(
                absolute(state_dir)?.join(".sedx/backups"),
                policy,
            ))
        }
    }

    fn with_path(dir: &str, policy: crate::config::BackupConfig) -> Result<Self> {
        let path = absolute(dir)?;
        ensure!(path.file_name().is_some(), "Missing backup directory name");
        Ok(Self::from_configured_path(path, policy))
    }

    fn from_configured_path(
        legacy_backups_dir: PathBuf,
        policy: crate::config::BackupConfig,
    ) -> Self {
        let backups_dir = crate::path_policy::resolve_system_directory_alias(&legacy_backups_dir);

        Self {
            backups_dir,
            legacy_backups_dir,
            policy,
        }
    }

    pub(crate) fn verify_store_trust(&self) -> Result<bool> {
        self.open_trusted_store()
            .map(|directory| directory.is_some())
    }

    fn open_trusted_store(&self) -> Result<Option<fs::File>> {
        #[cfg(unix)]
        {
            let directory = path_policy::trusted_store_directory(&self.backups_dir, false)?;
            if let Some(directory) = &directory {
                path_policy::validate_store_contents(directory, &self.backups_dir)?;
            }
            Ok(directory)
        }
        #[cfg(not(unix))]
        anyhow::bail!(
            "Cannot verify ownership and write access for backup store {} on this platform. Use a platform with store trust checks to manage verified backups.",
            self.backups_dir.display()
        )
    }

    /// Get the backup directory path
    pub fn backups_dir(&self) -> &Path {
        &self.backups_dir
    }

    #[allow(dead_code)] // Public library entry point.
    pub fn create_backup(&mut self, expression: &str, files: &[PathBuf]) -> Result<String> {
        self.ensure_store()?;
        let lock = self.lock()?;
        let mut sources = HashMap::new();
        let mut order = Vec::new();
        for path in files {
            if let Some((original, binding, _)) = path_policy::resolve_operand(path, false)? {
                if let Some(previous) = sources.insert(original.clone(), binding) {
                    ensure!(
                        previous == binding,
                        "Backup source changed: {}",
                        visible_path(&original)
                    );
                } else {
                    order.push(original);
                }
            }
        }
        let (id, inventory) = self.publish_snapshot(
            &lock,
            expression,
            &order,
            |path| {
                path_policy::open_bound_input(path, sources.get(path).copied())
                    .map(|file| BackupSource::File(BufReader::new(file)))
            },
            |archive, path, id| {
                let metadata = Self::read_archive_metadata_in(archive, path, id)?;
                for file in metadata.files {
                    let integrity = file.integrity.context("Missing zstd integrity metadata")?;
                    let key = binding(id, &file.backup_path, &file.original_path)?;
                    let mut hash = payload_hasher(&key);
                    let mut source = BufReader::new(path_policy::open_bound_input(
                        &file.original_path,
                        sources.get(&file.original_path).copied(),
                    )?);
                    let size = copy_and_hash(&mut source, &mut std::io::sink(), &mut hash)?;
                    ensure!(
                        size == integrity.original_size
                            && hash.finalize().to_hex().as_str() == integrity.original_blake3,
                        "{} changed during backup. Run sedx again.",
                        visible_path(&file.original_path)
                    );
                }
                Ok(())
            },
        )?;
        match self.prune_inventory(&lock.directory, inventory, Timestamp::now()) {
            Err(error) if error.is::<MetadataLimit>() => warn_cleanup(&error),
            result => {
                result?;
            }
        }
        Ok(id)
    }

    /// Keep the storage lock through the last rewrite and retention pass.
    pub fn edit_with_backup(
        &self,
        expression: &str,
        paths: &[PathBuf],
        rewrites: &mut HashMap<&PathBuf, crate::file_processor::streaming::PreparedRewrite>,
    ) -> Result<String> {
        self.ensure_store()?;
        let lock = self.lock()?;
        let (id, inventory) = self.publish_snapshot(
            &lock,
            expression,
            paths,
            |path| {
                let rewrite = rewrites
                    .get(path)
                    .context("Missing prepared file rewrite")?;
                Ok(rewrite.backup_source())
            },
            |_, _, _| {
                let mut space = crate::batch_resources::ApplySpace::default();
                for path in paths {
                    rewrites
                        .get(path)
                        .context("Missing prepared file rewrite")?
                        .verify_batch_target(path, &mut space)?;
                }
                Ok(())
            },
        )?;
        apply_prepared(paths, rewrites, Some(&id))?;
        if let Err(error) = self.prune_inventory(&lock.directory, inventory, Timestamp::now()) {
            warn_cleanup(&error);
        }
        Ok(id)
    }

    fn publish_snapshot<'a, 'b>(
        &self,
        lock: &LockedStore,
        expression: &str,
        sources: impl IntoIterator<Item = &'a PathBuf>,
        open_source: impl Fn(&PathBuf) -> Result<BackupSource<'b>>,
        verify_sources: impl FnOnce(&fs::File, &Path, &str) -> Result<()>,
    ) -> Result<(String, StoreInventory)> {
        let directory = &lock.directory;
        let store = &self.backups_dir;
        let mut originals = Vec::new();
        let mut seen = HashSet::new();
        for path in sources {
            let (original, _, _) = path_policy::resolve_operand(path, false)?
                .with_context(|| format!("Source file disappeared: {}", visible_path(path)))?;
            if seen.insert(original.clone()) {
                ensure!(
                    originals.len() < MAX_METADATA_ENTRIES,
                    "A backup supports at most {MAX_METADATA_ENTRIES} files. Split the batch."
                );
                validate_destination(&original, store)?.with_context(|| {
                    format!("Source file disappeared: {}", visible_path(&original))
                })?;
                originals.push((original, path));
            }
        }

        // A ready journal stores each destination once plus two fixed-width file states.
        let mut ready_budget = LimitedOutput {
            inner: std::io::sink(),
            remaining: READY_RESTORE_BYTES - 1024 * (originals.len() as u64 + 1),
        };
        for (original, _) in &originals {
            serde_json::to_writer(&mut ready_budget, original)
                .context("Destination paths exceed the restore journal budget. Split the batch.")?;
        }

        let id = format!(
            "{}-{}",
            Timestamp::now().strftime("%Y%m%d-%H%M%S%3f"),
            Uuid::new_v4().to_string().split_at(8).0
        );
        let backup_dir = store.join(&id);
        let staging = store.join(format!(".backup-{}", Uuid::new_v4().simple()));
        let archive = path_policy::create_private_directory_in(directory, &staging)
            .context("Failed to create backup staging directory")?;
        let identity = FileIdentity::of(&archive)?;
        let retry = "Check available space or raise [backup].max_size_gb / keep_operations. To skip the backup explicitly, retry with --no-backup --force.";
        let outcome = (|| {
            let metadata = Self::write_archive(
                &id,
                expression,
                &archive,
                &staging,
                originals,
                open_source,
                self.policy.max_bytes(),
            )
            .context(retry)?;
            let bytes = archive_size(&archive, &staging)?;
            let mut inventory = self.inventory_in(directory)?;
            let StoreInventory {
                snapshots,
                reserved_slots,
                reserved_bytes,
                limit_error,
            } = &mut inventory;
            if let Some(error) = limit_error.take() {
                let total_bytes = snapshots.iter().fold(*reserved_bytes, |total, (_, bytes)| {
                    total.saturating_add(*bytes)
                });
                if total_bytes.saturating_add(bytes) > self.policy.max_bytes()
                    || snapshots.len().saturating_add(*reserved_slots)
                        >= self.policy.keep_operations
                {
                    return Err(error).context(
                        "The snapshot cannot fit without pruning the incomplete backup inventory",
                    );
                }
                *limit_error = Some(error);
            }
            ensure!(
                bytes.saturating_add(*reserved_bytes) <= self.policy.max_bytes()
                    && *reserved_slots < self.policy.keep_operations,
                "Snapshot needs {bytes} bytes and one operation slot. Unreadable or unsupported snapshots reserve {reserved_bytes} bytes and {reserved_slots} slots. The configured limits cannot fit the operation. {retry}"
            );
            verify_sources(&archive, &staging, &id)?;
            path_policy::sync_open_directory(&archive)?;
            path_policy::retire_directory_in(directory, &archive, &staging, &backup_dir)
                .with_context(|| {
                    format!("Failed to publish backup: {}", visible_path(&backup_dir))
                })?;
            path_policy::sync_open_directory(directory)?;
            // The staging directory was excluded from the scan. Count it only
            // after publication, while the same store lock still protects it.
            inventory.insert_published(metadata, bytes);
            Ok(inventory)
        })();
        drop(archive);
        if outcome.is_err() && path_policy::directory_in(directory, &staging)?.is_some() {
            path_policy::remove_directory_tree_in(directory, &staging, Some(identity))?;
        }
        Ok((id, outcome?))
    }

    fn write_archive<'a, 'b>(
        id: &str,
        expression: &str,
        directory: &fs::File,
        backup_dir: &Path,
        original_paths: Vec<(PathBuf, &'a PathBuf)>,
        open_source: impl Fn(&PathBuf) -> Result<BackupSource<'b>>,
        mut remaining: u64,
    ) -> Result<BackupMetadata> {
        let payloads =
            path_policy::create_private_directory_in(directory, &backup_dir.join(PAYLOADS_DIR))?;
        let mut files = Vec::with_capacity(original_paths.len());
        for (index, (original_path, source_path)) in original_paths.into_iter().enumerate() {
            let source = open_source(source_path).with_context(|| {
                format!(
                    "Cannot open backup source: {}",
                    visible_path(&original_path)
                )
            })?;
            let backup_path = entry_name(index, ZSTD_FORMAT);
            let dest =
                path_policy::create_restore_file_in(&payloads, &backup_dir.join(&backup_path))?;
            let integrity = zstd_copy(
                source,
                dest,
                &binding(id, &backup_path, &original_path)?,
                remaining.min(path_policy::directory_available_space(directory)?),
            )
            .with_context(|| format!("Failed to backup file: {}", visible_path(&original_path)))?;

            remaining = remaining
                .checked_sub(integrity.compressed_size)
                .context("Snapshot exceeds available space or the configured byte limit")?;
            files.push(FileBackup {
                original_path,
                backup_path,
                integrity: Some(integrity),
            });
        }

        path_policy::sync_open_directory(&payloads)?;
        let metadata = BackupMetadata {
            id: id.into(),
            format_version: ZSTD_FORMAT,
            timestamp: Timestamp::now(),
            expression: expression.into(),
            files,
        };
        let disk_limit = path_policy::directory_available_space(directory)?;
        let metadata_path = backup_dir.join("operation.json");
        let mut file = path_policy::create_restore_file_in(directory, &metadata_path)?;
        {
            let mut output = LimitedOutput {
                inner: BufWriter::new(&mut file),
                remaining: remaining.min(disk_limit).min(ARCHIVE_METADATA_BYTES),
            };
            serde_json::to_writer_pretty(&mut output, &metadata).with_context(|| {
                format!(
                    "Failed to serialize metadata for {} within its {ARCHIVE_METADATA_BYTES}-byte limit and available storage budget. Reduce the script size or split the batch.",
                    visible_path(&metadata_path)
                )
            })?;
            output.flush().context("Failed to serialize metadata")?;
        }
        file.sync_all()?;
        Ok(metadata)
    }

    fn ensure_store(&self) -> Result<()> {
        if !self.verify_store_trust()? {
            #[cfg(unix)]
            crate::path_policy::trusted_store_path(&self.backups_dir, true)?;
        }
        Ok(())
    }

    fn acquire_lock(&self) -> Result<LockedStore> {
        let directory = self.open_trusted_store()?.context("No backups found")?;
        self.acquire_lock_on(directory)
    }

    fn acquire_lock_on(&self, directory: fs::File) -> Result<LockedStore> {
        let path = self.backups_dir.join(".lock");
        let lock = path_policy::open_private_lock_in(&directory, &path)?;
        FileExt::lock_exclusive(&lock).context("Failed to lock the backup store")?;
        let current = self
            .open_trusted_store()?
            .context("Backup store disappeared while locking")?;
        let current_lock = path_policy::inspect_output_in(&current, &path)?
            .context("Backup store lock disappeared while waiting")?;
        ensure!(
            FileIdentity::of(&directory)? == FileIdentity::of(&current)?
                && FileIdentity::of(&lock)? == FileIdentity::of(&current_lock)?,
            "Backup store lock changed while waiting: {}",
            path.display()
        );
        Ok(LockedStore {
            _lock: lock,
            directory,
        })
    }

    fn lock(&self) -> Result<LockedStore> {
        let lock = self.acquire_lock()?;
        self.check_old_restore_record(&lock.directory)?;
        self.recover_restore(&lock.directory, None)?;
        self.clean_abandoned_store_files(&lock.directory)?;
        Ok(lock)
    }

    fn check_old_restore_record(&self, store: &fs::File) -> Result<()> {
        #[cfg(unix)]
        ensure!(
            path_policy::inspect_output_in(store, &self.backups_dir.join(RESTORE_READ_RECORD))?
                .is_none(),
            "Backup store contains an interrupted permission change from an older SedX build. Manual recovery required: {}",
            visible_path(&self.backups_dir.join(RESTORE_READ_RECORD))
        );
        #[cfg(windows)]
        let _ = store;
        Ok(())
    }

    fn clean_abandoned_store_files(&self, store: &fs::File) -> Result<()> {
        for entry in path_policy::directory_names(store)? {
            let Some(name) = entry.to_str() else { continue };
            let path = self.backups_dir.join(name);
            if is_store_temp_name(name, ".backup-") || matches!(name, ".restored" | ".pruned") {
                if let Some(metadata) = path_policy::entry_metadata_in(store, &path)? {
                    ensure!(
                        !path_policy::is_link(&metadata),
                        "Unsafe directory: {}",
                        visible_path(&path)
                    );
                    if metadata.is_dir() {
                        path_policy::remove_directory_tree_in(store, &path, None)?;
                    } else {
                        ensure!(
                            !matches!(name, ".restored" | ".pruned"),
                            "Expected a directory: {}",
                            visible_path(&path)
                        );
                    }
                }
            } else if is_store_temp_name(name, RESTORE_JOURNAL_TEMP_PREFIX)
                && path_policy::entry_metadata_in(store, &path)?
                    .is_some_and(|metadata| metadata.is_file() && !path_policy::is_link(&metadata))
            {
                path_policy::clean_restore_stage(store, &path)?;
            }
        }
        Ok(())
    }

    fn recover_restore(&self, store: &fs::File, legacy_id: Option<&str>) -> Result<Option<String>> {
        let path = self.backups_dir.join(".restore");
        let ready_path = self.backups_dir.join(".restore-ready");
        let parents_path = self.backups_dir.join(RESTORE_PARENT_RECORD);
        let ready_file = path_policy::read_restore_file_in(store, &ready_path, false)?;
        let Some(file) = path_policy::read_restore_file_in(store, &path, false)? else {
            ensure!(
                ready_file.is_none(),
                "Rollback journal has no matching {}. Preserve the journal and recover it manually.",
                visible_path(&path)
            );
            path_policy::clean_restore_stage(store, &parents_path)?;
            return Ok(None);
        };
        let recover_hint =
            "Cannot verify interrupted rollback state; current files and snapshot retained";
        let mut journal: RestoreJournal =
            read_json_record_in(&file, &path, RESTORE_JOURNAL_BYTES, "restore journal")
                .context(recover_hint)?;
        validate_backup_id(&journal.id)?;
        let ready = ready_file
            .map(|file| -> Result<ReadyRestore> {
                let ready: ReadyRestore = read_json_record_in(
                    &file,
                    &ready_path,
                    READY_RESTORE_BYTES,
                    "ready restore journal",
                )
                .context(recover_hint)?;
                ensure!(
                    ready.token == journal.token,
                    "Rollback journal token mismatch"
                );
                Ok(ready)
            })
            .transpose()?;
        let consumed = self.backups_dir.join(".restored");
        if let Some(retired) = path_policy::directory_in(store, &consumed)? {
            let identity = FileIdentity::of(&retired)?;
            drop(retired);
            ensure!(
                path_policy::entry_metadata_in(store, &self.backups_dir.join(&journal.id))?
                    .is_none(),
                "Conflicting rollback journal and backup directory"
            );
            self.finish_restore(store, identity)?;
            return Ok(Some(journal.id));
        }

        let archive = self.restore_entries(
            store,
            &journal.id,
            legacy_id == Some(journal.id.as_str()),
            None,
        )?;
        if journal.bound_parents {
            let file = path_policy::read_restore_file_in(store, &parents_path, false)?
                .context("Rollback journal has no matching parent directory record")?;
            let parents: RestoreParents = read_json_record_in(
                &file,
                &parents_path,
                RESTORE_PARENT_BYTES,
                "restore parent directory record",
            )
            .context(recover_hint)?;
            ensure!(
                parents.token == journal.token
                    && parents.directories.len() == archive.entries.len(),
                "Invalid rollback parent directory record"
            );
            journal.parents = Some(parents.directories);
        }
        if let Some(ready) = ready {
            self.apply_restore(store, &journal, archive, &ready, true)?;
            Ok(Some(journal.id))
        } else {
            self.clean_restore_stages(&journal, &archive.entries)?;
            self.clear_restore_journal(store)?;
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
            let directory = restore_directory(&path, &self.backups_dir)?;
            journal.verify_parent(index, &directory, &entry.destination)?;
            path_policy::clean_restore_stage(&directory, &path)?;
        }
        Ok(())
    }

    fn clear_restore_journal(&self, store: &fs::File) -> Result<()> {
        path_policy::clean_restore_stage(store, &self.backups_dir.join(".restore-ready"))?;
        path_policy::clean_restore_stage(store, &self.backups_dir.join(".restore"))?;
        path_policy::sync_open_directory(store)?;
        path_policy::clean_restore_stage(store, &self.backups_dir.join(RESTORE_PARENT_RECORD))?;
        path_policy::sync_open_directory(store)
    }

    fn finish_restore(&self, store: &fs::File, identity: FileIdentity) -> Result<()> {
        self.clear_restore_journal(store)?;
        path_policy::remove_directory_tree_in(
            store,
            &self.backups_dir.join(".restored"),
            Some(identity),
        )
    }

    #[allow(dead_code)] // Public library entry point.
    pub fn restore_backup(&self, id: &str) -> Result<()> {
        self.restore_selected(id, false)
    }

    /// Restore the exact ID, optionally accepting an archive without a destination binding.
    pub fn restore_selected(&self, id: &str, allow_legacy: bool) -> Result<()> {
        validate_backup_id(id)?;
        self.restore(Some(id), allow_legacy)?;
        Ok(())
    }

    pub fn restore_latest(&self) -> Result<String> {
        self.restore(None, false)
    }

    fn restore(&self, requested_id: Option<&str>, allow_legacy: bool) -> Result<String> {
        let legacy_id = requested_id.filter(|_| allow_legacy);
        let preflight_store = self.open_trusted_store()?.context("No backups found")?;
        let lock_path = self.backups_dir.join(".lock");
        // An imported store might never have had a lock. Check the archive
        // before creating one, and repeat selection under the lock below.
        if path_policy::entry_metadata_in(&preflight_store, &lock_path)?.is_none()
            && path_policy::entry_metadata_in(&preflight_store, &self.backups_dir.join(".restore"))?
                .is_none()
        {
            self.select_restore(&preflight_store, requested_id, allow_legacy)?;
        }

        let lock = self.acquire_lock_on(preflight_store)?;
        let store = &lock.directory;
        self.check_old_restore_record(store)?;
        if let Some(id) = self.recover_restore(store, legacy_id)?
            && requested_id.is_none_or(|requested| requested == id)
        {
            self.clean_abandoned_store_files(store)?;
            return Ok(id);
        }

        let (id, archive) = self.select_restore(store, requested_id, allow_legacy)?;
        self.clean_abandoned_store_files(store)?;
        self.restore_inner(store, &id, archive)?;
        Ok(id)
    }

    fn select_restore(
        &self,
        directory: &fs::File,
        id: Option<&str>,
        allow_legacy: bool,
    ) -> Result<(String, RestoreArchive)> {
        let (id, expected) = match id {
            Some(id) => (id.to_owned(), None),
            None => {
                let (metadata, identity) = self
                    .read_backup_list_in(directory, true)?
                    .0
                    .pop()
                    .context("No backups found")?;
                (metadata.id, Some(identity))
            }
        };
        let archive = self.restore_entries(directory, &id, allow_legacy, expected)?;
        Ok((id, archive))
    }

    fn restore_entries(
        &self,
        directory: &fs::File,
        id: &str,
        allow_legacy: bool,
        expected: Option<FileIdentity>,
    ) -> Result<RestoreArchive> {
        let store = &self.backups_dir;
        let backup_dir = store.join(id);
        let archive = path_policy::directory_in(directory, &backup_dir)
            .with_context(|| format!("Backup not found or unsafe: {}", visible(id)))?
            .with_context(|| format!("Backup not found or unsafe: {}", visible(id)))?;
        if let Some(expected) = expected {
            ensure!(
                FileIdentity::of(&archive)? == expected,
                "Latest backup directory changed during selection: {}",
                visible(id)
            );
        }
        let metadata = Self::read_archive_metadata_in(&archive, &backup_dir, id)?;
        ensure!(
            metadata.format_version <= ZSTD_FORMAT,
            "Unsupported backup format: {}",
            metadata.format_version
        );
        ensure!(
            metadata.format_version >= BOUND_FORMAT || allow_legacy,
            "Legacy backup {id} has no destination binding. Review its provenance and destinations with sedx backup show {id}, then use sedx rollback {id} --allow-legacy with the full ID."
        );
        let entries = self.validate_restore_entries(&archive, &backup_dir, store, metadata)?;
        Ok(RestoreArchive {
            directory: archive,
            entries,
        })
    }

    fn write_restore_record(
        &self,
        store: &fs::File,
        name: &str,
        limit: u64,
        record: &impl Serialize,
    ) -> Result<()> {
        let token = Uuid::new_v4().simple().to_string();
        let temporary = self
            .backups_dir
            .join(format!("{RESTORE_JOURNAL_TEMP_PREFIX}{token}"));
        let target = self.backups_dir.join(name);
        let mut file = path_policy::create_restore_file_in(store, &temporary)?;
        let identity = FileIdentity::of(&file)?;
        let mut publish = || -> Result<()> {
            {
                let mut output = LimitedOutput {
                    inner: BufWriter::new(&mut file),
                    remaining: limit,
                };
                serde_json::to_writer(&mut output, record).with_context(|| {
                    format!(
                        "Cannot write rollback journal {} within its {limit}-byte limit",
                        visible_path(&target)
                    )
                })?;
                output.flush().with_context(|| {
                    format!("Cannot flush rollback journal {}", visible_path(&target))
                })?;
            }
            file.sync_all()?;
            let stage = path_policy::open_restore_stage(store, &temporary)?
                .context("Restore journal stage disappeared before publication")?;
            ensure!(
                FileIdentity::of(&file)? == FileIdentity::of(&stage)?,
                "Restore journal stage changed"
            );
            path_policy::publish_restore_file(store, &stage, &temporary, &target, false)?;
            path_policy::sync_open_directory(store)
        };
        let outcome = publish();
        if outcome.is_err() {
            path_policy::clean_owned_stage(store, &temporary, identity)?;
        }
        outcome
    }

    fn restore_inner(&self, store: &fs::File, id: &str, archive: RestoreArchive) -> Result<()> {
        let entries = &archive.entries;
        let parents = RestoreParents {
            token: Uuid::new_v4(),
            directories: entries
                .iter()
                .map(|entry| entry.destination_parent)
                .collect(),
        };
        self.write_restore_record(store, RESTORE_PARENT_RECORD, RESTORE_PARENT_BYTES, &parents)?;
        let journal = RestoreJournal {
            id: id.into(),
            token: parents.token,
            bound_parents: true,
            parents: Some(parents.directories),
        };
        if let Err(error) =
            self.write_restore_record(store, ".restore", RESTORE_JOURNAL_BYTES, &journal)
        {
            if path_policy::inspect_output_in(store, &self.backups_dir.join(".restore"))?.is_none()
            {
                path_policy::clean_restore_stage(
                    store,
                    &self.backups_dir.join(RESTORE_PARENT_RECORD),
                )?;
            }
            return Err(error);
        }
        let mut staged = Vec::with_capacity(entries.len());
        for (index, entry) in entries.iter().enumerate() {
            match entry.stage(
                &entry.staged_path(journal.token, index),
                &self.backups_dir,
                &journal,
                index,
            ) {
                Ok(target) => staged.push(target),
                Err(error) => {
                    for (index, (_, identity)) in staged.iter().enumerate() {
                        let entry = &entries[index];
                        let directory = restore_directory(&entry.destination, &self.backups_dir)?;
                        journal.verify_parent(index, &directory, &entry.destination)?;
                        path_policy::clean_owned_stage(
                            &directory,
                            &entry.staged_path(journal.token, index),
                            *identity,
                        )?;
                    }
                    self.clear_restore_journal(store)?;
                    return Err(error).with_context(|| {
                        format!(
                            "Failed to prepare restore of {}",
                            visible_path(&entry.destination)
                        )
                    });
                }
            }
        }
        let (targets, stage_identities): (Vec<_>, Vec<_>) = staged.into_iter().unzip();
        let ready = ReadyRestore {
            token: journal.token,
            targets,
        };
        if let Err(error) =
            self.write_restore_record(store, ".restore-ready", READY_RESTORE_BYTES, &ready)
        {
            // Keep a published journal if only the directory sync failed.
            if path_policy::inspect_output_in(store, &self.backups_dir.join(".restore-ready"))?
                .is_none()
            {
                for (index, (entry, identity)) in entries.iter().zip(stage_identities).enumerate() {
                    let directory = restore_directory(&entry.destination, &self.backups_dir)?;
                    journal.verify_parent(index, &directory, &entry.destination)?;
                    path_policy::clean_owned_stage(
                        &directory,
                        &entry.staged_path(journal.token, index),
                        identity,
                    )?;
                }
                self.clear_restore_journal(store)?;
            }
            return Err(error);
        }
        self.apply_restore(store, &journal, archive, &ready, false)
    }

    fn apply_restore(
        &self,
        store_directory: &fs::File,
        journal: &RestoreJournal,
        archive: RestoreArchive,
        ready: &ReadyRestore,
        recovering: bool,
    ) -> Result<()> {
        let entries = &archive.entries;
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
            let directory = restore_directory(destination, store)?;
            journal.verify_parent(index, &directory, destination)?;
            let stage = if let Some(file) = path_policy::open_restore_stage(&directory, &stage)? {
                let actual = RestoreFileState::read_open_file(&file)?;
                if actual.matches(&target.after, false, 0) {
                    Some(stage)
                } else {
                    let before_unlinks = target
                        .before
                        .as_ref()
                        .and_then(RestoreFileState::inode_key)
                        .and_then(|key| unlinks.get(&key).copied())
                        .unwrap_or(0);
                    let exchanged = recovering
                        && target
                            .before
                            .as_ref()
                            .is_some_and(|before| actual.matches(before, true, before_unlinks));
                    ensure!(
                        exchanged,
                        "Prepared restore file changed: {}",
                        visible_path(&stage)
                    );
                    ensure!(
                        restore_state_matches(
                            entry.destination_state(&directory, false)?.as_ref(),
                            Some(&target.after),
                            true,
                            0,
                        ),
                        "Rollback conflict: destination changed: {}. Backup {} retained.",
                        visible_path(destination),
                        journal.id
                    );
                    drop(file);
                    path_policy::clean_restore_stage(&directory, &stage)?;
                    if let Some(key) = target.before.as_ref().and_then(RestoreFileState::inode_key)
                    {
                        *unlinks.entry(key).or_insert(0) += 1;
                    }
                    None
                }
            } else {
                ensure!(
                    restore_state_matches(
                        entry.destination_state(&directory, false)?.as_ref(),
                        Some(&target.after),
                        true,
                        0,
                    ),
                    "Rollback conflict: destination changed: {}. Backup {} retained.",
                    visible_path(destination),
                    journal.id
                );
                #[cfg(windows)]
                if let Some(displaced) = path_policy::open_restore_stage(
                    &directory,
                    &entry.displaced_path(journal.token, index),
                )? {
                    let expected = target
                        .before
                        .as_ref()
                        .context("Displaced restore target has no previous state")?;
                    ensure!(
                        RestoreFileState::read_open_file(&displaced)?.matches(expected, true, 0),
                        "Displaced restore target changed: {}",
                        visible_path(destination)
                    );
                    drop(displaced);
                    path_policy::clean_restore_stage(
                        &directory,
                        &entry.displaced_path(journal.token, index),
                    )?;
                }
                if let Some(key) = target.before.as_ref().and_then(RestoreFileState::inode_key) {
                    *unlinks.entry(key).or_insert(0) += 1;
                }
                None
            };
            targets.push((entry, target, stage, FileIdentity::of(&directory)?));
        }

        for (entry, target, stage, parent) in &targets {
            let destination = &entry.destination;
            let directory = restore_directory(destination, store)?;
            ensure!(
                FileIdentity::of(&directory)? == *parent,
                "Restore parent changed: {}",
                visible_path(destination)
            );
            if stage.is_some() {
                let key = target.before.as_ref().and_then(RestoreFileState::inode_key);
                ensure!(
                    restore_state_matches(
                        entry.destination_state(&directory, true)?.as_ref(),
                        target.before.as_ref(),
                        false,
                        key.and_then(|key| unlinks.get(&key).copied()).unwrap_or(0),
                    ),
                    "Rollback conflict: destination changed: {}. Backup {} retained.",
                    visible_path(destination),
                    journal.id
                );
            }
            if recovering {
                // A crash can leave a completed rename visible before the
                // destination directory was synced.
                path_policy::sync_open_directory(&directory)?;
                let mut digest = blake3::Hasher::new();
                entry.decode(&mut digest).with_context(|| {
                    format!("Cannot resume restore of {}", visible_path(destination))
                })?;
                ensure!(
                    Some(digest.finalize().to_hex().as_str()) == target.after.blake3.as_deref(),
                    "Backup payload changed during rollback: {}",
                    visible_path(destination)
                );
            }
        }

        for (entry, target, stage, parent) in targets {
            let Some(stage) = stage else { continue };
            let destination = &entry.destination;
            let directory = restore_directory(destination, store)?;
            ensure!(
                FileIdentity::of(&directory)? == parent,
                "Restore parent changed: {}",
                visible_path(destination)
            );
            let file = path_policy::open_restore_stage(&directory, &stage)?.with_context(|| {
                format!("Prepared restore file missing: {}", visible_path(&stage))
            })?;
            ensure!(
                RestoreFileState::read_open_file(&file)?.matches(&target.after, false, 0),
                "Prepared restore file changed: {}",
                visible_path(&stage)
            );
            let key = target.before.as_ref().and_then(RestoreFileState::inode_key);
            ensure!(
                restore_state_matches(
                    entry.destination_state(&directory, true)?.as_ref(),
                    target.before.as_ref(),
                    false,
                    key.and_then(|key| unlinks.get(&key).copied()).unwrap_or(0),
                ),
                "Rollback conflict: destination changed: {}. Backup {} retained.",
                visible_path(destination),
                journal.id
            );
            if let Some(expected) = &target.before {
                let unlinked = key.and_then(|key| unlinks.get(&key).copied()).unwrap_or(0);
                path_policy::publish_restore_file_checked(
                    &directory,
                    file,
                    &stage,
                    destination,
                    |displaced| {
                        let actual = RestoreFileState::read_open_file(displaced)?;
                        ensure!(
                            actual.matches(expected, true, unlinked),
                            "Rollback conflict: destination changed: {}. Backup {} retained.",
                            visible_path(destination),
                            journal.id
                        );
                        Ok(())
                    },
                )
            } else {
                path_policy::publish_restore_file(&directory, &file, &stage, destination, false)
            }
            .with_context(|| format!("Failed to restore file: {}", visible_path(destination)))?;
            if let Some(key) = key {
                *unlinks.entry(key).or_insert(0) += 1;
            }
            path_policy::sync_open_directory(&directory)?;
            println!("Restored: {}", visible_path(destination));
        }

        let id = &journal.id;
        let backup_dir = store.join(id);
        path_policy::retire_directory_in(
            store_directory,
            &archive.directory,
            &backup_dir,
            &store.join(".restored"),
        )
        .context("Failed to retire restored backup")?;
        let identity = FileIdentity::of(&archive.directory)?;
        drop(archive);
        path_policy::sync_open_directory(store_directory)?;
        self.finish_restore(store_directory, identity)?;
        println!("Backup {} removed after restore", visible(id));
        Ok(())
    }

    fn validate_restore_entries(
        &self,
        archive: &fs::File,
        backup_dir: &Path,
        store: &Path,
        metadata: BackupMetadata,
    ) -> Result<Vec<RestoreEntry>> {
        let bound = metadata.format_version >= BOUND_FORMAT;
        let mut inventory: HashSet<_> =
            path_policy::directory_names(archive)?.into_iter().collect();
        inventory.remove(std::ffi::OsStr::new("operation.json"));
        let (payload_dir, payload_parent) = if bound {
            ensure!(
                inventory.remove(std::ffi::OsStr::new(PAYLOADS_DIR)) && inventory.is_empty(),
                "Unexpected backup directory layout"
            );
            let payload_dir = backup_dir.join(PAYLOADS_DIR);
            let directory = path_policy::directory_in(archive, &payload_dir)?
                .context("Backup payload directory missing")?;
            inventory = path_policy::directory_names(&directory)?
                .into_iter()
                .collect();
            (payload_dir, directory)
        } else {
            (backup_dir.to_path_buf(), archive.try_clone()?)
        };
        let payload_parent = Arc::new(payload_parent);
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
                    visible_path(destination)
                );
                continue;
            }
            destinations.insert(destination, source);
            let destination_directory = restore_directory(destination, store)?;
            path_policy::inspect_output_in(&destination_directory, destination)?;
            let destination_parent = FileIdentity::of(&destination_directory)?;
            reject_parent_traversal(source)?;
            let name = source
                .file_name()
                .with_context(|| format!("Invalid backup source: {}", visible_path(source)))?;
            let (compressed, expected_binding) = if bound {
                ensure!(
                    *source == entry_name(index, metadata.format_version),
                    "Unexpected backup source: {}",
                    visible_path(source)
                );
                (true, Some(binding(&metadata.id, source, destination)?))
            } else {
                ensure!(
                    source == Path::new(name)
                        || absolute(source)? == backup_dir.join(name)
                        || absolute(source)?
                            == self.legacy_backups_dir.join(&metadata.id).join(name),
                    "Backup source is outside the operation directory: {}",
                    visible_path(source)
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
                    visible_path(destination)
                );
                (compressed, None)
            };

            ensure!(
                inventory.remove(name),
                "Backup file missing or referenced more than once: {}",
                visible_path(source)
            );
            let source = payload_dir.join(name);
            let payload = path_policy::inspect_output_in(&payload_parent, &source)?
                .with_context(|| format!("Backup file missing: {}", visible_path(&source)))?;
            ensure!(
                entry.integrity.is_some() == (metadata.format_version == ZSTD_FORMAT),
                "Unexpected payload integrity metadata"
            );
            entries.push(RestoreEntry {
                destination: destination.clone(),
                destination_parent,
                source,
                source_parent: Arc::clone(&payload_parent),
                source_identity: FileIdentity::of(&payload)?,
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

    fn read_archive_metadata_in(
        directory: &fs::File,
        path: &Path,
        id: &str,
    ) -> Result<BackupMetadata> {
        let path = path.join("operation.json");
        let file = path_policy::read_restore_file_in(directory, &path, false)?
            .with_context(|| format!("Backup file missing: {}", visible_path(&path)))?;
        let metadata: BackupMetadata =
            read_json_record_in(&file, &path, ARCHIVE_METADATA_BYTES, "backup metadata")?;
        ensure!(
            metadata.id == id,
            "Backup metadata ID does not match {}",
            visible(id)
        );
        Ok(metadata)
    }

    #[allow(dead_code, reason = "used by the CLI")]
    pub(crate) fn metadata_by_id(&self, id: &str) -> Result<Option<BackupMetadata>> {
        if validate_backup_id(id).is_err() {
            return Ok(None);
        }
        let Some(store) = self.open_trusted_store()? else {
            return Ok(None);
        };
        let path = self.backups_dir.join(id);
        let Some(archive) = path_policy::directory_in(&store, &path)? else {
            return Ok(None);
        };
        Self::read_archive_metadata_in(&archive, &path, id).map(Some)
    }

    #[allow(dead_code, reason = "public library entry point")]
    pub fn get_last_backup_id(&self) -> Result<Option<String>> {
        let (mut backups, _) = self.read_backups(true)?;
        Ok(backups.pop().map(|backup| backup.id))
    }

    pub fn list_backups(&self) -> Result<Vec<BackupMetadata>> {
        let (backups, limit_error) = self.read_backups(false)?;
        reject_incomplete(limit_error)?;
        Ok(backups)
    }

    #[allow(dead_code, reason = "used by the CLI")]
    pub(crate) fn backup_listing(&self) -> Result<(Vec<BackupMetadata>, Option<anyhow::Error>)> {
        self.read_backups(false)
    }

    fn read_backups(
        &self,
        for_rollback: bool,
    ) -> Result<(Vec<BackupMetadata>, Option<anyhow::Error>)> {
        let Some(directory) = self.open_trusted_store()? else {
            return Ok((Vec::new(), None));
        };
        self.read_backups_in(&directory, for_rollback)
    }

    fn read_backups_in(
        &self,
        root: &fs::File,
        for_rollback: bool,
    ) -> Result<(Vec<BackupMetadata>, Option<anyhow::Error>)> {
        let (backups, limit_error) = self.read_backup_list_in(root, for_rollback)?;
        Ok((
            backups.into_iter().map(|(metadata, _)| metadata).collect(),
            limit_error,
        ))
    }

    fn read_backup_list_in(&self, root: &fs::File, for_rollback: bool) -> Result<BackupList> {
        let mut backups = Vec::new();
        let mut limit_error = None;

        for name in path_policy::directory_names(root)? {
            let Some(id) = name.to_str() else { continue };
            if validate_backup_id(id).is_err() {
                continue;
            }

            let path = self.backups_dir.join(&name);
            let result = (|| -> Result<Option<_>> {
                let Some(metadata) = path_policy::entry_metadata_in(root, &path)? else {
                    return Ok(None);
                };
                if path_policy::is_link(&metadata) || !metadata.is_dir() {
                    ensure!(
                        !for_rollback || !path_policy::is_link(&metadata),
                        "Unsafe backup directory {id}. Use rollback with an explicit backup ID."
                    );
                    return Ok(None);
                }
                let archive = path_policy::directory_in(root, &path)?
                    .context("Backup directory disappeared while listing")?;
                let metadata = Self::read_archive_metadata_in(&archive, &path, id)?;
                Ok(Some((metadata, FileIdentity::of(&archive)?)))
            })();
            match result {
                Ok(Some(metadata)) => backups.push(metadata),
                Ok(None) => {}
                Err(error) if for_rollback => {
                    // Without trustworthy timestamps we cannot tell which
                    // operation is newest. Never silently choose an older one.
                    return Err(error).with_context(|| format!(
                        "Cannot select the latest backup because {id} is unreadable. Use rollback with an explicit backup ID."
                    ));
                }
                Err(error) if error.is::<MetadataLimit>() => {
                    limit_error.get_or_insert(error);
                }
                Err(_) => {}
            }
        }

        // Sort by timestamp to ensure chronological order
        // When timestamps are equal (rare), use ID as tiebreaker for consistency
        backups
            .sort_by(|(a, _), (b, _)| a.timestamp.cmp(&b.timestamp).then_with(|| a.id.cmp(&b.id)));
        Ok((backups, limit_error))
    }

    pub fn prune_policy(&self) -> Result<usize> {
        if !self.verify_store_trust()? {
            return Ok(0);
        }
        let lock = self.lock()?;
        self.cleanup_old_backups(&lock.directory)
    }

    #[allow(dead_code, reason = "used by the CLI scheduler")]
    pub(crate) fn maintenance(
        &self,
        record: impl FnOnce(&Result<usize>) -> Result<()>,
    ) -> Result<usize> {
        if !self.verify_store_trust()? {
            return Ok(0);
        }
        let lock = self.lock()?;
        let result = self.cleanup_old_backups(&lock.directory);
        ensure!(
            self.verify_store_trust()?,
            "Backup store disappeared during maintenance"
        );
        record(&result)?;
        result
    }

    #[allow(dead_code, reason = "public library entry point")]
    pub fn store_status(
        &self,
    ) -> Result<(
        Vec<BackupMetadata>,
        usize,
        u64,
        &crate::config::BackupConfig,
    )> {
        let inventory = self.inventory()?;
        reject_incomplete(inventory.limit_error)?;
        let (metadata, count, bytes) = inventory_summary(
            inventory.snapshots,
            inventory.reserved_slots,
            inventory.reserved_bytes,
        );
        Ok((metadata, count, bytes, &self.policy))
    }

    #[allow(dead_code, reason = "used by the CLI")]
    pub(crate) fn status_inventory(
        &self,
    ) -> Result<(StoreInventory, &crate::config::BackupConfig)> {
        Ok((self.inventory()?, &self.policy))
    }

    fn inventory(&self) -> Result<StoreInventory> {
        let Some(directory) = self.open_trusted_store()? else {
            return Ok(StoreInventory {
                snapshots: Vec::new(),
                reserved_slots: 0,
                reserved_bytes: 0,
                limit_error: None,
            });
        };
        self.inventory_in(&directory)
    }

    fn inventory_in(&self, directory: &fs::File) -> Result<StoreInventory> {
        let mut snapshots = Vec::new();
        let mut unclassified_count = 0;
        let mut unclassified_bytes = 0u64;
        let mut limit_error = None;
        for name in path_policy::directory_names(directory)? {
            let Some(id) = name.to_str() else { continue };
            let path = self.backups_dir.join(&name);
            let Some(metadata) = path_policy::entry_metadata_in(directory, &path)? else {
                continue;
            };
            if metadata.is_file()
                && (matches!(id, ".restore" | ".restore-ready" | RESTORE_PARENT_RECORD)
                    || is_store_temp_name(id, RESTORE_JOURNAL_TEMP_PREFIX))
            {
                unclassified_bytes = unclassified_bytes.saturating_add(metadata.len());
                continue;
            }
            if validate_backup_id(id).is_err() || !metadata.is_dir() {
                continue;
            }
            let archive = path_policy::directory_in(directory, &path)?
                .context("Backup directory disappeared while counting inventory")?;
            let bytes = archive_size(&archive, &path)?;
            match Self::read_archive_metadata_in(&archive, &path, id) {
                Ok(metadata) if metadata.format_version <= ZSTD_FORMAT => {
                    snapshots.push((metadata, bytes))
                }
                unreadable => {
                    if let Err(error) = unreadable
                        && error.is::<MetadataLimit>()
                    {
                        limit_error.get_or_insert(error);
                    }
                    // Preserve unreadable and future archives, but count the
                    // space and slots they still occupy.
                    unclassified_count += 1;
                    unclassified_bytes = unclassified_bytes.saturating_add(bytes);
                }
            }
        }
        snapshots.sort_by(|(a, _), (b, _)| snapshot_order(a, b));
        Ok(StoreInventory {
            snapshots,
            reserved_slots: unclassified_count,
            reserved_bytes: unclassified_bytes,
            limit_error,
        })
    }

    fn cleanup_old_backups(&self, store: &fs::File) -> Result<usize> {
        self.cleanup_old_backups_at(store, Timestamp::now())
    }

    fn cleanup_old_backups_at(&self, store: &fs::File, now: Timestamp) -> Result<usize> {
        self.prune_inventory(store, self.inventory_in(store)?, now)
    }

    fn prune_inventory(
        &self,
        store: &fs::File,
        inventory: StoreInventory,
        now: Timestamp,
    ) -> Result<usize> {
        let age = SignedDuration::from_secs(i64::from(self.policy.keep_days) * 86_400);
        let StoreInventory {
            snapshots,
            reserved_slots,
            reserved_bytes,
            limit_error,
        } = inventory;
        reject_incomplete(limit_error).context("Cannot prune backups")?;
        let mut retained = Vec::new();
        let mut removed = 0;
        for (backup, bytes) in snapshots {
            if now.duration_since(backup.timestamp) > age {
                self.remove_snapshot(store, &backup.id)?;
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
            self.remove_snapshot(store, &id)?;
            count -= 1;
            bytes -= size;
            removed += 1;
        }
        Ok(removed)
    }

    /// Remove a backup by its ID (used for cleanup when no changes are made)
    #[allow(dead_code)] // Part of the public BackupManager API — lets library consumers remove backups programmatically.
    pub fn remove_backup_by_id(&self, backup_id: &str) -> Result<()> {
        let lock = self.lock()?;
        self.remove_snapshot(&lock.directory, backup_id)
    }

    fn remove_snapshot(&self, store: &fs::File, backup_id: &str) -> Result<()> {
        validate_backup_id(backup_id)?;
        let backup_dir = self.backups_dir.join(backup_id);
        let archive =
            path_policy::directory_in(store, &backup_dir)?.context("Backup directory missing")?;
        let retired = self.backups_dir.join(".pruned");
        path_policy::retire_directory_in(store, &archive, &backup_dir, &retired)
            .with_context(|| format!("Failed to remove backup: {}", visible_path(&backup_dir)))?;
        let identity = FileIdentity::of(&archive)?;
        drop(archive);
        path_policy::remove_directory_tree_in(store, &retired, Some(identity))?;
        Ok(())
    }

    /// Parse backup metadata from JSON string
    #[allow(dead_code)] // Part of the public BackupManager API — lets library consumers deserialize stored metadata.
    pub fn parse_backup_metadata(json: &str) -> Result<BackupMetadata> {
        check_bytes(
            Path::new("operation.json"),
            json.len() as u64,
            ARCHIVE_METADATA_BYTES,
        )?;
        let metadata: BackupMetadata =
            serde_json::from_str(json).context("Failed to parse backup metadata")?;
        Ok(metadata)
    }

    /// Prune backups keeping only the N most recent ones
    #[allow(dead_code)] // Part of the public BackupManager API — lets library consumers enforce count-based retention.
    pub fn prune_backups(&self, keep_count: usize) -> Result<usize> {
        if !self.verify_store_trust()? {
            return Ok(0);
        }
        let lock = self.lock()?;
        let store = &lock.directory;
        let (mut backups, limit_error) = self.read_backups_in(store, false)?;
        reject_incomplete(limit_error).context("Cannot prune backups")?;
        backups.sort_by_key(|b| b.timestamp);

        if backups.len() <= keep_count {
            return Ok(0);
        }

        let to_remove = backups.len() - keep_count;
        for backup in backups.iter().take(to_remove) {
            self.remove_snapshot(store, &backup.id)?;
        }

        Ok(to_remove)
    }

    /// Prune backups older than the specified number of days
    #[allow(dead_code)] // Part of the public BackupManager API — lets library consumers enforce time-based retention.
    pub fn prune_backups_older_than(&self, days: i64) -> Result<usize> {
        self.prune_backups_older_than_at(days, Timestamp::now())
    }

    fn prune_backups_older_than_at(&self, days: i64, now: Timestamp) -> Result<usize> {
        if !self.verify_store_trust()? {
            return Ok(0);
        }
        let lock = self.lock()?;
        let store = &lock.directory;
        let seconds = days
            .checked_mul(86_400)
            .context("Backup retention in days is out of range")?;
        // The retention period can reach back beyond the earliest representable timestamp.
        let retention = SignedDuration::from_secs(seconds);
        let mut removed = 0;

        let (backups, limit_error) = self.read_backups_in(store, false)?;
        reject_incomplete(limit_error).context("Cannot prune backups")?;
        for backup in backups {
            if now.duration_since(backup.timestamp) > retention {
                self.remove_snapshot(store, &backup.id)?;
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

    #[cfg(unix)]
    #[test]
    fn legacy_permission_record_stops_recovery_without_changing_permissions() {
        use std::os::unix::fs::PermissionsExt;

        let (mut manager, temp) = create_test_manager();
        let path = create_test_file(temp.path(), "a", "original");
        let id = manager
            .create_backup("", std::slice::from_ref(&path))
            .unwrap();
        fs::write(&path, "edited").unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o400)).unwrap();
        let archive = manager.backups_dir().join(&id);
        let marker = manager.backups_dir().join(RESTORE_READ_RECORD);
        fs::write(&marker, b"{}").unwrap();

        let error = manager.restore_backup(&id).unwrap_err();
        assert!(error.to_string().contains("Manual recovery required"));
        assert_eq!(
            fs::metadata(&path).unwrap().permissions().mode() & 0o777,
            0o400
        );
        assert_eq!(fs::read(&path).unwrap(), b"edited");
        assert!(archive.exists() && marker.exists());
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
        let directory =
            path_policy::open_output_parent(&manager.backups_dir.join(".lock")).unwrap();
        assert_eq!(manager.cleanup_old_backups_at(&directory, now).unwrap(), 1);
        assert_eq!(manager.list_backups().unwrap().len(), 2);

        seed("middle", now - SignedDuration::from_secs(1), 1024);
        assert_eq!(manager.cleanup_old_backups_at(&directory, now).unwrap(), 1);
        assert!(!manager.backups_dir.join("boundary").exists());
        manager.policy.max_size_gb = Some(0.000002047);
        assert_eq!(manager.cleanup_old_backups_at(&directory, now).unwrap(), 1);
        assert_eq!(
            manager.get_last_backup_id().unwrap().as_deref(),
            Some("newest")
        );
    }

    #[test]
    fn published_inventory_matches_a_fresh_scan_and_preserves_retention_boundaries() -> Result<()> {
        for (extra_bytes, extra_operations, removed) in [(0, 0, 1), (1, 0, 2), (0, 1, 2)] {
            let (mut manager, temp) = create_test_manager();
            let input = create_test_file(temp.path(), "input", "original\r\n");
            let now = Timestamp::now();
            for (id, timestamp, format_version) in [
                ("expired", now - SignedDuration::from_secs(8 * 86_400), 0),
                ("a", now - SignedDuration::from_secs(1), 0),
                ("b", now - SignedDuration::from_secs(1), 0),
                ("future", now, ZSTD_FORMAT + 1),
                ("broken", now, 0),
            ] {
                let path = manager.backups_dir.join(id);
                fs::create_dir(&path)?;
                let record = BackupMetadata {
                    id: id.into(),
                    format_version,
                    timestamp,
                    expression: String::new(),
                    files: vec![],
                };
                let json = if id == "broken" {
                    b"{broken".to_vec()
                } else {
                    serde_json::to_vec(&record)?
                };
                fs::write(path.join("operation.json"), json)?;
            }

            let lock = manager.lock()?;
            let (id, published) = manager.publish_snapshot(
                &lock,
                "",
                std::slice::from_ref(&input),
                |path| {
                    path_policy::open_input(path)
                        .map(|file| BackupSource::File(BufReader::new(file)))
                },
                |_, _, _| Ok(()),
            )?;
            let fresh = manager.inventory_in(&lock.directory)?;
            assert!(published.limit_error.is_none() && fresh.limit_error.is_none());
            assert_eq!(published.reserved_slots, 2);
            assert_eq!(published.reserved_slots, fresh.reserved_slots);
            assert_eq!(published.reserved_bytes, fresh.reserved_bytes);
            assert_eq!(
                serde_json::to_value(&published.snapshots)?,
                serde_json::to_value(&fresh.snapshots)?
            );
            assert_eq!(
                published
                    .snapshots
                    .iter()
                    .map(|(record, _)| record.id.as_str())
                    .collect::<Vec<_>>(),
                ["expired", "a", "b", &id]
            );
            let retained_bytes = fresh.snapshots[1..]
                .iter()
                .map(|(_, size)| size)
                .sum::<u64>()
                + fresh.reserved_bytes;
            manager.policy.max_size_gb = Some(((retained_bytes - extra_bytes) as f64 + 0.5) / 1e9);
            assert_eq!(manager.policy.max_bytes(), retained_bytes - extra_bytes);
            manager.policy.keep_operations = 5 - extra_operations;
            assert_eq!(
                manager.prune_inventory(&lock.directory, published, now)?,
                removed
            );
            for kept in ["b", "broken", "future", &id] {
                assert!(manager.backups_dir.join(kept).is_dir(), "{kept}");
            }
            assert!(!manager.backups_dir.join("expired").exists());
            assert_eq!(manager.backups_dir.join("a").exists(), removed == 1);
            drop(lock);

            fs::write(&input, b"edited")?;
            manager.restore_backup(&id)?;
            assert_eq!(fs::read(&input)?, b"original\r\n");
        }
        Ok(())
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
            if id == "raw" {
                manager.restore_selected(id, true).unwrap();
            } else {
                manager.restore_backup(id).unwrap();
            }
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
        let modified = fs::metadata(&paths[1]).unwrap().modified().unwrap();
        fs::write(&paths[1], b"new\n").unwrap();
        fs::OpenOptions::new()
            .write(true)
            .open(&paths[1])
            .unwrap()
            .set_times(fs::FileTimes::new().set_modified(modified))
            .unwrap();
        let error = manager
            .edit_with_backup("s/foo/bar/", &paths, &mut rewrites)
            .unwrap_err();
        assert!(error.to_string().contains("changed after preview"));
        assert_eq!(fs::read(&paths[0]).unwrap(), b"foo\r\n");
        assert_eq!(fs::read(&paths[1]).unwrap(), b"new\n");
        assert!(manager.list_backups().unwrap().is_empty());
    }

    #[test]
    fn archive_publication_rejects_an_existing_directory() {
        let store = TempDir::new().unwrap();
        let staging = TempDir::with_prefix_in(".backup-", store.path()).unwrap();
        fs::write(staging.path().join("operation.json"), b"new archive").unwrap();
        let published = store.path().join("existing");
        fs::create_dir(&published).unwrap();

        let directory = path_policy::open_output_parent(&published).unwrap();
        let archive = path_policy::directory_in(&directory, staging.path())
            .unwrap()
            .unwrap();
        assert!(
            path_policy::retire_directory_in(&directory, &archive, staging.path(), &published)
                .is_err()
        );
        assert_eq!(fs::read_dir(&published).unwrap().count(), 0);
        assert!(staging.path().join("operation.json").is_file());
    }

    #[cfg(unix)]
    #[test]
    fn restore_records_follow_the_locked_store_after_rename() -> Result<()> {
        let (manager, temp) = create_test_manager();
        let store = path_policy::open_output_parent(&manager.backups_dir.join(".restore"))?;
        let original = temp.path().join("original");
        fs::rename(&manager.backups_dir, &original)?;
        fs::create_dir(&manager.backups_dir)?;
        fs::write(manager.backups_dir.join(".restore"), b"keep")?;

        manager.write_restore_record(&store, ".restore", RESTORE_JOURNAL_BYTES, &"journal")?;
        assert_eq!(fs::read(original.join(".restore"))?, b"\"journal\"");
        assert!(
            manager
                .write_restore_record(&store, ".restore", RESTORE_JOURNAL_BYTES, &"other")
                .is_err()
        );
        assert_eq!(path_policy::directory_names(&store)?.len(), 1);
        manager.clear_restore_journal(&store)?;

        assert!(!original.join(".restore").exists());
        assert_eq!(fs::read(manager.backups_dir.join(".restore"))?, b"keep");
        Ok(())
    }

    #[cfg(unix)]
    #[test]
    fn restore_retirement_and_cleanup_use_the_open_store() -> Result<()> {
        let (manager, temp) = create_test_manager();
        let store = path_policy::open_output_parent(&manager.backups_dir.join(".restore"))?;
        let archive = manager.backups_dir.join("archive");
        fs::create_dir_all(archive.join("payloads"))?;
        fs::write(archive.join("payloads/file"), b"original")?;
        let opened_archive =
            path_policy::directory_in(&store, &archive)?.context("missing archive")?;
        let original = temp.path().join("original");
        fs::rename(&manager.backups_dir, &original)?;
        let retired = manager.backups_dir.join(".restored");
        fs::create_dir_all(retired.join("payloads"))?;
        let other = retired.join("payloads/file");
        fs::write(&other, b"keep")?;

        path_policy::retire_directory_in(&store, &opened_archive, &archive, &retired)?;
        let identity = FileIdentity::of(&opened_archive)?;
        drop(opened_archive);
        assert!(original.join(".restored/payloads/file").is_file());
        manager.finish_restore(&store, identity)?;

        assert!(!original.join(".restored").exists());
        assert_eq!(fs::read(other)?, b"keep");
        Ok(())
    }

    #[cfg(unix)]
    #[test]
    fn interrupted_restore_retains_its_journal_when_a_destination_parent_changes() -> Result<()> {
        let (mut manager, temp) = create_test_manager();
        let root = temp.path().canonicalize()?;
        let destination_dir = root.join("destination");
        fs::create_dir(&destination_dir)?;
        let destination = destination_dir.join("record");
        fs::write(&destination, b"record\n")?;
        let id = manager.create_backup("snapshot", std::slice::from_ref(&destination))?;
        let lock = manager.lock()?;
        let store = &lock.directory;
        let archive = manager.restore_entries(store, &id, false, None)?;
        let entry = &archive.entries[0];
        let parents = RestoreParents {
            token: Uuid::new_v4(),
            directories: vec![entry.destination_parent],
        };
        manager.write_restore_record(
            store,
            RESTORE_PARENT_RECORD,
            RESTORE_PARENT_BYTES,
            &parents,
        )?;
        let journal = RestoreJournal {
            id: id.clone(),
            token: parents.token,
            bound_parents: true,
            parents: Some(parents.directories),
        };
        manager.write_restore_record(store, ".restore", RESTORE_JOURNAL_BYTES, &journal)?;
        let stage = entry.staged_path(journal.token, 0);
        entry.stage(&stage, &manager.backups_dir, &journal, 0)?;
        let original = root.join("original");
        fs::rename(&destination_dir, &original)?;
        fs::create_dir(&destination_dir)?;
        fs::write(&destination, b"keep\n")?;

        let error = manager.recover_restore(store, None).unwrap_err();
        assert!(format!("{error:#}").contains("Restore parent changed"));
        assert!(manager.backups_dir.join(".restore").is_file());
        assert!(manager.backups_dir.join(RESTORE_PARENT_RECORD).is_file());
        assert!(manager.backups_dir.join(id).is_dir());
        assert!(original.join(stage.file_name().unwrap()).is_file());
        assert_eq!(fs::read(destination)?, b"keep\n");
        Ok(())
    }

    #[cfg(unix)]
    #[test]
    fn backup_publication_uses_the_open_store() -> Result<()> {
        let (manager, temp) = create_test_manager();
        let root = temp.path().canonicalize()?;
        let lock = manager.lock()?;
        let original = root.join("original");
        fs::rename(&manager.backups_dir, &original)?;
        fs::create_dir(&manager.backups_dir)?;
        let input = root.join("input");
        fs::write(&input, b"record\n")?;

        let (id, _) = manager.publish_snapshot(
            &lock,
            "test",
            &[input],
            |path| {
                path_policy::open_input(path).map(|file| BackupSource::File(BufReader::new(file)))
            },
            |_, _, _| Ok(()),
        )?;
        let archive = original.join(id);
        assert!(archive.join("operation.json").is_file());
        assert!(archive.join("payloads/file-0.zst").is_file());
        assert_eq!(fs::read_dir(&manager.backups_dir)?.count(), 0);
        Ok(())
    }

    /// Helper function to create a test file with content
    #[test]
    fn metadata_collection_limits_are_inclusive() {
        let metadata =
            r#"{"id":"test","timestamp":"2020-01-01T00:00:00Z","expression":"","files":["#;
        let file = r#"{"original_path":"/a","backup_path":"a"}"#;
        let ready = r#"{"token":"00000000-0000-0000-0000-000000000000","targets":["#;
        let target =
            r#"{"destination":"/a","before":null,"after":{"blake3":null,"permissions":0}}"#;
        for count in [
            MAX_METADATA_ENTRIES - 1,
            MAX_METADATA_ENTRIES,
            MAX_METADATA_ENTRIES + 1,
        ] {
            let make_record =
                |prefix: &str, item: &str| format!("{prefix}{}]}}", vec![item; count].join(","));
            let results = [
                serde_json::from_str::<BackupMetadata>(&make_record(metadata, file))
                    .map(|record| record.files.len()),
                serde_json::from_str::<ReadyRestore>(&make_record(ready, target))
                    .map(|record| record.targets.len()),
            ];
            for result in results {
                if count <= MAX_METADATA_ENTRIES {
                    assert_eq!(result.unwrap(), count);
                } else {
                    assert!(
                        result
                            .unwrap_err()
                            .to_string()
                            .starts_with(ENTRY_LIMIT_MESSAGE)
                    );
                }
            }
        }
    }

    #[test]
    fn json_records_enforce_byte_limits_and_reject_bad_format() {
        fn check<T: de::DeserializeOwned>(record: &str, limit: u64) {
            let dir = TempDir::new().unwrap();
            let path = dir.path().join("record.json");
            for size in [limit - 1, limit, limit + 1] {
                let mut bytes = record.as_bytes().to_vec();
                bytes.resize(size as usize, b' ');
                fs::write(&path, bytes).unwrap();
                let result = read_json_record::<T>(&path, limit, "test record");
                if size <= limit {
                    assert!(result.is_ok());
                } else {
                    assert!(result.err().unwrap().is::<MetadataLimit>());
                }
            }
            for bad in [b"".as_slice(), b"{", b"{bad}", b"\xff"] {
                fs::write(&path, bad).unwrap();
                assert!(
                    !read_json_record::<T>(&path, limit, "test record")
                        .err()
                        .unwrap()
                        .is::<MetadataLimit>()
                );
            }
        }

        check::<BackupMetadata>(
            r#"{"id":"test","timestamp":"2020-01-01T00:00:00Z","expression":"","files":[]}"#,
            ARCHIVE_METADATA_BYTES,
        );
        check::<RestoreJournal>(
            r#"{"id":"test","token":"00000000-0000-0000-0000-000000000000"}"#,
            RESTORE_JOURNAL_BYTES,
        );
        check::<ReadyRestore>(
            r#"{"token":"00000000-0000-0000-0000-000000000000","targets":[]}"#,
            READY_RESTORE_BYTES,
        );
    }

    #[test]
    fn journal_writer_and_reader_share_inclusive_byte_budget() {
        let (manager, _temp) = create_test_manager();
        for size in [
            RESTORE_JOURNAL_BYTES - 1,
            RESTORE_JOURNAL_BYTES,
            RESTORE_JOURNAL_BYTES + 1,
        ] {
            let value = "x".repeat(size as usize - 2);
            let name = ".restore";
            let path = manager.backups_dir().join(name);
            let directory = path_policy::open_output_parent(&path).unwrap();
            let result =
                manager.write_restore_record(&directory, name, RESTORE_JOURNAL_BYTES, &value);
            if size <= RESTORE_JOURNAL_BYTES {
                result.unwrap();
                assert_eq!(fs::metadata(&path).unwrap().len(), size);
                assert_eq!(
                    read_json_record::<String>(&path, RESTORE_JOURNAL_BYTES, "test journal")
                        .unwrap(),
                    value
                );
                fs::remove_file(path).unwrap();
            } else {
                assert!(result.is_err());
                assert!(!path.exists());
            }
        }
    }

    #[test]
    fn oversized_archive_write_preserves_source_and_never_publishes() {
        let (mut manager, temp) = create_test_manager();
        let source = create_test_file(temp.path(), "input", "original");
        // JSON escaping doubles the expression size on disk.
        let expression = "\"".repeat(ARCHIVE_METADATA_BYTES as usize / 2);
        let error = manager
            .create_backup(&expression, std::slice::from_ref(&source))
            .unwrap_err();
        assert!(format!("{error:#}").contains("67108864-byte limit"));
        assert_eq!(fs::read(&source).unwrap(), b"original");
        assert!(manager.list_backups().unwrap().is_empty());
        assert!(!fs::read_dir(manager.backups_dir()).unwrap().any(|entry| {
            entry
                .unwrap()
                .file_name()
                .to_string_lossy()
                .starts_with(".backup-")
        }));
    }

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
        assert_eq!(
            metadata.files[0].original_path,
            existing_file.canonicalize().unwrap()
        );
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

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(
                fs::metadata(&test_file).unwrap().permissions().mode() & 0o777,
                0o644
            );
        }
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

        assert!(manager.restore_backup(&backup_id).is_err());
        manager.restore_selected(&backup_id, true).unwrap();
        assert_eq!(fs::read_to_string(&original).unwrap(), "pre-upgrade");
    }

    #[test]
    fn create_backup_prunes_to_the_configured_operation_limit() {
        let (mut manager, temp_dir) = create_test_manager();
        let test_file = create_test_file(temp_dir.path(), "test.txt", "content");
        let files = std::slice::from_ref(&test_file);
        manager.policy.keep_operations = 1;
        let old = manager.create_backup("", files).unwrap();
        let metadata_path = manager.backups_dir.join(&old).join("operation.json");
        let mut metadata: BackupMetadata =
            serde_json::from_slice(&fs::read(&metadata_path).unwrap()).unwrap();
        metadata.timestamp -= SignedDuration::from_secs(60);
        fs::write(&metadata_path, serde_json::to_vec(&metadata).unwrap()).unwrap();

        let new = manager.create_backup("", files).unwrap();
        let backups = manager.list_backups().unwrap();
        assert_eq!(backups.len(), 1);
        assert_eq!(backups[0].id, new);
        assert!(!manager.backups_dir.join(old).exists());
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
