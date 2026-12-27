use crate::path_policy;
use crate::path_policy::FileIdentity;
use crate::terminal_text::visible_path;
use anyhow::{Context, Result, ensure};
use std::collections::HashMap;
use std::fs::File;
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

// Keep cleanup handles independent of the number of input directories and volumes.
const MAX_REWRITE_DIRECTORIES: usize = 2;

type Volumes = Arc<Mutex<HashMap<PathBuf, Volume>>>;

/// The scratch reservation is shared by active work and completed results.
#[derive(Clone, Default)]
pub(crate) struct ScratchBudget {
    volumes: Volumes,
    rewrites: Arc<Mutex<Vec<RewriteDirectory>>>,
}

impl ScratchBudget {
    pub(crate) fn rewrite_files(
        &self,
        input: &Path,
        expected: FileIdentity,
    ) -> Result<(ScratchFile, ScratchFile)> {
        let parent = path_policy::open_output_parent(input)?;
        ensure!(
            FileIdentity::of(&parent)? == expected,
            "Temporary rewrite parent changed: {}",
            visible_path(input)
        );
        let key = PathBuf::from(expected.volume().to_string());
        let mut rewrites = self.rewrites.lock().expect("rewrite directories lock");
        let storage = rewrites
            .iter()
            .find(|dir| dir.reservation.key == key)
            .or_else(|| (rewrites.len() == MAX_REWRITE_DIRECTORIES).then(|| &rewrites[0]));
        let (key, directory) = if let Some(storage) = storage {
            let key = storage.reservation.key.clone();
            let directory = storage.directory.clone();
            drop(rewrites);
            if directory.parent_identity() != expected {
                // Check destination creation rights in operand order, even when
                // the retained bytes will live under another parent.
                let path = path_policy::verified_output_location(&parent, input)?;
                let parent_path = path.parent().context("Missing rewrite parent")?;
                drop(create_rewrite_directory(parent, parent_path)?);
            }
            (key, directory)
        } else {
            let path = path_policy::verified_output_location(&parent, input)?;
            let parent_path = path.parent().context("Missing rewrite parent")?;
            let reservation = self.reserve_file(key.clone(), parent_path)?;
            let directory = Arc::new(create_rewrite_directory(parent, parent_path)?);
            rewrites.push(RewriteDirectory {
                directory: directory.clone(),
                reservation,
            });
            (key, directory)
        };
        let open = || {
            let mut file =
                ScratchFile::create_reserved(self, key.clone(), directory.path(), || {
                    directory.scratch_file()
                })?;
            file.append_hash = Some(Box::new(blake3::Hasher::new()));
            Ok::<_, anyhow::Error>(file)
        };
        Ok((open()?, open()?))
    }

    fn reserve_file(&self, key: PathBuf, path: &Path) -> Result<Reservation> {
        let block = {
            let mut volumes = self.volumes.lock().expect("scratch budget lock");
            volume(&mut volumes, key.clone(), path)?.block
        };
        let mut reservation = Reservation {
            volumes: self.volumes.clone(),
            key,
            path: path.into(),
            bytes: 0,
            block,
            spare: 0,
        };
        reservation.grow_exact(block)?;
        Ok(reservation)
    }
}

fn create_rewrite_directory(
    parent: File,
    parent_path: &Path,
) -> Result<path_policy::ScratchDirectory> {
    path_policy::ScratchDirectory::create_in(parent, parent_path).with_context(|| {
        format!(
            "Cannot create temporary directory in {}",
            visible_path(parent_path)
        )
    })
}

struct RewriteDirectory {
    directory: Arc<path_policy::ScratchDirectory>,
    reservation: Reservation,
}

struct Volume {
    limit: u64,
    used: u64,
    block: u64,
}

impl Volume {
    fn reserve(&mut self, amount: u64, path: &Path) -> io::Result<()> {
        let available = self.limit - self.used;
        if amount > available {
            return Err(io::Error::other(format!(
                "Insufficient temporary space at {}: need {amount} bytes, {available} bytes available in the scratch budget. Free space and retry.",
                visible_path(path)
            )));
        }
        self.used += amount;
        Ok(())
    }
}

fn volume<'a>(
    volumes: &'a mut HashMap<PathBuf, Volume>,
    key: PathBuf,
    path: &Path,
) -> io::Result<&'a mut Volume> {
    Ok(match volumes.entry(key) {
        std::collections::hash_map::Entry::Occupied(entry) => entry.into_mut(),
        std::collections::hash_map::Entry::Vacant(entry) => {
            let stats = fs2::statvfs(path)?;
            entry.insert(Volume {
                limit: stats.available_space() / 2,
                used: 0,
                block: stats.allocation_granularity().max(1),
            })
        }
    })
}

// The sequential coordinator keeps one report, at most one active processor,
// and one backup source open. Reserve room for their transient handles,
// directory walks, retained rewrite directories and backup verification in
// addition to script streams.
#[cfg(target_os = "linux")]
#[allow(dead_code, reason = "used by the CLI build of this module")]
pub(crate) fn worker_descriptor_limit(commands: &[crate::command::Command]) -> Result<usize> {
    use crate::command::Command;
    use std::collections::HashSet;
    fn collect<'a>(
        commands: &'a [Command],
        reads: &mut HashSet<&'a str>,
        writes: &mut HashSet<&'a str>,
    ) {
        for command in commands {
            match command {
                Command::Group { commands, .. } => collect(commands, reads, writes),
                Command::ReadLine { filename, .. } => {
                    reads.insert(filename);
                }
                command if let Some(filename) = command.output_filename() => {
                    writes.insert(filename);
                }
                _ => {}
            }
        }
    }
    let Ok(fds) = std::fs::read_dir("/proc/self/fd") else {
        return Ok(usize::MAX);
    };
    let inherited = fds.count().saturating_sub(1);
    let mut limit = std::mem::MaybeUninit::uninit();
    // getrlimit initializes the structure on success.
    if unsafe { libc::getrlimit(libc::RLIMIT_NOFILE, limit.as_mut_ptr()) } != 0 {
        return Err(io::Error::last_os_error()).context("Cannot read the open-file limit");
    }
    let limit = unsafe { limit.assume_init() }.rlim_cur;
    let mut reads = HashSet::new();
    let mut writes = HashSet::new();
    collect(commands, &mut reads, &mut writes);
    let needed = inherited + reads.len() + writes.len() + 12;
    ensure!(
        needed as u128 <= u128::from(limit),
        "Batch needs room for {needed} open descriptors, but the process limit is {limit}. Raise the open-file limit or simplify the script."
    );
    // Reserve the same allowance for each additional active processor.
    let extra = (u128::from(limit) - needed as u128) / 12;
    Ok(1 + extra.min((usize::MAX - 1) as u128) as usize)
}

#[cfg(not(target_os = "linux"))]
#[allow(dead_code, reason = "used by the CLI build of this module")]
pub(crate) fn worker_descriptor_limit(_commands: &[crate::command::Command]) -> Result<usize> {
    Ok(usize::MAX)
}

/// Account for cumulative writes and one local replacement stage at a time.
/// The check runs again with the staged backup already occupying disk space.
#[derive(Default)]
pub(crate) struct ApplySpace(HashMap<PathBuf, VolumeApplySpace>);

#[derive(Default)]
struct VolumeApplySpace {
    cumulative: u64,
    largest_stage: u64,
}

impl ApplySpace {
    pub(crate) fn check(
        &mut self,
        parent: &Path,
        path: &Path,
        bytes: u64,
        cumulative: bool,
    ) -> Result<()> {
        let volume = volume_key(parent)?;
        let space = fs2::statvfs(parent)?;
        let block = space.allocation_granularity().max(1);
        let rounded = bytes.div_ceil(block).saturating_mul(block);
        let reserved = self.0.entry(volume).or_default();
        if cumulative {
            reserved.cumulative = reserved.cumulative.saturating_add(rounded);
        }
        let transient = if cumulative { 0 } else { rounded };
        let overhead = block.saturating_mul(2);
        reserved.largest_stage = reserved
            .largest_stage
            .max(transient.saturating_add(overhead));
        let needed = reserved.cumulative.saturating_add(reserved.largest_stage);
        let available = space.available_space();
        ensure!(
            needed <= available,
            "Not enough temporary space to safely rewrite {}: need {needed} bytes, {available} bytes available. Free space and retry.",
            visible_path(path)
        );
        Ok(())
    }
}

fn volume_key(path: &Path) -> io::Result<PathBuf> {
    let path = path.canonicalize()?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        Ok(PathBuf::from(path.metadata()?.dev().to_string()))
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        use windows_sys::Win32::Storage::FileSystem::FILE_FLAG_BACKUP_SEMANTICS;
        let directory = std::fs::OpenOptions::new()
            .access_mode(0)
            .custom_flags(FILE_FLAG_BACKUP_SEMANTICS)
            .open(&path)?;
        FileIdentity::of(&directory)
            .map(|id| PathBuf::from(id.volume().to_string()))
            .map_err(io::Error::other)
    }
}

struct Reservation {
    volumes: Volumes,
    key: PathBuf,
    path: PathBuf,
    bytes: u64,
    block: u64,
    spare: u64,
}

impl Reservation {
    fn grow_exact(&mut self, amount: u64) -> io::Result<()> {
        if amount == 0 {
            return Ok(());
        }
        let mut volumes = self.volumes.lock().expect("scratch budget lock");
        volumes
            .get_mut(&self.key)
            .expect("registered scratch volume")
            .reserve(amount, &self.path)?;
        self.bytes += amount;
        Ok(())
    }

    fn grow(&mut self, amount: u64) -> io::Result<()> {
        if amount <= self.spare {
            self.spare -= amount;
            self.bytes += amount;
            return Ok(());
        }
        let mut volumes = self.volumes.lock().expect("scratch budget lock");
        let volume = volumes
            .get_mut(&self.key)
            .expect("registered scratch volume");
        let needed = amount - self.spare;
        let quantum = self.block.saturating_mul(256);
        let reservation = needed.max(quantum.min(volume.limit / 16));
        volume.reserve(reservation, &self.path)?;
        self.spare += reservation - needed;
        self.bytes += amount;
        Ok(())
    }

    fn release(&mut self, amount: u64) {
        if amount == 0 {
            return;
        }
        self.bytes -= amount;
        self.spare += amount;
        let quantum = self.block.saturating_mul(256);
        if self.spare >= quantum {
            self.flush_spare();
        }
    }

    fn flush_spare(&mut self) {
        if self.spare == 0 {
            return;
        }
        let mut volumes = self.volumes.lock().expect("scratch budget lock");
        volumes
            .get_mut(&self.key)
            .expect("registered scratch volume")
            .used -= self.spare;
        self.spare = 0;
    }
}

impl Drop for Reservation {
    fn drop(&mut self) {
        let assigned = std::mem::take(&mut self.bytes);
        if assigned != 0 {
            self.volumes
                .lock()
                .expect("scratch budget lock")
                .get_mut(&self.key)
                .expect("registered scratch volume")
                .used -= assigned;
        }
        self.flush_spare();
    }
}

pub(crate) type ScratchSpool = ScratchFile<()>;

pub(crate) struct ScratchFile<P = path_policy::ScratchPath> {
    file: File,
    path: P,
    reservation: Reservation,
    block: u64,
    length: u64,
    append_hash: Option<Box<blake3::Hasher>>,
    // The creation handle starts at zero and is owned by this wrapper.
    // Recover the OS cursor after an operation that may have failed to track it.
    position: Option<u64>,
}

/// The stdio writer keeps the scratch inode open. Keep only the verified
/// path and its space reservation here so each writer costs one descriptor.
pub(crate) struct ScratchOutput {
    path: path_policy::ScratchPath,
    reservation: Reservation,
    length: u64,
}

impl ScratchOutput {
    pub(crate) fn new(parent: &Path, budget: &ScratchBudget) -> Result<(Self, File)> {
        let ScratchFile {
            file,
            path,
            reservation,
            length,
            ..
        } = ScratchFile::new(parent, budget)?;
        // Keep the creation handle until the first writer opens the same inode.
        let writer = path.reopen(true);
        drop(file);
        let writer = writer?;
        Ok((
            Self {
                path,
                reservation,
                length,
            },
            writer,
        ))
    }

    pub(crate) fn reopen(&self) -> io::Result<File> {
        self.path.reopen(true).map_err(io::Error::other)
    }

    pub(crate) fn finish(&mut self) {
        self.reservation.flush_spare();
    }

    pub(crate) fn reserve_through(&mut self, length: u64) -> io::Result<()> {
        let length = length.max(self.length);
        let block = self.reservation.block;
        let extra_blocks = length.div_ceil(block) - self.length.div_ceil(block);
        self.reservation.grow(extra_blocks.saturating_mul(block))?;
        self.length = length;
        Ok(())
    }
}

impl ScratchFile {
    pub(crate) fn new(parent: &Path, budget: &ScratchBudget) -> Result<Self> {
        Self::reserve_then_create(parent, budget, || {
            path_policy::ScratchPath::create(parent, None)
        })
    }

    pub(crate) fn new_private(
        parent: &Path,
        budget: &ScratchBudget,
        expected: FileIdentity,
    ) -> Result<Self> {
        Self::reserve_then_create(parent, budget, || {
            path_policy::ScratchPath::create_private(parent, expected)
        })
    }

    pub(crate) fn seal(mut self) -> Result<ClosedScratch> {
        self.reservation.flush_spare();
        let hash = match self.append_hash.take() {
            Some(hash) => hash.finalize(),
            None => hash_file(&mut self.file)?,
        };
        Ok(ClosedScratch {
            path: self.path,
            hash,
            _reservation: self.reservation,
            length: self.length,
        })
    }

    pub(crate) fn reopen(&self) -> io::Result<File> {
        self.path.reopen(true).map_err(io::Error::other)
    }
}

impl ScratchSpool {
    pub(crate) fn spool(
        parent: &Path,
        budget: &ScratchBudget,
        expected: Option<FileIdentity>,
    ) -> Result<Self> {
        Self::reserve_then_create(parent, budget, || {
            Ok((path_policy::create_scratch_spool(parent, expected)?, ()))
        })
    }
}

impl<P> ScratchFile<P> {
    fn reserve_then_create(
        parent: &Path,
        budget: &ScratchBudget,
        create: impl FnOnce() -> Result<(File, P)>,
    ) -> Result<Self> {
        let key = volume_key(parent)?;
        Self::create_reserved(budget, key, parent, create)
    }

    fn create_reserved(
        budget: &ScratchBudget,
        key: PathBuf,
        parent: &Path,
        create: impl FnOnce() -> Result<(File, P)>,
    ) -> Result<Self> {
        let reservation = budget.reserve_file(key, parent)?;
        let block = reservation.block;
        let (file, path) = create()
            .with_context(|| format!("Cannot create temporary file in {}", visible_path(parent)))?;
        Ok(Self {
            file,
            path,
            reservation,
            block,
            length: 0,
            append_hash: None,
            position: Some(0),
        })
    }

    fn allocation(&self, bytes: u64) -> u64 {
        bytes.div_ceil(self.block).saturating_mul(self.block)
    }

    #[allow(dead_code, reason = "used by the CLI build of this module")]
    pub(crate) fn set_len(&mut self, length: u64) -> io::Result<()> {
        let old = self.allocation(self.length);
        let new = self.allocation(length);
        self.reservation.grow(new.saturating_sub(old))?;
        if let Err(error) = self.file.set_len(length) {
            self.position = None;
            self.reservation.release(new.saturating_sub(old));
            return Err(error);
        }
        self.reservation.release(old.saturating_sub(new));
        if length != self.length {
            self.append_hash = None;
        }
        self.length = length;
        Ok(())
    }
}

impl<P> Read for ScratchFile<P> {
    fn read(&mut self, bytes: &mut [u8]) -> io::Result<usize> {
        let result = self.file.read(bytes);
        self.position = self
            .position
            .zip(result.as_ref().ok())
            .map(|(position, read)| position + *read as u64);
        result
    }
}

impl<P> Seek for ScratchFile<P> {
    fn seek(&mut self, position: SeekFrom) -> io::Result<u64> {
        let result = self.file.seek(position);
        self.position = result.as_ref().ok().copied();
        result
    }

    fn stream_position(&mut self) -> io::Result<u64> {
        if let Some(position) = self.position {
            return Ok(position);
        }
        let result = self.file.stream_position();
        self.position = result.as_ref().ok().copied();
        result
    }
}

impl<P> Write for ScratchFile<P> {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        self.write_with(bytes, File::write)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.file.flush()
    }
}

impl<P> ScratchFile<P> {
    fn write_with(
        &mut self,
        bytes: &[u8],
        write: impl FnOnce(&mut File, &[u8]) -> io::Result<usize>,
    ) -> io::Result<usize> {
        if bytes.is_empty() {
            return Ok(0);
        }
        let position = self.stream_position()?;
        let old = self.allocation(self.length);
        let planned = self.allocation(self.length.max(position.saturating_add(bytes.len() as u64)));
        self.reservation.grow(planned - old)?;
        let result = write(&mut self.file, bytes);
        self.position = result
            .as_ref()
            .ok()
            .map(|written| position + *written as u64);
        if let Ok(written) = result
            && written > 0
        {
            if position != self.length {
                self.append_hash = None;
            }
            if let Some(hash) = &mut self.append_hash {
                hash.update(&bytes[..written]);
            }
            self.length = self.length.max(position + written as u64);
        }
        self.reservation
            .release(planned - self.allocation(self.length));
        result.map_err(|error| {
            if error.kind() == io::ErrorKind::StorageFull {
                let available = fs2::available_space(&self.reservation.path).unwrap_or_default();
                io::Error::new(error.kind(), format!(
                    "Cannot write temporary file in {}: need {} bytes, {available} bytes available: {error}",
                    visible_path(&self.reservation.path), bytes.len()
                ))
            } else {
                error
            }
        })
    }
}

pub(crate) struct ClosedScratch {
    path: path_policy::ScratchPath,
    hash: blake3::Hash,
    _reservation: Reservation,
    length: u64,
}

impl ClosedScratch {
    pub(crate) fn open(&self) -> Result<File> {
        let verify = || -> Result<File> {
            let mut file = self.path.reopen(false)?;
            self.verify_contents(&mut file)?;
            file.rewind()?;
            Ok(file)
        };
        verify().with_context(|| {
            format!(
                "Cannot reopen prepared data at {}",
                visible_path(self.path.as_ref())
            )
        })
    }

    /// Consume the scratch data in one pass into a disposable destination.
    /// The caller must finish reading before using the result.
    pub(crate) fn read_verified<T>(
        &self,
        consume: impl FnOnce(&mut dyn Read) -> Result<T>,
    ) -> Result<T> {
        let context = || {
            format!(
                "Cannot reopen prepared data at {}",
                visible_path(self.path.as_ref())
            )
        };
        let mut reader = HashingReader::new(self.path.reopen(false).with_context(context)?);
        // The destination is budgeted for the sealed length even if the
        // source grows after the batch's preliminary verification.
        let result = consume(&mut reader.by_ref().take(self.length))?;
        ensure!(
            reader.bytes == self.length && reader.hash.finalize() == self.hash,
            "{}: Temporary file content changed",
            context()
        );
        // EOF from Take only marks the end of the sealed prefix. Probe the
        // underlying file without passing any extra bytes to the consumer.
        match reader.inner.read_exact(&mut [0]) {
            Err(error) if error.kind() == io::ErrorKind::UnexpectedEof => {}
            Err(error) => return Err(error).with_context(context),
            Ok(()) => anyhow::bail!("{}: Temporary file content changed", context()),
        }
        Ok(result)
    }

    pub(crate) fn len(&self) -> u64 {
        self.length
    }

    pub(crate) fn volume(&self) -> u64 {
        self.path.volume()
    }

    pub(crate) fn is_in_parent(&self, parent: FileIdentity) -> bool {
        self.path.is_in_parent(parent)
    }

    pub(crate) fn verify_contents(&self, file: &mut File) -> Result<()> {
        verify_hash(file, self.hash)
    }

    pub(crate) fn persist(
        self,
        target: File,
        directory: &File,
        path: &Path,
        verify_original: impl FnMut(&File) -> Result<()>,
    ) -> Result<()> {
        let hash = self.hash;
        self.path.persist(
            target,
            directory,
            path,
            |file| verify_hash(file, hash),
            verify_original,
        )
    }
}

pub(crate) struct HashingReader<R> {
    inner: R,
    pub(crate) hash: blake3::Hasher,
    pub(crate) bytes: u64,
}

impl<R> HashingReader<R> {
    pub(crate) fn new(inner: R) -> Self {
        Self {
            inner,
            hash: blake3::Hasher::new(),
            bytes: 0,
        }
    }
}

impl<R: Read> Read for HashingReader<R> {
    fn read(&mut self, data: &mut [u8]) -> io::Result<usize> {
        let read = self.inner.read(data)?;
        self.hash.update(&data[..read]);
        self.bytes += read as u64;
        Ok(read)
    }
}

fn verify_hash(file: &mut File, hash: blake3::Hash) -> Result<()> {
    ensure!(hash_file(file)? == hash, "Temporary file content changed");
    Ok(())
}

fn hash_file(file: &mut File) -> io::Result<blake3::Hash> {
    file.rewind()?;
    let mut hash = blake3::Hasher::new();
    io::copy(file, &mut hash)?;
    Ok(hash.finalize())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    #[test]
    fn rewrite_files_share_scratch_on_the_same_volume() -> Result<()> {
        let root = tempfile::tempdir()?;
        let other_parent = root.path().join("other");
        fs::create_dir(&other_parent)?;
        let budget = ScratchBudget::default();
        for input in [root.path().join("input"), other_parent.join("input")] {
            let parent = path_policy::open_output_parent(&input)?;
            let (before, after) = budget.rewrite_files(&input, FileIdentity::of(&parent)?)?;
            assert_eq!(before.path.as_ref().parent(), after.path.as_ref().parent());
        }
        let directories = budget.rewrites.lock().unwrap();
        assert_eq!(directories.len(), 1);
        let scratch = directories[0].directory.path().to_owned();
        assert_eq!(fs::read_dir(&scratch)?.count(), 0);
        drop(directories);
        drop(budget);
        assert!(!scratch.exists());
        Ok(())
    }

    #[test]
    fn scratch_budget_charges_completed_files_and_releases_capacity() {
        let dir = tempfile::tempdir().unwrap();
        let budget = ScratchBudget::default();
        let mut first = ScratchFile::new(dir.path(), &budget).unwrap();
        let block = first.block;
        let key = volume_key(dir.path()).unwrap();
        budget.volumes.lock().unwrap().get_mut(&key).unwrap().limit = 3 * block;

        first.write_all(&[1]).unwrap();
        let first = first.seal().unwrap();
        let mut second = ScratchFile::new(dir.path(), &budget).unwrap();
        let error = second.write_all(&[2]).unwrap_err();
        assert!(error.to_string().contains("0 bytes available"));
        assert_eq!(fs::read(&first.path).unwrap(), [1]);

        drop(first);
        second.write_all(&vec![2; 2 * block as usize]).unwrap();
        assert!(second.write_all(&[3]).is_err());
    }

    #[test]
    fn scratch_cursor_and_reservation_follow_actual_io() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let budget = ScratchBudget::default();
        let mut file = ScratchFile::new(dir.path(), &budget)?;
        let block = file.block;
        let data = vec![42; block as usize + 1];

        // Plan two blocks but write exactly one, releasing the unused block.
        assert_eq!(
            file.write_with(&data, |file, bytes| file.write(&bytes[..bytes.len() - 1]))?,
            block as usize
        );
        assert_eq!(file.reservation.bytes, 2 * block);
        assert_eq!(file.stream_position()?, block);
        assert_eq!(file.write_with(&[1], |_, _| Ok(0))?, 0);
        assert_eq!(file.reservation.bytes, 2 * block);
        assert_eq!(file.stream_position()?, block);

        file.seek(SeekFrom::Start(block - 2))?;
        let mut byte = [0];
        file.read_exact(&mut byte)?;
        assert_eq!(byte, [42]);
        file.write_all(&[1])?;
        assert_eq!(file.length, block);
        assert_eq!(file.reservation.bytes, 2 * block);
        file.write_all(&[2])?;
        assert_eq!(file.length, block + 1);
        assert_eq!(file.reservation.bytes, 3 * block);

        file.seek(SeekFrom::End(block as i64))?;
        let past_end = 2 * block + 1;
        assert_eq!(file.write(&[])?, 0);
        assert_eq!(file.stream_position()?, past_end);
        assert_eq!(file.reservation.bytes, 3 * block);
        file.set_len(block - 1)?;
        assert_eq!(file.stream_position()?, past_end);
        assert_eq!(file.reservation.bytes, 2 * block);
        file.set_len(block + 1)?;
        assert_eq!(file.stream_position()?, past_end);
        assert_eq!(file.reservation.bytes, 3 * block);
        file.write_all(&[3])?;
        assert_eq!(file.length, past_end + 1);
        assert_eq!(file.reservation.bytes, 4 * block);
        let sealed = file.seal()?;
        let mut reopened = sealed.open()?;
        reopened.seek(SeekFrom::Start(past_end - 1))?;
        let mut tail = [0; 2];
        reopened.read_exact(&mut tail)?;
        assert_eq!(tail, [0, 3]);
        Ok(())
    }

    #[test]
    fn failed_write_releases_growth_and_resynchronizes_cursor() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let budget = ScratchBudget::default();
        let mut file = ScratchFile::new(dir.path(), &budget)?;
        let block = file.block;
        let error = file
            .write_with(&[42], |inner, _| {
                inner.seek(SeekFrom::Start(block))?;
                Err(io::Error::other("injected write failure"))
            })
            .unwrap_err();
        assert_eq!(error.to_string(), "injected write failure");
        assert_eq!(file.length, 0);
        assert_eq!(file.reservation.bytes, block);
        file.write_all(&[1])?;
        assert_eq!(file.length, block + 1);
        assert_eq!(file.reservation.bytes, 3 * block);

        // A read-only reopen gives a real set_len failure.
        file.file = file.path.reopen(false)?;
        assert!(file.set_len(3 * block).is_err());
        assert_eq!(file.length, block + 1);
        assert_eq!(file.reservation.bytes, 3 * block);
        assert_eq!(file.stream_position()?, 0);
        Ok(())
    }

    #[test]
    fn concurrent_scratch_writes_respect_exact_residual_budget_on_each_volume() -> Result<()> {
        use std::sync::Barrier;

        let dir = tempfile::tempdir()?;
        let budget = ScratchBudget::default();
        // Inject different volume keys and block sizes without filling any disk.
        let keys = [PathBuf::from("first"), PathBuf::from("second")];
        for (key, block) in keys.iter().zip([16, 32]) {
            budget.volumes.lock().unwrap().insert(
                key.clone(),
                Volume {
                    limit: 3 * block,
                    used: 0,
                    block,
                },
            );
        }
        let start = Barrier::new(4);
        std::thread::scope(|scope| -> Result<()> {
            let mut workers = Vec::new();
            for key in keys.iter().flat_map(|key| [key, key]) {
                let mut file =
                    ScratchFile::create_reserved(&budget, key.clone(), dir.path(), || {
                        Ok((tempfile::tempfile_in(dir.path())?, ()))
                    })?;
                let start = &start;
                workers.push(scope.spawn(move || {
                    start.wait();
                    let wrote = file.write(&[42]);
                    (file, wrote)
                }));
            }
            let mut files = workers.into_iter().map(|worker| worker.join().unwrap());
            for key in &keys {
                let (mut failed, successful) = match (files.next().unwrap(), files.next().unwrap())
                {
                    ((file, Err(_)), (success, Ok(1))) | ((success, Ok(1)), (file, Err(_))) => {
                        (file, success)
                    }
                    _ => panic!("exactly one worker must get the last block on {key:?}"),
                };
                assert_eq!(failed.file.metadata()?.len(), 0);
                assert_eq!(failed.stream_position()?, 0);
                let block = failed.block;
                assert_eq!(budget.volumes.lock().unwrap()[key].used, 3 * block);
                drop(successful);
                budget.volumes.lock().unwrap().get_mut(key).unwrap().limit = 2 * block - 1;
                let error = failed.write(&[42]).unwrap_err();
                assert!(
                    error
                        .to_string()
                        .contains(&format!("{} bytes available", block - 1))
                );
                budget.volumes.lock().unwrap().get_mut(key).unwrap().limit += 1;
                failed.write_all(&[42])?;
                assert_eq!(budget.volumes.lock().unwrap()[key].used, 2 * block);
                drop(failed);
                assert_eq!(budget.volumes.lock().unwrap()[key].used, 0);
            }
            Ok(())
        })
    }

    #[cfg(target_os = "linux")]
    #[test]
    #[ignore = "requires three distinct filesystems supplied in SEDX_TEST_VOLUMES"]
    fn rewrite_budget_follows_the_actual_storage_volume() -> Result<()> {
        let roots = std::env::var_os("SEDX_TEST_VOLUMES").context("Missing test volumes")?;
        let dirs: Vec<_> = std::env::split_paths(&roots)
            .map(tempfile::tempdir_in)
            .collect::<io::Result<_>>()?;
        assert_eq!(dirs.len(), 3);
        let keys: std::collections::HashSet<_> = dirs
            .iter()
            .map(|dir| volume_key(dir.path()))
            .collect::<io::Result<_>>()?;
        assert_eq!(keys.len(), 3);

        let budget = ScratchBudget::default();
        let open = |index: usize| {
            let input = dirs[index].path().join("input");
            let parent = path_policy::open_output_parent(&input)?;
            budget.rewrite_files(&input, FileIdentity::of(&parent)?)
        };
        let (first, _) = open(0)?;
        let (mut second, _) = open(1)?;
        let (mut third, _) = open(2)?;
        assert_eq!(first.reservation.key, third.reservation.key);
        assert_ne!(second.reservation.key, third.reservation.key);
        for file in [&mut third, &mut second] {
            let mut volumes = budget.volumes.lock().unwrap();
            let volume = volumes.get_mut(&file.reservation.key).unwrap();
            volume.limit = volume.used + volume.block - 1;
            drop(volumes);
            assert!(file.write(&[42]).is_err());
            budget
                .volumes
                .lock()
                .unwrap()
                .get_mut(&file.reservation.key)
                .unwrap()
                .limit += 1;
            file.write_all(&[42])?;
            let volumes = budget.volumes.lock().unwrap();
            let volume = &volumes[&file.reservation.key];
            assert_eq!(volume.used, volume.limit);
            assert_eq!(volumes.len(), 2);
        }
        Ok(())
    }

    #[test]
    fn reopen_rejects_missing_replaced_and_modified_storage() {
        let dir = tempfile::tempdir().unwrap();
        let budget = ScratchBudget::default();
        let seal = || {
            let mut file = ScratchFile::new(dir.path(), &budget).unwrap();
            file.write_all(b"kept").unwrap();
            file.seal().unwrap()
        };
        let modified = seal();
        fs::write(&modified.path, b"edit").unwrap();
        assert!(format!("{:#}", modified.open().unwrap_err()).contains("content changed"));
        let missing = seal();
        fs::remove_file(&missing.path).unwrap();
        assert!(missing.open().is_err());

        let replaced = seal();
        // Keep the original inode allocated to rule out accidental inode reuse.
        let moved = dir.path().join("moved");
        fs::rename(&replaced.path, &moved).unwrap();
        fs::write(&replaced.path, b"kept").unwrap();
        assert!(format!("{:#}", replaced.open().unwrap_err()).contains("was replaced"));
        let destination = dir.path().join("destination");
        fs::write(&destination, b"original").unwrap();
        let target = File::open(&destination).unwrap();
        let parent = path_policy::open_output_parent(&destination).unwrap();
        let error = replaced
            .persist(target, &parent, &destination, |_| Ok(()))
            .unwrap_err();
        assert!(format!("{error:#}").contains("was replaced"));
        assert_eq!(fs::read(destination).unwrap(), b"original");
    }

    #[test]
    fn seal_tracks_appends_and_rehashes_after_overwrite_or_resize() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("input");
        let parent = path_policy::open_output_parent(&path)?;
        let budget = ScratchBudget::default();
        let (mut original, mut rewritten) =
            budget.rewrite_files(&path, FileIdentity::of(&parent)?)?;

        assert_eq!(
            original.write_with(b"first next", |file, bytes| file.write(&bytes[..5]))?,
            5
        );
        original.rewind()?;
        original.read_exact(&mut [0; 5])?;
        original.write_all(b" next")?;
        assert!(original.append_hash.is_some());
        let original = original.seal()?;
        original.read_verified(|reader| Ok(io::copy(reader, &mut io::sink())?))?;
        fs::write(&original.path, b"first NEXT")?;
        let error = original
            .read_verified(|reader| Ok(io::copy(reader, &mut io::sink())?))
            .unwrap_err();
        assert!(error.to_string().contains("content changed"));

        rewritten.write_all(b"abcdef")?;
        rewritten.seek(SeekFrom::Start(2))?;
        rewritten.write_all(b"XY")?;
        rewritten.set_len(5)?;
        let rewritten = rewritten.seal()?;
        let mut actual = Vec::new();
        rewritten.read_verified(|reader| Ok(reader.read_to_end(&mut actual)?))?;
        assert_eq!(actual, b"abXYe");
        Ok(())
    }

    #[test]
    fn verified_read_bounds_writes_and_rejects_growth_before_or_during_copy() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let budget = ScratchBudget::default();
        for original in [b"sealed".as_slice(), b""] {
            for grow_during_copy in [false, true] {
                let mut scratch = ScratchFile::new(dir.path(), &budget)?;
                scratch.write_all(original)?;
                let scratch = scratch.seal()?;
                let grow = || {
                    File::options()
                        .append(true)
                        .open(&scratch.path)?
                        .write_all(b"unexpected data")
                };
                if !grow_during_copy {
                    grow()?;
                }

                let mut copied = Vec::new();
                let error = scratch
                    .read_verified(|source| {
                        if grow_during_copy {
                            let mut prefix = [0];
                            if !original.is_empty() {
                                source.read_exact(&mut prefix)?;
                                copied.extend_from_slice(&prefix);
                            }
                            grow()?;
                        }
                        io::copy(source, &mut copied)?;
                        Ok(())
                    })
                    .unwrap_err();
                assert!(error.to_string().contains("Temporary file content changed"));
                assert_eq!(copied, original);
            }
        }
        Ok(())
    }

    #[test]
    fn verified_read_rejects_truncation_and_same_length_changes() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let budget = ScratchBudget::default();
        for modified in [b"seale".as_slice(), b"SEALED"] {
            let mut scratch = ScratchFile::new(dir.path(), &budget)?;
            scratch.write_all(b"sealed")?;
            let scratch = scratch.seal()?;
            fs::write(&scratch.path, modified)?;

            let error = scratch
                .read_verified(|source| Ok(io::copy(source, &mut io::sink())?))
                .unwrap_err();
            assert!(error.to_string().contains("Temporary file content changed"));
        }
        Ok(())
    }

    #[cfg(windows)]
    #[test]
    fn verified_reopen_can_set_windows_attributes() {
        let dir = tempfile::tempdir().unwrap();
        let budget = ScratchBudget::default();
        let mut scratch = ScratchFile::new(dir.path(), &budget).unwrap();
        scratch.write_all(b"rewritten").unwrap();
        let scratch = scratch.seal().unwrap();
        let parent = path_policy::open_output_parent(scratch.path.as_ref()).unwrap();
        let file = path_policy::open_restore_stage(&parent, scratch.path.as_ref())
            .unwrap()
            .unwrap();
        let original_permissions = file.metadata().unwrap().permissions();
        let mut permissions = original_permissions.clone();
        permissions.set_readonly(true);

        file.set_permissions(permissions).unwrap();
        let readonly = file.metadata().unwrap().permissions().readonly();
        file.set_permissions(original_permissions).unwrap();
        assert!(readonly);
        assert_eq!(fs::read(&scratch.path).unwrap(), b"rewritten");
    }
}
