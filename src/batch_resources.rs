use crate::path_policy;
use crate::path_policy::FileIdentity;
use crate::terminal_text::visible_path;
use anyhow::{Context, Result, ensure};
use std::collections::HashMap;
use std::fs::File;
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, Weak};

/// The scratch reservation is shared by active work and completed results.
#[derive(Clone, Default)]
pub(crate) struct ScratchBudget(Arc<Mutex<HashMap<PathBuf, Volume>>>);

impl ScratchBudget {
    pub(crate) fn rewrite_directory(
        &self,
        parent: &Path,
        expected: Option<FileIdentity>,
    ) -> Result<Arc<RewriteDirectory>> {
        // A temporary replacement must inherit the destination parent's group
        // and creation policy, even when other parents share its filesystem.
        let parent = parent.canonicalize()?;
        let key = volume_key(&parent)?;
        let mut volumes = self.0.lock().expect("scratch budget lock");
        let volume = volume(&mut volumes, key.clone(), &parent)?;
        if let Some(directory) = volume.rewrites.get(&parent).and_then(Weak::upgrade) {
            ensure!(
                expected.is_none_or(|expected| expected == directory.directory.parent_identity()),
                "Temporary rewrite parent changed: {}",
                visible_path(&parent)
            );
            return Ok(directory);
        }
        let block = volume.block;
        volume.reserve(block, &parent)?;
        let directory = match path_policy::ScratchDirectory::create(&parent, expected) {
            Ok(directory) => directory,
            Err(error) => {
                volume.used -= block;
                return Err(error).with_context(|| {
                    format!(
                        "Cannot create temporary directory in {}",
                        visible_path(&parent)
                    )
                });
            }
        };
        let directory = Arc::new(RewriteDirectory {
            directory: Arc::new(directory),
            _reservation: Reservation {
                budget: self.clone(),
                key,
                path: parent.clone(),
                bytes: block,
            },
        });
        volume.rewrites.insert(parent, Arc::downgrade(&directory));
        Ok(directory)
    }
}

pub(crate) struct RewriteDirectory {
    directory: Arc<path_policy::ScratchDirectory>,
    _reservation: Reservation,
}

impl RewriteDirectory {
    pub(crate) fn path(&self) -> &Path {
        self.directory.path()
    }
    pub(crate) fn scratch_file(&self, budget: &ScratchBudget) -> Result<ScratchFile> {
        ScratchFile::reserve_then_create(self.path(), budget, || self.directory.scratch_file())
    }
}

struct Volume {
    limit: u64,
    used: u64,
    block: u64,
    rewrites: HashMap<PathBuf, Weak<RewriteDirectory>>,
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
                rewrites: HashMap::new(),
            })
        }
    })
}

// The sequential coordinator keeps one report, at most one active processor,
// and one backup source open. Reserve room for their transient handles,
// directory walks and backup verification in addition to script streams.
#[cfg(target_os = "linux")]
#[allow(dead_code, reason = "used by the CLI build of this module")]
pub(crate) fn worker_descriptor_limit(
    commands: &[crate::command::Command],
    defer_outputs: bool,
) -> Result<usize> {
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
    let output_fds = writes.len() * if defer_outputs { 2 } else { 1 };
    let needed = inherited + reads.len() + output_fds + 12;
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
pub(crate) fn worker_descriptor_limit(
    _commands: &[crate::command::Command],
    _defer_outputs: bool,
) -> Result<usize> {
    Ok(usize::MAX)
}

/// Verify enough space for the sum of in-place rewrites on each volume. The
/// check runs again with the staged backup already occupying disk space.
#[derive(Default)]
pub(crate) struct ApplySpace(HashMap<PathBuf, u64>);

impl ApplySpace {
    pub(crate) fn check(&mut self, parent: &Path, path: &Path, bytes: u64) -> Result<()> {
        let volume = volume_key(parent)?;
        let space = fs2::statvfs(parent)?;
        let block = space.allocation_granularity().max(1);
        let needed = bytes.div_ceil(block).saturating_mul(block);
        let reserved = self.0.entry(volume).or_default();
        let available = space.available_space().saturating_sub(*reserved);
        ensure!(
            needed <= available,
            "Not enough temporary space to safely rewrite {}: need {needed} bytes, {available} bytes available. Free space and retry.",
            visible_path(path)
        );
        *reserved += needed;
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
    budget: ScratchBudget,
    key: PathBuf,
    path: PathBuf,
    bytes: u64,
}

impl Reservation {
    fn grow(&mut self, amount: u64) -> io::Result<()> {
        let mut volumes = self.budget.0.lock().expect("scratch budget lock");
        let volume = volumes
            .get_mut(&self.key)
            .expect("registered scratch volume");
        volume.reserve(amount, &self.path)?;
        self.bytes += amount;
        Ok(())
    }

    fn release(&mut self, amount: u64) {
        let mut volumes = self.budget.0.lock().expect("scratch budget lock");
        volumes
            .get_mut(&self.key)
            .expect("registered scratch volume")
            .used -= amount;
        self.bytes -= amount;
    }
}

impl Drop for Reservation {
    fn drop(&mut self) {
        self.release(self.bytes);
    }
}

pub(crate) struct ScratchFile {
    file: File,
    path: path_policy::ScratchPath,
    reservation: Reservation,
    block: u64,
    length: u64,
}

impl ScratchFile {
    pub(crate) fn new(parent: &Path, budget: &ScratchBudget) -> Result<Self> {
        Self::new_bound(parent, budget, None)
    }

    pub(crate) fn new_bound(
        parent: &Path,
        budget: &ScratchBudget,
        expected: Option<FileIdentity>,
    ) -> Result<Self> {
        let parent = if parent.as_os_str().is_empty() {
            Path::new(".")
        } else {
            parent
        };
        Self::reserve_then_create(parent, budget, || {
            path_policy::ScratchPath::create(parent, expected)
        })
    }

    fn reserve_then_create(
        parent: &Path,
        budget: &ScratchBudget,
        create: impl FnOnce() -> Result<(File, path_policy::ScratchPath)>,
    ) -> Result<Self> {
        let key = volume_key(parent)?;
        let block = {
            let mut volumes = budget.0.lock().expect("scratch budget lock");
            volume(&mut volumes, key.clone(), parent)?.block
        };
        let mut reservation = Reservation {
            budget: budget.clone(),
            key,
            path: parent.into(),
            bytes: 0,
        };
        reservation.grow(block)?;
        let (file, path) = create()
            .with_context(|| format!("Cannot create temporary file in {}", visible_path(parent)))?;
        Ok(Self {
            file,
            path,
            reservation,
            block,
            length: 0,
        })
    }

    fn allocation(&self, bytes: u64) -> u64 {
        bytes.div_ceil(self.block).saturating_mul(self.block)
    }

    // A buffered writer with its own descriptor can grow this file later.
    pub(crate) fn reserve_through(&mut self, length: u64) -> io::Result<()> {
        let length = length.max(self.length);
        self.reservation
            .grow(self.allocation(length) - self.allocation(self.length))?;
        self.length = length;
        Ok(())
    }

    #[allow(dead_code, reason = "used by the CLI build of this module")]
    pub(crate) fn set_len(&mut self, length: u64) -> io::Result<()> {
        let old = self.allocation(self.length);
        let new = self.allocation(length);
        self.reservation.grow(new.saturating_sub(old))?;
        if let Err(error) = self.file.set_len(length) {
            self.reservation.release(new.saturating_sub(old));
            return Err(error);
        }
        self.reservation.release(old.saturating_sub(new));
        self.length = length;
        Ok(())
    }

    pub(crate) fn seal(mut self) -> Result<ClosedScratch> {
        let hash = hash_file(&mut self.file)?;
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

impl Read for ScratchFile {
    fn read(&mut self, bytes: &mut [u8]) -> io::Result<usize> {
        self.file.read(bytes)
    }
}

impl Seek for ScratchFile {
    fn seek(&mut self, position: SeekFrom) -> io::Result<u64> {
        self.file.seek(position)
    }
}

impl Write for ScratchFile {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        let position = self.file.stream_position()?;
        let old = self.allocation(self.length);
        let planned = self.allocation(self.length.max(position.saturating_add(bytes.len() as u64)));
        self.reservation.grow(planned - old)?;
        let result = self.file.write(bytes);
        if let Ok(written) = result
            && written > 0
        {
            self.length = self.length.max(position.saturating_add(written as u64));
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

    fn flush(&mut self) -> io::Result<()> {
        self.file.flush()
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
            ensure!(
                hash_file(&mut file)? == self.hash,
                "Temporary file content changed"
            );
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

    pub(crate) fn len(&self) -> u64 {
        self.length
    }

    pub(crate) fn persist(
        self,
        permissions: std::fs::Permissions,
        directory: &File,
        path: &Path,
    ) -> Result<()> {
        self.path.persist(permissions, directory, path, |file| {
            ensure!(
                hash_file(file)? == self.hash,
                "Temporary file content changed"
            );
            Ok(())
        })
    }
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
    fn rewrite_directories_reuse_a_parent_and_share_the_volume_budget() {
        let root = tempfile::tempdir().unwrap();
        let other_parent = root.path().join("other");
        fs::create_dir(&other_parent).unwrap();
        let budget = ScratchBudget::default();
        let first = budget.rewrite_directory(root.path(), None).unwrap();
        let key = volume_key(root.path()).unwrap();
        {
            let mut volumes = budget.0.lock().unwrap();
            let volume = volumes.get_mut(&key).unwrap();
            assert_eq!(volume.used, volume.block);
            volume.limit = volume.block;
        }

        let same = budget.rewrite_directory(root.path(), None).unwrap();
        assert!(Arc::ptr_eq(&first, &same));
        let error = budget.rewrite_directory(&other_parent, None).err().unwrap();
        assert!(error.to_string().contains("0 bytes available"));
        let first_path = first.path().to_owned();
        drop(first);
        assert!(first_path.exists());
        drop(same);
        assert!(!first_path.exists());

        let other = budget.rewrite_directory(&other_parent, None).unwrap();
        assert_eq!(
            other.path().parent().unwrap(),
            other_parent.canonicalize().unwrap()
        );
    }

    #[test]
    fn scratch_budget_charges_completed_files_and_releases_capacity() {
        let dir = tempfile::tempdir().unwrap();
        let budget = ScratchBudget::default();
        let mut first = ScratchFile::new(dir.path(), &budget).unwrap();
        let block = first.block;
        let key = volume_key(dir.path()).unwrap();
        budget.0.lock().unwrap().get_mut(&key).unwrap().limit = 3 * block;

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
        let permissions = fs::metadata(&destination).unwrap().permissions();
        let parent = path_policy::open_output_parent(&destination).unwrap();
        let error = replaced
            .persist(permissions, &parent, &destination)
            .unwrap_err();
        assert!(format!("{error:#}").contains("was replaced"));
        assert_eq!(fs::read(destination).unwrap(), b"original");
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
