use crate::terminal_text::visible_path;
use anyhow::{Context, Result, ensure};
use std::ffi::OsStr;
use std::fmt;
use std::fs::{self, DirBuilder, File, Metadata, OpenOptions};
use std::io::ErrorKind;
use std::path::{Component, Path, PathBuf};

#[derive(Debug)]
pub(crate) struct ScriptOutputContext {
    operation: &'static str,
    path: PathBuf,
}

impl ScriptOutputContext {
    pub(crate) fn new(operation: &'static str, path: &Path) -> Self {
        Self {
            operation,
            path: path.to_owned(),
        }
    }
}

impl fmt::Display for ScriptOutputContext {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            formatter,
            "Cannot {} script output {}",
            self.operation,
            visible_path(&self.path)
        )
    }
}

pub(crate) fn reject_parent_traversal(path: &Path) -> Result<()> {
    ensure!(
        !path
            .components()
            .any(|part| matches!(part, Component::ParentDir)),
        "Parent traversal is not allowed: {}",
        visible_path(path)
    );
    Ok(())
}

pub(crate) fn validate_directory(path: &Path) -> Result<()> {
    reject_parent_traversal(path)?;
    walk_directory(path, false)
}

pub(crate) fn create_directory(path: &Path) -> Result<()> {
    reject_parent_traversal(path)?;
    walk_directory(path, true)
}

pub(crate) fn create_private_directory(path: &Path) -> std::io::Result<()> {
    let mut builder = DirBuilder::new();
    builder.recursive(false);
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        builder.mode(0o700);
    }
    builder.create(path)
}

pub(crate) fn private_file_options() -> OpenOptions {
    let mut options = OpenOptions::new();
    options.write(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    options
}

pub(crate) fn open_private_output(path: &Path) -> Result<File> {
    validate_file(path)?;
    open_checked(path, private_file_options().create(true))
}

pub(crate) fn open_private_append(path: &Path) -> Result<File> {
    validate_file(path)?;
    let file = open_checked(path, private_file_options().append(true).create(true))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        ensure!(
            file.metadata()?.nlink() == 1,
            "Expected a log without hard links: {}",
            visible_path(path)
        );
    }
    #[cfg(windows)]
    ensure!(
        file_handle_info(&file)?.nNumberOfLinks == 1,
        "Expected a log without hard links: {}",
        visible_path(path)
    );
    Ok(file)
}

fn walk_directory(path: &Path, create_missing: bool) -> Result<()> {
    let mut current = PathBuf::new();
    for component in path.components() {
        current.push(component);
        // Windows drive/UNC prefixes are not directories by themselves.
        if matches!(component, Component::Prefix(_)) {
            continue;
        }
        let metadata = match fs::symlink_metadata(&current) {
            Err(error) if create_missing && error.kind() == ErrorKind::NotFound => {
                match create_private_directory(&current) {
                    Ok(()) => {}
                    Err(error) if error.kind() == ErrorKind::AlreadyExists => {}
                    Err(error) => {
                        return Err(error).with_context(|| {
                            format!("Cannot create directory: {}", visible_path(&current))
                        });
                    }
                }
                fs::symlink_metadata(&current)
            }
            result => result,
        }
        .with_context(|| format!("Cannot inspect directory: {}", visible_path(&current)))?;
        ensure!(
            metadata.is_dir() && !is_link(&metadata),
            "Expected a directory without symlinks: {}",
            visible_path(&current)
        );
    }
    Ok(())
}

pub(crate) fn resolve_system_directory_alias(path: &Path) -> PathBuf {
    // These macOS aliases live directly under the system root.
    #[cfg(target_os = "macos")]
    for (alias, target) in [("/var", "/private/var"), ("/tmp", "/private/tmp")] {
        if let Ok(rest) = path.strip_prefix(alias)
            && fs::read_link(alias).is_ok_and(|link| Path::new("/").join(link) == Path::new(target))
        {
            return Path::new(target).join(rest);
        }
    }
    path.to_owned()
}

/// Check each parent before looking up its child. A sticky directory owned
/// by root or the current user (such as /tmp) cannot replace a trusted child.
#[cfg(unix)]
pub(crate) fn trusted_store_path(path: &Path, create: bool) -> Result<bool> {
    reject_parent_traversal(path)?;
    let uid = effective_uid();
    let mut current = PathBuf::new();
    let mut components = path.components().peekable();
    while let Some(component) = components.next() {
        current.push(component);
        let metadata = match fs::symlink_metadata(&current) {
            Err(error) if error.kind() == ErrorKind::NotFound => {
                if !create {
                    return Ok(false);
                }
                match create_private_directory(&current) {
                    Ok(()) => {}
                    Err(error) if error.kind() == ErrorKind::AlreadyExists => {}
                    Err(error) => {
                        return Err(error).with_context(|| {
                            format!("Cannot create directory: {}", current.display())
                        });
                    }
                }
                fs::symlink_metadata(&current)
            }
            result => result,
        }
        .with_context(|| format!("Cannot inspect directory: {}", current.display()))?;

        ensure!(
            metadata.is_dir() && !is_link(&metadata),
            "Expected a directory without symlinks: {}",
            current.display()
        );
        // The last component is the store. Its owner and write access must
        // be exclusive even if the directory has the sticky bit.
        check_store_access(&current, &metadata, uid, components.peek().is_some())?;
    }
    Ok(true)
}

#[cfg(unix)]
fn effective_uid() -> u32 {
    // geteuid reads process credentials and has no pointer arguments.
    unsafe { libc::geteuid() }
}

#[cfg(unix)]
fn check_store_access(path: &Path, metadata: &Metadata, uid: u32, ancestor: bool) -> Result<()> {
    use std::os::unix::fs::MetadataExt;

    let owner = metadata.uid();
    let mode = metadata.mode() & 0o7777;
    ensure!(
        (owner == uid || (ancestor && owner == 0))
            && (mode & 0o022 == 0 || (ancestor && mode & 0o1000 != 0)),
        "Untrusted backup store path {} (owner UID {owner}, mode {mode:04o}, effective UID {uid}). Verify archive provenance, then move verified backups to a store you own with no group or other write access.",
        path.display()
    );
    #[cfg(target_os = "macos")]
    macos_store_acl::validate(path, metadata)?;
    Ok(())
}

#[cfg(target_os = "macos")]
mod macos_store_acl {
    use super::*;
    use std::os::fd::AsRawFd;
    use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
    use std::ptr;

    // Darwin's extended ACL can grant rights outside the Unix mode bits.
    const ACL_TYPE_EXTENDED: libc::c_uint = 0x100;
    const ACL_FIRST_ENTRY: libc::c_int = 0;
    const ACL_NEXT_ENTRY: libc::c_int = -1;
    const ACL_EXTENDED_ALLOW: libc::c_uint = 1;
    const ACL_EXTENDED_DENY: libc::c_uint = 2;
    // Read data, search/execute, read attributes, read extended attributes,
    // read security, and synchronize. Treat other grants as unsafe.
    const READ_ONLY: u64 = (1 << 1) | (1 << 3) | (1 << 7) | (1 << 9) | (1 << 11) | (1 << 20);

    type AclHandle = *mut libc::c_void;

    unsafe extern "C" {
        fn acl_get_fd_np(fd: libc::c_int, kind: libc::c_uint) -> AclHandle;
        fn acl_free(acl: AclHandle) -> libc::c_int;
        fn acl_get_entry(acl: AclHandle, index: libc::c_int, entry: *mut AclHandle) -> libc::c_int;
        fn acl_get_tag_type(entry: AclHandle, tag: *mut libc::c_uint) -> libc::c_int;
        fn acl_get_permset_mask_np(entry: AclHandle, mask: *mut u64) -> libc::c_int;
    }

    struct Acl(AclHandle);

    impl Drop for Acl {
        fn drop(&mut self) {
            // SAFETY: this is the owned handle returned by acl_get_fd_np.
            unsafe { acl_free(self.0) };
        }
    }

    pub(super) fn validate(path: &Path, expected: &Metadata) -> Result<()> {
        verify(path, expected).with_context(|| format!(
            "Cannot trust the backup store ACL at {}. Verify archive provenance and use a protected local store.",
            path.display()
        ))
    }

    fn verify(path: &Path, expected: &Metadata) -> Result<()> {
        let file = OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
            .open(path)?;
        inspect(&file)?;
        // An ACL can allow deletion even under a mode-protected parent.
        // Confirm the directory entry still names the inspected inode.
        let current = fs::symlink_metadata(path)?;
        let opened = file.metadata()?;
        ensure!(
            (opened.dev(), opened.ino()) == (expected.dev(), expected.ino())
                && (current.dev(), current.ino()) == (opened.dev(), opened.ino())
                && (opened.uid(), opened.mode()) == (expected.uid(), expected.mode()),
            "Backup store entry changed during ACL verification"
        );
        Ok(())
    }

    fn inspect(file: &File) -> Result<()> {
        // SAFETY: the borrowed descriptor is live and we own the returned ACL.
        let handle = unsafe { acl_get_fd_np(file.as_raw_fd(), ACL_TYPE_EXTENDED) };
        if handle.is_null() {
            let error = std::io::Error::last_os_error();
            // Darwin uses ENOENT when the object has no extended ACL.
            return if error.raw_os_error() == Some(libc::ENOENT) {
                Ok(())
            } else {
                Err(error.into())
            };
        }

        let acl = Acl(handle);
        let mut index = ACL_FIRST_ENTRY;
        loop {
            let mut entry = ptr::null_mut();
            // SAFETY: acl remains live while its entries are borrowed.
            if unsafe { acl_get_entry(acl.0, index, &mut entry) } != 0 {
                let error = std::io::Error::last_os_error();
                // Darwin returns EINVAL when the iterator reaches the end.
                return if error.raw_os_error() == Some(libc::EINVAL) {
                    Ok(())
                } else {
                    Err(error.into())
                };
            }
            index = ACL_NEXT_ENTRY;
            let mut tag = 0;
            let mut mask = 0;
            // SAFETY: entry belongs to the live ACL and both out pointers are valid.
            if unsafe {
                acl_get_tag_type(entry, &mut tag) != 0
                    || acl_get_permset_mask_np(entry, &mut mask) != 0
            } {
                return Err(std::io::Error::last_os_error().into());
            }
            ensure!(
                tag == ACL_EXTENDED_DENY || (tag == ACL_EXTENDED_ALLOW && mask & !READ_ONLY == 0),
                "Extended ACL grants write access or has an unknown entry type"
            );
        }
    }
}

#[cfg(unix)]
pub(crate) fn validate_config_access(path: &Path, metadata: &Metadata) -> Result<()> {
    check_store_access(path, metadata, effective_uid(), false)
}

#[cfg(unix)]
pub(crate) fn validate_store_contents(path: &Path) -> Result<()> {
    let uid = effective_uid();
    let mut directories = vec![path.to_path_buf()];
    while let Some(directory) = directories.pop() {
        let listing = match fs::read_dir(directory) {
            Ok(listing) => listing,
            // A concurrent SedX process may retire a snapshot before we lock.
            Err(error) if error.kind() == ErrorKind::NotFound => continue,
            Err(error) => return Err(error.into()),
        };
        for entry in listing {
            let path = entry?.path();
            let metadata = match fs::symlink_metadata(&path) {
                Ok(metadata) => metadata,
                Err(error) if error.kind() == ErrorKind::NotFound => continue,
                Err(error) => return Err(error.into()),
            };
            if is_link(&metadata) {
                anyhow::bail!(
                    "Expected a file without symlinks or a directory without symlinks in backup store: {}",
                    path.display()
                );
            }
            ensure!(
                metadata.is_dir() || metadata.is_file(),
                "Expected a regular file or directory in backup store: {}",
                path.display()
            );
            check_store_access(&path, &metadata, uid, false)?;
            if metadata.is_dir() {
                directories.push(path);
            }
        }
    }
    Ok(())
}

pub(crate) fn validate_file(path: &Path) -> Result<Option<Metadata>> {
    let parent = path.parent().context("File path must have a parent")?;
    validate_directory(parent)?;
    inspect_file(path)
}

// User operands may include "..". Walk in order so link/../file cannot hide a link.
// Archive paths keep their stricter traversal rules above.
pub(crate) fn validate_operand(path: &Path) -> Result<Option<Metadata>> {
    let parent = path.parent().context("Expected a file path")?;
    if let Err(error) = walk_directory(parent, false) {
        if error
            .downcast_ref::<std::io::Error>()
            .is_some_and(|e| e.kind() == ErrorKind::NotFound)
        {
            return Ok(None);
        }
        return Err(error);
    }
    inspect_file(path)
}

pub(crate) fn validate_script(commands: &[crate::command::Command]) -> Result<()> {
    use crate::command::Command;
    for command in commands {
        match command {
            Command::Group { commands, .. } => validate_script(commands)?,
            Command::ReadLine { filename, .. } => {
                read_line_source_or_absent(validate_operand(Path::new(filename)))?;
            }
            Command::ReadFile { filename, .. } => {
                validate_operand(Path::new(filename))?;
            }
            command if let Some(filename) = command.output_filename() => {
                let path = Path::new(filename);
                validate_operand(path)
                    .with_context(|| ScriptOutputContext::new("prepare", path))?;
            }
            _ => {}
        }
    }
    Ok(())
}

fn inspect_file(path: &Path) -> Result<Option<Metadata>> {
    match fs::symlink_metadata(path) {
        Ok(metadata) => {
            ensure!(
                metadata.is_file() && !is_link(&metadata),
                "Expected a regular file without symlinks: {}",
                visible_path(path)
            );
            Ok(Some(metadata))
        }
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(None),
        Err(error) => {
            Err(error).with_context(|| format!("Cannot inspect file: {}", visible_path(path)))
        }
    }
}

pub(crate) fn open_regular_file(path: &Path) -> Result<File> {
    ensure!(
        validate_file(path)?.is_some(),
        "Backup file missing: {}",
        visible_path(path)
    );
    open_checked(path, OpenOptions::new().read(true))
}

pub(crate) fn open_input(path: &Path) -> Result<File> {
    open_input_with(path, OpenOptions::new().read(true))
}

#[allow(dead_code, reason = "used by the CLI build of this module")]
pub(crate) fn resolve_readable_operand(path: &Path) -> Result<(PathBuf, Metadata)> {
    let file = open_input(path)?;
    let resolved = fs::canonicalize(path)?;
    let metadata = file.metadata()?;
    Ok((resolved, metadata))
}

pub(crate) fn open_for_setting_permissions(path: &Path) -> Result<File> {
    let mut options = OpenOptions::new();
    options.read(true);
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        use windows_sys::Win32::{
            Foundation::GENERIC_READ, Storage::FileSystem::FILE_WRITE_ATTRIBUTES,
        };
        options.access_mode(GENERIC_READ | FILE_WRITE_ATTRIBUTES);
    }
    open_input_with(path, &mut options)
}

fn open_input_with(path: &Path, options: &mut OpenOptions) -> Result<File> {
    ensure!(
        validate_operand(path)?.is_some(),
        "File not found: {}",
        visible_path(path)
    );
    open_checked(path, options)
}

pub(crate) fn open_edit_target(path: &Path) -> Result<File> {
    ensure!(
        validate_operand(path)?.is_some(),
        "File not found: {}",
        visible_path(path)
    );
    open_checked(path, OpenOptions::new().read(true).write(true))
}

pub(crate) fn open_read_line_source(path: &Path) -> Result<Option<File>> {
    if read_line_source_or_absent(validate_operand(path))?.is_none() {
        return Ok(None);
    }
    read_line_source_or_absent(open_checked(path, OpenOptions::new().read(true)).map(Some))
}

fn read_line_source_or_absent<T>(result: Result<Option<T>>) -> Result<Option<T>> {
    // GNU sed prepares R in script order and leaves an inaccessible source empty.
    // Path-policy violations still fail validation.
    match result {
        Err(error)
            if error.downcast_ref::<std::io::Error>().is_some_and(|error| {
                matches!(
                    error.kind(),
                    ErrorKind::NotFound | ErrorKind::PermissionDenied
                )
            }) =>
        {
            Ok(None)
        }
        result => result,
    }
}

// Resolve a file location without requiring the final component to exist.
pub(crate) fn file_location(path: &Path) -> Result<Option<PathBuf>> {
    let Some(name) = literal_file_name(path) else {
        return Ok(None);
    };
    let parent = path.parent().context("Expected a file path")?;
    let parent = if parent.as_os_str().is_empty() {
        Path::new(".")
    } else {
        parent
    };
    match fs::canonicalize(parent) {
        Ok(parent) => Ok(Some(parent.join(name))),
        // A write cannot create the file while its parent is missing.
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error)
            .with_context(|| format!("Cannot resolve directory: {}", visible_path(parent))),
    }
}

pub(crate) fn open_output(path: &Path, create: bool) -> Result<File> {
    let file = open_untruncated_output(path, create)?;
    truncate_output(&file, path)?;
    Ok(file)
}

pub(crate) fn open_untruncated_output(path: &Path, create: bool) -> Result<File> {
    validate_operand(path)?;
    open_checked(path, OpenOptions::new().write(true).create(create))
}

pub(crate) fn probe_output_parent(path: &Path) -> Result<()> {
    let parent = output_parent(path);
    walk_directory(parent, false)?;
    tempfile::NamedTempFile::new_in(parent)
        .with_context(|| format!("Cannot create script output: {}", visible_path(path)))?
        .close()
        .with_context(|| format!("Cannot remove output probe for {}", visible_path(path)))
}

pub(crate) fn open_output_parent(path: &Path) -> Result<File> {
    literal_file_name(path)
        .with_context(|| format!("Expected a file name: {}", visible_path(path)))?;
    let parent = output_parent(path);
    // Script paths can traverse an existing directory with "..". Check each
    // component in order, as for other operands, before opening the directory.
    walk_directory(parent, false)?;
    let mut options = OpenOptions::new();
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        #[cfg(target_os = "linux")]
        let access = libc::O_PATH;
        #[cfg(target_vendor = "apple")]
        let access = libc::O_SEARCH;
        #[cfg(not(any(target_os = "linux", target_vendor = "apple")))]
        let access = 0;
        options
            .read(true)
            .custom_flags(access | libc::O_DIRECTORY | libc::O_NOFOLLOW);
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        use windows_sys::Win32::Storage::FileSystem::{
            FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT, FILE_READ_ATTRIBUTES,
            FILE_TRAVERSE,
        };
        options
            .access_mode(FILE_READ_ATTRIBUTES | FILE_TRAVERSE)
            .custom_flags(FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT);
    }
    let directory = options.open(parent).with_context(|| {
        format!(
            "Cannot open script output directory: {}",
            visible_path(parent)
        )
    })?;
    let metadata = directory.metadata()?;
    ensure!(
        metadata.is_dir() && !is_link(&metadata),
        "Expected a directory without symlinks: {}",
        visible_path(parent)
    );
    Ok(directory)
}

pub(crate) fn create_output_in(directory: &File, path: &Path) -> Result<File> {
    let name = literal_file_name(path)
        .with_context(|| format!("Expected a file name: {}", visible_path(path)))?;
    create_output_relative(directory, name)
        .with_context(|| format!("Cannot create script output: {}", visible_path(path)))
}

fn literal_file_name(path: &Path) -> Option<&OsStr> {
    let name = path.file_name()?;
    // Path::file_name ignores a trailing separator or "/.". Opening that
    // shortened name relative to a directory would create a different file.
    path.as_os_str()
        .as_encoded_bytes()
        .ends_with(name.as_encoded_bytes())
        .then_some(name)
}

#[cfg(unix)]
fn create_output_relative(directory: &File, name: &OsStr) -> std::io::Result<File> {
    use std::ffi::CString;
    use std::os::fd::{AsRawFd, FromRawFd};
    use std::os::unix::ffi::OsStrExt;
    let name = CString::new(name.as_bytes())?;
    let flags = libc::O_WRONLY | libc::O_CREAT | libc::O_EXCL | libc::O_NOFOLLOW | libc::O_CLOEXEC;
    // The fd is borrowed, the name is a single NUL-terminated component, and
    // the mode is supplied as required by O_CREAT. The OS applies the umask.
    let fd = unsafe { libc::openat(directory.as_raw_fd(), name.as_ptr(), flags, 0o666) };
    if fd < 0 {
        return Err(std::io::Error::last_os_error());
    }
    // openat returned a new descriptor owned by this call.
    Ok(unsafe { File::from_raw_fd(fd) })
}

#[cfg(windows)]
fn create_output_relative(directory: &File, name: &OsStr) -> std::io::Result<File> {
    use std::os::windows::{
        ffi::OsStrExt,
        io::{AsRawHandle, FromRawHandle},
    };
    use std::ptr::{null, null_mut};
    use windows_sys::{
        Wdk::{
            Foundation::OBJECT_ATTRIBUTES,
            Storage::FileSystem::{
                FILE_CREATE, FILE_NON_DIRECTORY_FILE, FILE_SYNCHRONOUS_IO_NONALERT, NtCreateFile,
            },
        },
        Win32::{
            Foundation::{
                HANDLE, OBJ_CASE_INSENSITIVE, OBJ_DONT_REPARSE, RtlNtStatusToDosError,
                UNICODE_STRING,
            },
            Storage::FileSystem::{
                FILE_ATTRIBUTE_NORMAL, FILE_GENERIC_WRITE, FILE_SHARE_DELETE, FILE_SHARE_READ,
                FILE_SHARE_WRITE,
            },
            System::IO::IO_STATUS_BLOCK,
        },
    };
    let mut name: Vec<_> = name.encode_wide().collect();
    // Accept a single ordinary file name, excluding alternate stream syntax.
    if name
        .iter()
        .any(|&unit| unit == 0 || unit == u16::from(b':'))
    {
        return Err(std::io::Error::new(
            ErrorKind::InvalidInput,
            "Invalid script output name",
        ));
    }
    let length = u16::try_from(name.len() * size_of::<u16>())
        .map_err(|error| std::io::Error::new(ErrorKind::InvalidInput, error))?;
    let name = UNICODE_STRING {
        Length: length,
        MaximumLength: length,
        Buffer: name.as_mut_ptr(),
    };
    let attributes = OBJECT_ATTRIBUTES {
        Length: size_of::<OBJECT_ATTRIBUTES>() as u32,
        RootDirectory: directory.as_raw_handle(),
        ObjectName: &name,
        Attributes: OBJ_CASE_INSENSITIVE | OBJ_DONT_REPARSE,
        ..Default::default()
    };
    let mut handle: HANDLE = null_mut();
    let mut status_block = IO_STATUS_BLOCK::default();
    // The directory, name buffer and attribute structure outlive the call.
    // The output slots are writable and the optional inputs are absent.
    let status = unsafe {
        NtCreateFile(
            &mut handle,
            FILE_GENERIC_WRITE,
            &attributes,
            &mut status_block,
            null(),
            FILE_ATTRIBUTE_NORMAL,
            FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
            FILE_CREATE,
            FILE_NON_DIRECTORY_FILE | FILE_SYNCHRONOUS_IO_NONALERT,
            null(),
            0,
        )
    };
    if status < 0 {
        // The conversion accepts any NTSTATUS returned by NtCreateFile.
        return Err(std::io::Error::from_raw_os_error(
            unsafe { RtlNtStatusToDosError(status) } as i32,
        ));
    }
    // On success the call transfers ownership of the new file handle.
    Ok(unsafe { File::from_raw_handle(handle) })
}

fn output_parent(path: &Path) -> &Path {
    path.parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."))
}

pub(crate) fn truncate_output(file: &File, path: &Path) -> Result<()> {
    // Verify the opened object before truncating, including on Windows.
    file.set_len(0)
        .with_context(|| format!("Cannot truncate {}", visible_path(path)))
}

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) struct FileIdentity(u64, u64);

#[cfg(unix)]
#[allow(dead_code, reason = "used by the CLI build of this module")]
pub(crate) fn operand_identity(_path: &Path, metadata: &Metadata) -> Result<FileIdentity> {
    use std::os::unix::fs::MetadataExt;
    Ok(FileIdentity(metadata.dev(), metadata.ino()))
}

#[cfg(windows)]
#[allow(dead_code, reason = "used by the CLI build of this module")]
pub(crate) fn operand_identity(path: &Path, _metadata: &Metadata) -> Result<FileIdentity> {
    FileIdentity::of(&open_input(path)?)
}

impl FileIdentity {
    #[cfg(windows)]
    pub(crate) fn volume(self) -> u64 {
        self.0
    }

    #[cfg(unix)]
    pub(crate) fn of(file: &File) -> Result<Self> {
        use std::os::unix::fs::MetadataExt;
        let metadata = file.metadata()?;
        Ok(Self(metadata.dev(), metadata.ino()))
    }

    #[cfg(windows)]
    pub(crate) fn of(file: &File) -> Result<Self> {
        let info = file_handle_info(file)?;
        let index = (u64::from(info.nFileIndexHigh) << 32) | u64::from(info.nFileIndexLow);
        Ok(Self(u64::from(info.dwVolumeSerialNumber), index))
    }
}

#[cfg(windows)]
fn file_handle_info(
    file: &File,
) -> Result<windows_sys::Win32::Storage::FileSystem::BY_HANDLE_FILE_INFORMATION> {
    use std::os::windows::io::AsRawHandle;
    use windows_sys::Win32::Storage::FileSystem::{
        BY_HANDLE_FILE_INFORMATION, GetFileInformationByHandle,
    };
    let mut info = BY_HANDLE_FILE_INFORMATION::default();
    // The borrowed handle and the writable information buffer are valid for the call.
    if unsafe { GetFileInformationByHandle(file.as_raw_handle(), &mut info) } == 0 {
        return Err(std::io::Error::last_os_error()).context("Cannot identify file");
    }
    Ok(info)
}

fn open_checked(path: &Path, options: &mut OpenOptions) -> Result<File> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        use windows_sys::Win32::Storage::FileSystem::FILE_FLAG_OPEN_REPARSE_POINT;
        options.custom_flags(FILE_FLAG_OPEN_REPARSE_POINT);
    }
    let file = options
        .open(path)
        .with_context(|| format!("Cannot open regular file: {}", visible_path(path)))?;
    let metadata = file.metadata()?;
    ensure!(
        metadata.is_file() && !is_link(&metadata),
        "Expected a regular file without symlinks: {}",
        visible_path(path)
    );
    Ok(file)
}

fn is_link(metadata: &Metadata) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        use windows_sys::Win32::Storage::FileSystem::FILE_ATTRIBUTE_REPARSE_POINT;
        metadata.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0
    }
    #[cfg(not(windows))]
    metadata.file_type().is_symlink()
}
