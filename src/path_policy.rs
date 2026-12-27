use crate::terminal_text::visible_path;
use anyhow::{Context, Result, ensure};
use std::collections::HashMap;
use std::ffi::OsStr;
use std::fmt;
use std::fs::{self, File, Metadata, OpenOptions};
use std::io::{self, ErrorKind};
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

pub(crate) fn create_directory(path: &Path) -> Result<()> {
    reject_parent_traversal(path)?;
    open_directory(path, true).map(drop)
}

pub(crate) fn open_private_output(path: &Path) -> Result<File> {
    reject_parent_traversal(path)?;
    open_operand(path, Access::Write, Some(0o600), "File not found")
}

pub(crate) fn open_private_append(path: &Path) -> Result<File> {
    reject_parent_traversal(path)?;
    let file = open_operand(path, Access::Append, Some(0o600), "File not found")?;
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

fn open_directory(path: &Path, create_missing: bool) -> Result<File> {
    open_directory_with(path, create_missing, |_, _, _| Ok(()))
}

fn open_directory_with(
    path: &Path,
    create_missing: bool,
    check: impl Fn(&Path, &File, bool) -> Result<()>,
) -> Result<File> {
    #[cfg(target_os = "macos")]
    let path = resolve_system_directory_alias(path);
    let mut components = path.components().peekable();
    let mut current = PathBuf::new();
    while matches!(
        components.peek(),
        Some(Component::Prefix(_) | Component::RootDir)
    ) {
        current.push(components.next().expect("peeked root component"));
    }
    let anchor_path = if current.as_os_str().is_empty() {
        Path::new(".")
    } else {
        &current
    };
    let mut directory = open_directory_anchor(anchor_path)?;
    check(anchor_path, &directory, components.peek().is_some())?;
    let keep_ancestors = components
        .clone()
        .any(|component| component == Component::ParentDir);
    let mut ancestors = Vec::new();
    while let Some(component) = components.next() {
        current.push(component);
        match component {
            Component::CurDir => continue,
            Component::ParentDir => {
                directory = match ancestors.pop() {
                    #[cfg(unix)]
                    Some(identity) => {
                        // A moved child may now have a different parent.
                        let parent =
                            open_child_directory(&directory, OsStr::new(".."), &current, false)?;
                        ensure!(
                            FileIdentity::of(&parent)? == identity,
                            "Directory changed while resolving: {}",
                            visible_path(&current)
                        );
                        parent
                    }
                    // Windows handle-relative NT opens do not resolve ".." like openat.
                    #[cfg(windows)]
                    Some(parent) => parent,
                    None => open_child_directory(&directory, OsStr::new(".."), &current, false)?,
                };
            }
            Component::Normal(name) => {
                let child = open_child_directory(&directory, name, &current, create_missing)?;
                check(&current, &child, components.peek().is_some())?;
                if keep_ancestors {
                    #[cfg(unix)]
                    ancestors.push(FileIdentity::of(&directory)?);
                    #[cfg(windows)]
                    ancestors.push(directory);
                }
                directory = child;
            }
            _ => unreachable!("root components were consumed before walking"),
        }
    }
    Ok(directory)
}

fn open_child_directory(parent: &File, name: &OsStr, path: &Path, create: bool) -> Result<File> {
    let result = match open_relative(parent, name, Access::Directory, None) {
        Err(error) if create && error.kind() == ErrorKind::NotFound => {
            create_child_directory(parent, name)
                .with_context(|| format!("Cannot create directory: {}", visible_path(path)))?;
            open_relative(parent, name, Access::Directory, None)
        }
        result => result,
    };
    checked_directory(result, path)
}

fn checked_directory(result: std::io::Result<File>, path: &Path) -> Result<File> {
    let directory = result.with_context(|| {
        format!(
            "Expected a directory without symlinks: {}",
            visible_path(path)
        )
    })?;
    let metadata = directory.metadata()?;
    ensure!(
        metadata.is_dir() && !is_link(&metadata),
        "Expected a directory without symlinks: {}",
        visible_path(path)
    );
    Ok(directory)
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
    trusted_store_directory(path, create).map(|directory| directory.is_some())
}

#[cfg(unix)]
pub(crate) fn trusted_store_directory(path: &Path, create: bool) -> Result<Option<File>> {
    reject_parent_traversal(path)?;
    let uid = effective_uid();
    match open_directory_with(path, create, |path, file, ancestor| {
        check_open_store_access(path, file, uid, ancestor)
    }) {
        Err(error)
            if !create
                && error
                    .downcast_ref::<std::io::Error>()
                    .is_some_and(|e| e.kind() == ErrorKind::NotFound) =>
        {
            Ok(None)
        }
        result => result.map(Some),
    }
}

#[cfg(unix)]
fn effective_uid() -> u32 {
    // geteuid reads process credentials and has no pointer arguments.
    unsafe { libc::geteuid() }
}

#[cfg(unix)]
fn check_store_ownership(path: &Path, metadata: &Metadata, uid: u32, ancestor: bool) -> Result<()> {
    use std::os::unix::fs::MetadataExt;

    let owner = metadata.uid();
    let mode = metadata.mode() & 0o7777;
    ensure!(
        (owner == uid || (ancestor && owner == 0))
            && (mode & 0o022 == 0 || (ancestor && mode & 0o1000 != 0)),
        "Untrusted backup store path {} (owner UID {owner}, mode {mode:04o}, effective UID {uid}). Verify archive provenance, then move verified backups to a store you own with no group or other write access.",
        path.display()
    );
    Ok(())
}

#[cfg(unix)]
fn check_open_store_access(path: &Path, file: &File, uid: u32, ancestor: bool) -> Result<()> {
    check_store_ownership(path, &file.metadata()?, uid, ancestor)?;
    #[cfg(target_os = "macos")]
    macos_store_acl::inspect(file).with_context(|| format!(
        "Cannot trust the backup store ACL at {}. Verify archive provenance and use a protected local store.",
        visible_path(path)
    ))?;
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

    pub(super) fn inspect(file: &File) -> Result<()> {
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
    check_store_ownership(path, metadata, effective_uid(), false)?;
    #[cfg(target_os = "macos")]
    macos_store_acl::validate(path, metadata)?;
    Ok(())
}

#[cfg(unix)]
pub(crate) fn validate_store_contents(directory: &File, path: &Path) -> Result<()> {
    let uid = effective_uid();
    for name in directory_names(directory)? {
        let path = path.join(&name);
        let symlink_message = || {
            format!(
                "Expected a file without symlinks or a directory without symlinks in backup store: {}",
                visible_path(&path)
            )
        };
        let entry = match open_relative(directory, &name, Access::Inspect, None) {
            // O_NOFOLLOW can reject the link before we can inspect its metadata.
            Err(error) if error.raw_os_error() == Some(libc::ELOOP) => {
                return Err(error).with_context(symlink_message);
            }
            // Another SedX process may retire a snapshot before we lock.
            Err(error) if error.kind() == ErrorKind::NotFound => continue,
            result => result?,
        };
        let metadata = entry.metadata()?;
        ensure!(!is_link(&metadata), "{}", symlink_message());
        ensure!(
            metadata.is_dir() || metadata.is_file(),
            "Expected a regular file or directory in backup store: {}",
            path.display()
        );
        check_open_store_access(&path, &entry, uid, false)?;
        if metadata.is_dir() {
            validate_store_contents(&entry, &path)?;
        }
    }
    Ok(())
}

pub(crate) fn validate_file(path: &Path) -> Result<Option<Metadata>> {
    reject_parent_traversal(path)?;
    let directory = open_output_parent(path)?;
    inspect_output_in(&directory, path)?
        .map(|file| file.metadata().map_err(Into::into))
        .transpose()
}

// Walk user operands in order so link/../file cannot hide a link.
pub(crate) fn validate_operand(path: &Path) -> Result<Option<Metadata>> {
    optional_operand(path, Access::Inspect)?
        .map(|file| file.metadata().map_err(Into::into))
        .transpose()
}

pub(crate) fn inspect_operand_identity(path: &Path) -> Result<Option<FileIdentity>> {
    optional_operand(path, Access::Inspect)?
        .as_ref()
        .map(FileIdentity::of)
        .transpose()
}

#[derive(Default)]
pub(crate) struct ScriptParents(HashMap<String, Option<FileIdentity>>);

impl ScriptParents {
    fn capture(&mut self, commands: &[crate::command::Command]) -> Result<()> {
        use crate::command::Command;
        for command in commands {
            match command {
                Command::Group { commands, .. } => self.capture(commands)?,
                Command::ReadLine { filename, .. } | Command::ReadFile { filename, .. } => {
                    read_source_or_absent(self.capture_file(filename, true))?;
                }
                command if let Some(filename) = command.output_filename() => {
                    self.capture_file(filename, false).with_context(|| {
                        ScriptOutputContext::new("prepare", Path::new(filename))
                    })?;
                }
                _ => {}
            }
        }
        Ok(())
    }

    fn capture_file(&mut self, filename: &str, read_source: bool) -> Result<Option<()>> {
        let path = Path::new(filename);
        let directory = if self.0.contains_key(filename) {
            self.reopen_directory(filename, read_source)
        } else {
            open_file_parent(path, read_source)
        };
        let Some(directory) = optional_not_found(directory)? else {
            self.0.entry(filename.to_owned()).or_insert(None);
            return Ok(None);
        };
        inspect_output_in(&directory, path)?;
        self.0
            .insert(filename.to_owned(), Some(FileIdentity::of(&directory)?));
        Ok(Some(()))
    }

    pub(crate) fn directory(&self, filename: &str) -> Result<File> {
        self.reopen_directory(filename, false)
    }

    fn reopen_directory(&self, filename: &str, read_source: bool) -> Result<File> {
        let path = Path::new(filename);
        let directory = match open_file_parent(path, read_source) {
            Err(error) if matches!(self.0.get(filename), Some(Some(_))) => {
                anyhow::bail!(
                    "Cannot reopen script file parent for {}: {error:#}",
                    visible_path(path)
                );
            }
            result => result?,
        };
        if let Some(expected) = self.0.get(filename) {
            ensure!(
                Some(FileIdentity::of(&directory)?) == *expected,
                "Script file parent changed: {}",
                visible_path(path)
            );
        }
        Ok(directory)
    }

    pub(crate) fn read(&self, filename: &str, line_source: bool) -> Result<Option<File>> {
        let read = || {
            let Some(directory) = optional_not_found(self.reopen_directory(filename, true))? else {
                return Ok(None);
            };
            optional_file_in(&directory, Path::new(filename), Access::Read)
        };
        if line_source {
            read_source_or_absent(read())
        } else {
            read()
        }
    }

    pub(crate) fn verify(&self, commands: &[crate::command::Command]) -> Result<()> {
        Self(self.0.clone()).capture(commands)
    }
}

pub(crate) fn validate_script(commands: &[crate::command::Command]) -> Result<ScriptParents> {
    let mut parents = ScriptParents::default();
    parents.capture(commands)?;
    Ok(parents)
}

pub(crate) fn open_regular_file(path: &Path) -> Result<File> {
    reject_parent_traversal(path)?;
    open_operand(path, Access::Read, None, "Backup file missing")
}

pub(crate) fn open_input(path: &Path) -> Result<File> {
    open_operand(path, Access::Read, None, "File not found")
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) struct OperandBinding {
    pub(crate) parent: FileIdentity,
    pub(crate) file: FileIdentity,
}

fn operand_binding(directory: &File, file: &File) -> Result<OperandBinding> {
    Ok(OperandBinding {
        parent: FileIdentity::of(directory)?,
        file: FileIdentity::of(file)?,
    })
}

#[allow(dead_code, reason = "used by CLI file previews")]
pub(crate) fn open_bound_input(path: &Path, expected: Option<OperandBinding>) -> Result<File> {
    open_input_snapshot(path, expected).map(|(file, _)| file)
}

pub(crate) fn open_input_snapshot(
    path: &Path,
    expected: Option<OperandBinding>,
) -> Result<(File, OperandBinding)> {
    let directory = open_output_parent(path)?;
    let file = open_in(&directory, path, Access::Read)?;
    let binding = operand_binding(&directory, &file)?;
    ensure!(
        expected.is_none_or(|expected| binding == expected),
        "Input or its parent changed: {}",
        visible_path(path)
    );
    Ok((file, binding))
}

#[allow(dead_code, reason = "used by the CLI build of this module")]
pub(crate) fn resolve_operand(
    path: &Path,
    require_readable: bool,
) -> Result<Option<(PathBuf, OperandBinding, Metadata)>> {
    let open = || -> Result<_> {
        // Check a directory-shaped input before classifying it as invalid:
        // a missing component must follow the missing-input path below.
        let directory = open_file_parent(path, true)?;
        let access = if require_readable {
            Access::Read
        } else {
            Access::Inspect
        };
        let file = open_in(&directory, path, access)
            .with_context(|| format!("Cannot open input: {}", visible_path(path)))?;
        Ok((directory, file))
    };
    let (directory, file) = if require_readable {
        match open() {
            Err(error)
                if error
                    .downcast_ref::<std::io::Error>()
                    .is_some_and(|e| e.kind() == ErrorKind::NotFound) =>
            {
                return Err(error)
                    .with_context(|| format!("File not found: {}", visible_path(path)));
            }
            result => result?,
        }
    } else {
        let Some(opened) = optional_not_found(open())? else {
            return Ok(None);
        };
        opened
    };
    let binding = operand_binding(&directory, &file)?;
    let resolved = fs::canonicalize(path)
        .with_context(|| format!("Cannot resolve verified input: {}", visible_path(path)))?;
    let resolved_directory = open_output_parent(&resolved)?;
    let resolved_file = open_in(&resolved_directory, &resolved, Access::Inspect)?;
    ensure!(
        operand_binding(&resolved_directory, &resolved_file)? == binding,
        "File changed while resolving its path: {}",
        visible_path(path)
    );
    Ok(Some((resolved, binding, file.metadata()?)))
}

pub(crate) fn open_existing_output_in(directory: &File, path: &Path) -> Result<Option<File>> {
    optional_file_in(directory, path, Access::Write)
}

#[derive(Clone, Copy)]
enum Access {
    Directory,
    Inspect,
    Read,
    Write,
    Append,
    Probe,
    Edit,
    #[cfg(windows)]
    Temporary,
    #[cfg(windows)]
    Delete,
    #[cfg(windows)]
    Publish,
    #[cfg(windows)]
    DeleteDirectory,
}

fn optional_not_found<T>(result: Result<T>) -> Result<Option<T>> {
    match result {
        Ok(value) => Ok(Some(value)),
        Err(error)
            if error
                .downcast_ref::<std::io::Error>()
                .is_some_and(|e| e.kind() == ErrorKind::NotFound) =>
        {
            Ok(None)
        }
        Err(error) => Err(error),
    }
}

fn optional_operand(path: &Path, access: Access) -> Result<Option<File>> {
    optional_not_found(open_operand(path, access, None, "File not found"))
}

fn open_operand(
    path: &Path,
    access: Access,
    create_mode: Option<u32>,
    missing: &str,
) -> Result<File> {
    let directory = open_output_parent(path)?;
    open_operand_in(&directory, path, access, create_mode, missing)
}

fn open_operand_in(
    directory: &File,
    path: &Path,
    access: Access,
    create_mode: Option<u32>,
    missing: &str,
) -> Result<File> {
    let name = literal_file_name(path).expect("checked while opening parent");
    let file = match open_in(directory, path, access) {
        Err(error)
            if error
                .downcast_ref::<std::io::Error>()
                .is_some_and(|e| e.kind() == ErrorKind::NotFound) =>
        {
            if let Some(mode) = create_mode {
                return open_relative(directory, name, access, Some(mode))
                    .with_context(|| format!("Cannot create file: {}", visible_path(path)));
            }
            return Err(error).with_context(|| format!("{missing}: {}", visible_path(path)));
        }
        result => result?,
    };
    Ok(file)
}

fn open_in(directory: &File, path: &Path, access: Access) -> Result<File> {
    let name = literal_file_name(path)
        .with_context(|| format!("Expected a file name: {}", visible_path(path)))?;
    // Inspect the entry through the bound directory before opening it for I/O.
    let inspect = || open_relative(directory, name, Access::Inspect, None);
    let context = || {
        format!(
            "Expected a regular file without symlinks: {}",
            visible_path(path)
        )
    };
    let entry = inspect().with_context(context)?;
    let metadata = entry.metadata()?;
    ensure!(metadata.is_file() && !is_link(&metadata), "{}", context());
    if matches!(access, Access::Inspect) {
        return Ok(entry);
    }
    let file = open_relative(directory, name, access, None).with_context(context)?;
    let metadata = file.metadata()?;
    ensure!(metadata.is_file() && !is_link(&metadata), "{}", context());
    ensure!(
        FileIdentity::of(&entry)? == FileIdentity::of(&file)?,
        "File changed while opening: {}",
        visible_path(path)
    );
    Ok(file)
}

fn read_source_or_absent<T>(result: Result<Option<T>>) -> Result<Option<T>> {
    // GNU sed leaves inaccessible auxiliary read sources empty.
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
    let directory = match open_output_parent(path) {
        Ok(directory) => directory,
        Err(error)
            if error
                .downcast_ref::<std::io::Error>()
                .is_some_and(|e| e.kind() == ErrorKind::NotFound) =>
        {
            return Ok(None);
        }
        Err(error) => return Err(error),
    };
    output_location_in(&directory, path, name).map(Some)
}

fn output_location_in(directory: &File, path: &Path, name: &OsStr) -> Result<PathBuf> {
    let parent = output_parent(path);
    let absolute = fs::canonicalize(parent)
        .with_context(|| format!("Cannot resolve directory: {}", visible_path(parent)))?;
    ensure!(
        FileIdentity::of(directory)? == FileIdentity::of(&open_directory(&absolute, false)?)?,
        "Directory changed while resolving its path: {}",
        visible_path(parent)
    );
    Ok(absolute.join(name))
}

pub(crate) fn verified_output_location(directory: &File, path: &Path) -> Result<PathBuf> {
    let name = literal_file_name(path)
        .with_context(|| format!("Expected a file name: {}", visible_path(path)))?;
    output_location_in(directory, path, name)
}

pub(crate) fn inspect_output_in(directory: &File, path: &Path) -> Result<Option<File>> {
    optional_file_in(directory, path, Access::Inspect)
}

pub(crate) fn read_restore_file_in(
    directory: &File,
    path: &Path,
    write: bool,
) -> Result<Option<File>> {
    let access = if write { Access::Edit } else { Access::Read };
    optional_file_in(directory, path, access)
}

fn optional_file_in(directory: &File, path: &Path, access: Access) -> Result<Option<File>> {
    match open_in(directory, path, access) {
        Ok(file) => Ok(Some(file)),
        Err(error)
            if error
                .downcast_ref::<std::io::Error>()
                .is_some_and(|e| e.kind() == ErrorKind::NotFound) =>
        {
            Ok(None)
        }
        Err(error) => Err(error),
    }
}

pub(crate) fn create_restore_file_in(directory: &File, path: &Path) -> Result<File> {
    let name = literal_file_name(path)
        .with_context(|| format!("Expected a file name: {}", visible_path(path)))?;
    open_relative(directory, name, Access::Edit, Some(0o600)).map_err(Into::into)
}

pub(crate) fn directory_available_space(directory: &File) -> Result<u64> {
    #[cfg(unix)]
    {
        let stats = rustix::fs::fstatvfs(directory)?;
        Ok(stats.f_bavail.saturating_mul(stats.f_frsize))
    }
    #[cfg(windows)]
    {
        let _ = directory;
        Err(std::io::Error::from(std::io::ErrorKind::Unsupported).into())
    }
}

pub(crate) fn sync_open_directory(directory: &File) -> Result<()> {
    #[cfg(unix)]
    {
        use std::os::fd::{AsRawFd, FromRawFd};
        // Search-only descriptors cannot be synced. Reopen this same directory.
        let fd = unsafe {
            libc::openat(
                directory.as_raw_fd(),
                c".".as_ptr(),
                libc::O_RDONLY | libc::O_DIRECTORY | libc::O_CLOEXEC,
            )
        };
        if fd < 0 {
            return Err(std::io::Error::last_os_error().into());
        }
        // The returned descriptor is newly owned.
        unsafe { File::from_raw_fd(fd) }.sync_all()?;
    }
    #[cfg(windows)]
    let _ = directory;
    Ok(())
}

fn verify_scratch_parent(
    directory: &File,
    path: &Path,
    expected: Option<FileIdentity>,
) -> Result<()> {
    if let Some(expected) = expected {
        ensure!(
            FileIdentity::of(directory)? == expected,
            "Temporary file parent changed: {}",
            visible_path(output_parent(path))
        );
    }
    Ok(())
}

pub(crate) struct ScratchDirectory {
    path: PathBuf,
    binding: OperandBinding,
    parent: File,
}

impl ScratchDirectory {
    pub(crate) fn create_in(directory: File, parent: &Path) -> Result<Self> {
        let path = parent.join(format!(".sedx-rewrite-{}", uuid::Uuid::new_v4()));
        let name = literal_file_name(&path).context("Missing scratch directory name")?;
        #[cfg(unix)]
        let file = {
            make_child_directory(&directory, name)?;
            open_relative(&directory, name, Access::Directory, None)?
        };
        #[cfg(windows)]
        let file = open_relative(&directory, name, Access::DeleteDirectory, Some(0))?;
        let binding = operand_binding(&directory, &file)?;
        Ok(Self {
            path,
            binding,
            parent: directory,
        })
    }

    pub(crate) fn path(&self) -> &Path {
        &self.path
    }

    pub(crate) fn parent_identity(&self) -> FileIdentity {
        self.binding.parent
    }

    fn open(&self, access: Access) -> Result<File> {
        let name = literal_file_name(&self.path).context("Missing scratch directory name")?;
        let file = open_relative(&self.parent, name, access, None)?;
        let metadata = file.metadata()?;
        ensure!(
            metadata.is_dir()
                && !is_link(&metadata)
                && FileIdentity::of(&file)? == self.binding.file,
            "Temporary rewrite directory changed: {}",
            visible_path(&self.path)
        );
        Ok(file)
    }

    pub(crate) fn scratch_file(self: &std::sync::Arc<Self>) -> Result<(File, ScratchPath)> {
        let directory = self.open(Access::Directory)?;
        let path = self
            .path
            .join(format!(".sedx-scratch-{}", uuid::Uuid::new_v4()));
        ScratchPath::create_in(&directory, path, ScratchParent::Private(self.clone()))
    }

    fn remove(&self) -> Result<()> {
        #[cfg(unix)]
        {
            let _file = self.open(Access::Directory)?;
            let name = literal_file_name(&self.path).context("Missing scratch directory name")?;
            unlink_child(&self.parent, name, libc::AT_REMOVEDIR)?;
        }
        #[cfg(windows)]
        delete_windows_file(&self.open(Access::DeleteDirectory)?)?;
        Ok(())
    }
}

impl Drop for ScratchDirectory {
    fn drop(&mut self) {
        let _ = self.remove();
    }
}

enum ScratchParent {
    ByPath,
    Verified(File),
    Private(std::sync::Arc<ScratchDirectory>),
}

pub(crate) struct ScratchPath {
    path: PathBuf,
    binding: OperandBinding,
    cleanup: bool,
    parent: ScratchParent,
}

impl AsRef<Path> for ScratchPath {
    fn as_ref(&self) -> &Path {
        &self.path
    }
}

impl ScratchPath {
    pub(crate) fn create_private(parent: &Path, expected: FileIdentity) -> Result<(File, Self)> {
        let probe = parent.join(".sedx-rewrite");
        let directory = open_output_parent(&probe)?;
        verify_scratch_parent(&directory, &probe, Some(expected))?;
        let path = verified_output_location(&directory, &probe)?;
        let parent = path.parent().context("Missing scratch parent")?;
        std::sync::Arc::new(ScratchDirectory::create_in(directory, parent)?).scratch_file()
    }

    pub(crate) fn create(parent: &Path, expected: Option<FileIdentity>) -> Result<(File, Self)> {
        let path = resolve_system_directory_alias(parent)
            .join(format!(".sedx-scratch-{}", uuid::Uuid::new_v4()));
        let directory = open_output_parent(&path)?;
        verify_scratch_parent(&directory, &path, expected)?;
        let path = verified_output_location(&directory, &path)?;
        let (file, mut scratch) = Self::create_in(&directory, path, ScratchParent::ByPath)?;
        if expected.is_some() {
            scratch.parent = ScratchParent::Verified(directory);
        }
        Ok((file, scratch))
    }

    fn create_in(directory: &File, path: PathBuf, parent: ScratchParent) -> Result<(File, Self)> {
        let file = create_restore_file_in(directory, &path)?;
        let binding = operand_binding(directory, &file)?;
        let scratch = Self {
            binding,
            path,
            cleanup: true,
            parent,
        };
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;

            // Staged data must stay private and be reopenable under any umask.
            file.set_permissions(fs::Permissions::from_mode(0o600))
                .with_context(|| {
                    format!("Cannot set permissions on {}", visible_path(&scratch.path))
                })?;
        }
        Ok((file, scratch))
    }

    fn open_parent(&self) -> Result<File> {
        match &self.parent {
            ScratchParent::Private(directory) => directory.open(Access::Directory),
            ScratchParent::Verified(directory) => Ok(directory.try_clone()?),
            ScratchParent::ByPath => open_output_parent(&self.path),
        }
    }

    pub(crate) fn volume(&self) -> u64 {
        self.binding.parent.volume()
    }

    pub(crate) fn is_in_parent(&self, parent: FileIdentity) -> bool {
        matches!(&self.parent, ScratchParent::Private(directory) if directory.binding.parent == parent)
    }

    pub(crate) fn reopen(&self, write: bool) -> Result<File> {
        let directory = self.open_parent()?;
        let file = read_restore_file_in(&directory, &self.path, write)?
            .with_context(|| format!("Temporary file missing: {}", visible_path(&self.path)))?;
        ensure!(
            operand_binding(&directory, &file)? == self.binding,
            "Temporary file was replaced: {}",
            visible_path(&self.path)
        );
        Ok(file)
    }

    pub(crate) fn persist(
        mut self,
        original: File,
        directory: &File,
        target: &Path,
        verify_stage: impl FnOnce(&mut File) -> Result<()>,
        verify_original: impl FnMut(&File) -> Result<()>,
    ) -> Result<()> {
        let source = self.open_parent()?;
        #[cfg(unix)]
        let access = Access::Edit;
        #[cfg(windows)]
        let access = Access::Publish;
        let mut file = open_in(&source, &self.path, access)
            .with_context(|| format!("Cannot open prepared file: {}", visible_path(&self.path)))?;
        ensure!(
            operand_binding(&source, &file)? == self.binding,
            "Temporary file was replaced: {}",
            visible_path(&self.path)
        );
        verify_stage(&mut file)?;
        copy_rewrite_metadata(&original, &file)
            .with_context(|| format!("Cannot preserve metadata of {}", visible_path(target)))?;
        file.sync_all().with_context(|| {
            format!("Cannot sync prepared rewrite for {}", visible_path(target))
        })?;
        // Sync can take time. Check the source bytes after it finishes.
        let mut verify_original = verify_original;
        verify_original(&original)?;
        ensure!(
            FileIdentity::of(&open_in(directory, target, Access::Inspect)?)?
                == FileIdentity::of(&original)?,
            "{} changed before publication. Run sedx again.",
            visible_path(target)
        );
        #[cfg(unix)]
        let published = publish_file_checked_in(
            &source,
            directory,
            file,
            &self.path,
            target,
            || Ok(()),
            |displaced| {
                ensure!(
                    FileIdentity::of(displaced)? == FileIdentity::of(&original)?,
                    "{} changed before publication. Run sedx again.",
                    visible_path(target)
                );
                verify_original(displaced)
            },
        );
        #[cfg(windows)]
        let published = {
            // Windows may refuse to replace an open destination.
            drop(original);
            publish_file_in(&source, directory, &file, &self.path, target, true)
        };
        published
            .with_context(|| format!("Failed to persist temp file to {}", visible_path(target)))?;
        self.cleanup = false;
        Ok(())
    }

    fn remove(&self) -> Result<()> {
        let directory = self.open_parent()?;
        #[cfg(unix)]
        {
            use rustix::fs::{AtFlags, statat};
            use rustix::io::Errno;

            if FileIdentity::of(&directory)? != self.binding.parent {
                return Ok(());
            }
            let name = literal_file_name(&self.path).context("Expected a file name")?;
            // An error setting permissions can leave the file unreadable.
            match statat(&directory, name, AtFlags::SYMLINK_NOFOLLOW) {
                Ok(entry) => {
                    // Unix stat field widths vary by platform.
                    #[allow(clippy::unnecessary_cast)]
                    let identity = FileIdentity(entry.st_dev as u64, entry.st_ino as u64);
                    if identity != self.binding.file {
                        return Ok(());
                    }
                    unlink_child(&directory, name, 0)?;
                }
                Err(Errno::NOENT) => {}
                Err(error) => return Err(error.into()),
            }
        }
        #[cfg(windows)]
        if let Some(file) = open_restore_stage(&directory, &self.path)?
            && operand_binding(&directory, &file)? == self.binding
        {
            remove_file_in(&directory, &file, &self.path)?;
        }
        Ok(())
    }
}

pub(crate) fn create_scratch_spool(parent: &Path, expected: Option<FileIdentity>) -> Result<File> {
    let name = format!(".sedx-spool-{}", uuid::Uuid::new_v4());
    let path = resolve_system_directory_alias(parent).join(&name);
    let directory = open_output_parent(&path)?;
    verify_scratch_parent(&directory, &path, expected)?;
    #[cfg(unix)]
    {
        let name = OsStr::new(&name);
        let file = open_relative(&directory, name, Access::Edit, Some(0o600))?;
        // Remove the name before writing any data. The open handle owns the spool.
        unlink_owned_child(&directory, name, &file)
            .with_context(|| format!("Cannot unlink temporary spool: {}", visible_path(&path)))?;
        Ok(file)
    }
    #[cfg(windows)]
    {
        Ok(open_relative(
            &directory,
            OsStr::new(&name),
            Access::Temporary,
            Some(0o600),
        )?)
    }
}

fn copy_rewrite_metadata(original: &File, staged: &File) -> io::Result<()> {
    let source = original.metadata()?;
    #[cfg(unix)]
    {
        use std::os::fd::AsRawFd;
        use std::os::unix::fs::MetadataExt;

        let destination = staged.metadata()?;
        if (source.uid(), source.gid()) != (destination.uid(), destination.gid()) {
            // SAFETY: the descriptor refers to the open, verified scratch file.
            if unsafe { libc::fchown(staged.as_raw_fd(), source.uid(), source.gid()) } != 0 {
                return Err(io::Error::last_os_error());
            }
        }

        #[cfg(target_os = "linux")]
        {
            use crate::config::linux_acl;
            linux_acl::replace(staged, linux_acl::read(original)?.as_deref())?;
        }
        #[cfg(target_os = "macos")]
        {
            // SAFETY: both descriptors are live. Only the ACL is copied.
            if unsafe {
                libc::fcopyfile(
                    original.as_raw_fd(),
                    staged.as_raw_fd(),
                    std::ptr::null_mut(),
                    libc::COPYFILE_ACL,
                )
            } != 0
            {
                return Err(io::Error::last_os_error());
            }
        }
        // Ownership changes can clear special mode bits, so set the mode last.
        staged.set_permissions(source.permissions())?;
        if staged.metadata()?.mode() != source.mode() {
            return Err(io::Error::other(
                "Staged file mode differs from the original",
            ));
        }
    }
    #[cfg(windows)]
    {
        copy_windows_rewrite_security(original, staged)?;
        staged.set_permissions(source.permissions())?;
    }
    Ok(())
}

#[cfg(windows)]
fn copy_windows_rewrite_security(original: &File, staged: &File) -> io::Result<()> {
    use std::{
        os::windows::io::{AsRawHandle, FromRawHandle},
        ptr::null_mut,
    };
    use windows_sys::Win32::{
        Foundation::{INVALID_HANDLE_VALUE, LocalFree},
        Security::{
            ACL,
            Authorization::{GetSecurityInfo, SE_FILE_OBJECT, SetSecurityInfo},
            DACL_SECURITY_INFORMATION, EqualSid, GROUP_SECURITY_INFORMATION,
            GetSecurityDescriptorControl, OWNER_SECURITY_INFORMATION,
            PROTECTED_DACL_SECURITY_INFORMATION, PSECURITY_DESCRIPTOR, PSID, SE_DACL_PROTECTED,
            UNPROTECTED_DACL_SECURITY_INFORMATION,
        },
        Storage::FileSystem::{
            FILE_SHARE_DELETE, FILE_SHARE_READ, FILE_SHARE_WRITE, GetVolumeInformationByHandleW,
            ReOpenFile, WRITE_DAC, WRITE_OWNER,
        },
        System::SystemServices::FILE_PERSISTENT_ACLS,
    };

    let mut flags = 0;
    // SAFETY: the source handle is live and only filesystem flags are requested.
    if unsafe {
        GetVolumeInformationByHandleW(
            original.as_raw_handle(),
            null_mut(),
            0,
            null_mut(),
            null_mut(),
            &mut flags,
            null_mut(),
            0,
        )
    } == 0
    {
        return Err(io::Error::last_os_error());
    }
    if flags & FILE_PERSISTENT_ACLS == 0 {
        return Ok(());
    }

    struct Security {
        descriptor: PSECURITY_DESCRIPTOR,
        owner: PSID,
        group: PSID,
        dacl: *mut ACL,
    }

    impl Security {
        fn read(file: &File) -> io::Result<Self> {
            let mut value = Self {
                descriptor: null_mut(),
                owner: null_mut(),
                group: null_mut(),
                dacl: null_mut(),
            };
            // SAFETY: the file and output pointers are live. The returned descriptor owns the SIDs and ACL.
            let error = unsafe {
                GetSecurityInfo(
                    file.as_raw_handle(),
                    SE_FILE_OBJECT,
                    OWNER_SECURITY_INFORMATION
                        | GROUP_SECURITY_INFORMATION
                        | DACL_SECURITY_INFORMATION,
                    &mut value.owner,
                    &mut value.group,
                    &mut value.dacl,
                    null_mut(),
                    &mut value.descriptor,
                )
            };
            if error != 0 {
                return Err(io::Error::from_raw_os_error(error as i32));
            }
            Ok(value)
        }
    }

    impl Drop for Security {
        fn drop(&mut self) {
            // SAFETY: GetSecurityInfo allocates this descriptor with LocalAlloc.
            unsafe { LocalFree(self.descriptor) };
        }
    }

    let source = Security::read(original)?;
    let destination = Security::read(staged)?;
    let mut control = 0;
    let mut revision = 0;
    // SAFETY: both descriptors and their SIDs remain live until the call completes.
    unsafe {
        if GetSecurityDescriptorControl(source.descriptor, &mut control, &mut revision) == 0 {
            return Err(io::Error::last_os_error());
        }
        let protection = if control & SE_DACL_PROTECTED != 0 {
            PROTECTED_DACL_SECURITY_INFORMATION
        } else {
            UNPROTECTED_DACL_SECURITY_INFORMATION
        };
        let mut information = DACL_SECURITY_INFORMATION | protection;
        if EqualSid(source.owner, destination.owner) == 0 {
            information |= OWNER_SECURITY_INFORMATION;
        }
        if EqualSid(source.group, destination.group) == 0 {
            information |= GROUP_SECURITY_INFORMATION;
        }
        // An ordinary edit does not need WRITE_OWNER if the new file already
        // belongs to the same owner and group.
        let ownership_handle =
            if information & (OWNER_SECURITY_INFORMATION | GROUP_SECURITY_INFORMATION) != 0 {
                let handle = ReOpenFile(
                    staged.as_raw_handle(),
                    WRITE_DAC | WRITE_OWNER,
                    FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
                    0,
                );
                if handle == INVALID_HANDLE_VALUE {
                    return Err(io::Error::last_os_error());
                }
                Some(File::from_raw_handle(handle))
            } else {
                None
            };
        let error = SetSecurityInfo(
            ownership_handle.as_ref().unwrap_or(staged).as_raw_handle(),
            SE_FILE_OBJECT,
            information,
            source.owner,
            source.group,
            source.dacl,
            std::ptr::null(),
        );
        if error != 0 {
            return Err(io::Error::from_raw_os_error(error as i32));
        }
    }
    Ok(())
}

impl Drop for ScratchPath {
    fn drop(&mut self) {
        if self.cleanup {
            let _ = self.remove();
        }
    }
}

pub(crate) fn open_private_lock_in(directory: &File, path: &Path) -> Result<File> {
    if let Some(file) = open_existing_output_in(directory, path)? {
        return Ok(file);
    }
    let name = literal_file_name(path).context("Expected a lock file name")?;
    match open_relative(directory, name, Access::Write, Some(0o600)) {
        Err(error) if error.kind() == ErrorKind::AlreadyExists => {
            open_in(directory, path, Access::Write)
        }
        result => result.map_err(Into::into),
    }
}

pub(crate) fn entry_metadata_in(directory: &File, path: &Path) -> Result<Option<Metadata>> {
    let name = literal_file_name(path).context("Expected an entry name")?;
    match open_relative(directory, name, Access::Inspect, None) {
        Ok(file) => Ok(Some(file.metadata()?)),
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error.into()),
    }
}

pub(crate) fn directory_in(parent: &File, path: &Path) -> Result<Option<File>> {
    let name = literal_file_name(path).context("Expected a directory name")?;
    match open_relative(parent, name, Access::Directory, None) {
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(None),
        result => checked_directory(result, path).map(Some),
    }
}

pub(crate) fn retire_directory_in(
    parent: &File,
    archive: &File,
    path: &Path,
    retired: &Path,
) -> Result<()> {
    let name = literal_file_name(path).context("Expected an archive directory name")?;
    #[cfg(unix)]
    let access = Access::Directory;
    #[cfg(windows)]
    let access = Access::DeleteDirectory;
    let current = checked_directory(open_relative(parent, name, access, None), path)?;
    ensure!(
        FileIdentity::of(archive)? == FileIdentity::of(&current)?,
        "Backup archive changed: {}",
        visible_path(path)
    );
    publish_file_in(parent, parent, &current, path, retired, false)
}

pub(crate) fn remove_directory_tree_in(
    parent: &File,
    path: &Path,
    expected: Option<FileIdentity>,
) -> Result<()> {
    let name = literal_file_name(path).context("Expected a directory name")?;
    #[cfg(unix)]
    let access = Access::Directory;
    #[cfg(windows)]
    let access = Access::DeleteDirectory;
    let directory = checked_directory(open_relative(parent, name, access, None), path)?;
    let opened = FileIdentity::of(&directory)?;
    ensure!(
        expected.is_none_or(|expected| expected == opened),
        "Backup directory changed before cleanup: {}",
        visible_path(path)
    );
    for child in directory_names(&directory)? {
        let child_path = path.join(&child);
        let entry = open_relative(&directory, &child, Access::Inspect, None)?;
        let metadata = entry.metadata()?;
        ensure!(
            !is_link(&metadata),
            "Unexpected link in backup store: {}",
            visible_path(&child_path)
        );
        let expected = FileIdentity::of(&entry)?;
        drop(entry);
        if metadata.is_dir() {
            remove_directory_tree_in(&directory, &child_path, Some(expected))?;
        } else {
            clean_owned_stage(&directory, &child_path, expected)?;
        }
    }

    #[cfg(unix)]
    {
        let current =
            checked_directory(open_relative(parent, name, Access::Directory, None), path)?;
        ensure!(
            FileIdentity::of(&directory)? == FileIdentity::of(&current)?,
            "Backup directory changed during cleanup: {}",
            visible_path(path)
        );
        unlink_child(parent, name, libc::AT_REMOVEDIR)?;
    }
    #[cfg(windows)]
    delete_windows_file(&directory)?;
    Ok(())
}

#[cfg(unix)]
pub(crate) fn directory_names(directory: &File) -> Result<Vec<std::ffi::OsString>> {
    use rustix::fs::{Dir, Mode, OFlags, openat};
    use std::os::unix::ffi::OsStrExt;

    let readable = openat(
        directory,
        c".",
        OFlags::RDONLY | OFlags::DIRECTORY | OFlags::CLOEXEC,
        Mode::empty(),
    )?;
    let mut names = Vec::new();
    for entry in Dir::new(readable)? {
        let entry = entry?;
        let name = entry.file_name().to_bytes();
        if name != b"." && name != b".." {
            names.push(OsStr::from_bytes(name).to_owned());
        }
    }
    Ok(names)
}

#[cfg(windows)]
pub(crate) fn directory_names(_directory: &File) -> Result<Vec<std::ffi::OsString>> {
    // Backup stores require ownership and access checks, currently Unix-only.
    Err(std::io::Error::from(std::io::ErrorKind::Unsupported).into())
}

pub(crate) fn create_private_directory_in(parent: &File, path: &Path) -> Result<File> {
    let name = literal_file_name(path).context("Expected a directory name")?;
    #[cfg(unix)]
    let file = {
        make_child_directory(parent, name)?;
        open_relative(parent, name, Access::Directory, None)
    };
    #[cfg(windows)]
    let file = open_relative(parent, name, Access::DeleteDirectory, Some(0));
    checked_directory(file, path)
}

pub(crate) fn clean_owned_stage(
    directory: &File,
    path: &Path,
    expected: FileIdentity,
) -> Result<()> {
    if let Some(file) = open_restore_stage(directory, path)?
        && FileIdentity::of(&file)? == expected
    {
        remove_file_in(directory, &file, path)?;
    }
    Ok(())
}

pub(crate) fn clean_restore_stage(directory: &File, path: &Path) -> Result<()> {
    let Some(file) = open_restore_stage(directory, path)? else {
        return Ok(());
    };
    remove_file_in(directory, &file, path)
}

fn remove_file_in(directory: &File, file: &File, path: &Path) -> Result<()> {
    #[cfg(unix)]
    {
        let name = literal_file_name(path).context("Expected a file name")?;
        let _ = file;
        unlink_child(directory, name, 0)?;
    }
    #[cfg(windows)]
    {
        let _ = (directory, path);
        delete_windows_file(file)?;
    }
    Ok(())
}

#[cfg(windows)]
fn delete_windows_file(file: &File) -> Result<()> {
    use std::os::windows::io::AsRawHandle;
    use windows_sys::Win32::Storage::FileSystem::{
        FILE_DISPOSITION_INFO, FileDispositionInfo, SetFileInformationByHandle,
    };
    let disposition = FILE_DISPOSITION_INFO { DeleteFile: 1 };
    // The borrowed file handle has DELETE access and the input is valid.
    if unsafe {
        SetFileInformationByHandle(
            file.as_raw_handle(),
            FileDispositionInfo,
            std::ptr::from_ref(&disposition).cast(),
            size_of::<FILE_DISPOSITION_INFO>() as u32,
        )
    } == 0
    {
        return Err(std::io::Error::last_os_error().into());
    }
    Ok(())
}

pub(crate) fn open_restore_stage(directory: &File, path: &Path) -> Result<Option<File>> {
    #[cfg(unix)]
    let access = Access::Read;
    #[cfg(windows)]
    let access = Access::Delete;
    optional_file_in(directory, path, access)
}

pub(crate) fn publish_restore_file(
    directory: &File,
    file: &File,
    stage: &Path,
    target: &Path,
    replace: bool,
) -> Result<()> {
    publish_file_in(directory, directory, file, stage, target, replace)
}

pub(crate) fn publish_restore_file_checked(
    directory: &File,
    file: File,
    stage: &Path,
    target: &Path,
    verify_displaced: impl FnOnce(&File) -> Result<()>,
) -> Result<()> {
    publish_file_checked_in(
        directory,
        directory,
        file,
        stage,
        target,
        || Ok(()),
        verify_displaced,
    )
}

#[cfg(unix)]
fn exchange_file_in(source: &File, directory: &File, stage: &Path, target: &Path) -> Result<()> {
    use std::ffi::CString;
    use std::os::fd::AsRawFd;
    use std::os::unix::ffi::OsStrExt;

    let name = |path| -> Result<_> {
        Ok(CString::new(
            literal_file_name(path)
                .context("Expected a file name")?
                .as_bytes(),
        )?)
    };
    let stage = name(stage)?;
    let target = name(target)?;
    #[cfg(target_os = "linux")]
    let result = unsafe {
        libc::syscall(
            libc::SYS_renameat2,
            source.as_raw_fd(),
            stage.as_ptr(),
            directory.as_raw_fd(),
            target.as_ptr(),
            libc::RENAME_EXCHANGE,
        ) as libc::c_int
    };
    #[cfg(target_os = "macos")]
    let result = unsafe {
        libc::renameatx_np(
            source.as_raw_fd(),
            stage.as_ptr(),
            directory.as_raw_fd(),
            target.as_ptr(),
            libc::RENAME_SWAP,
        )
    };
    #[cfg(not(any(target_os = "linux", target_os = "macos")))]
    let result = {
        let _ = (source, directory, stage, target);
        -1
    };
    if result < 0 {
        #[cfg(not(any(target_os = "linux", target_os = "macos")))]
        return Err(std::io::Error::from(std::io::ErrorKind::Unsupported).into());
        #[cfg(any(target_os = "linux", target_os = "macos"))]
        return Err(std::io::Error::last_os_error().into());
    }
    Ok(())
}

#[cfg(unix)]
fn publish_file_checked_in(
    source: &File,
    directory: &File,
    _file: File,
    stage: &Path,
    target: &Path,
    before_exchange: impl FnOnce() -> Result<()>,
    verify_displaced: impl FnOnce(&File) -> Result<()>,
) -> Result<()> {
    before_exchange()?;
    exchange_file_in(source, directory, stage, target)?;
    let result = open_in(source, stage, Access::Read).and_then(|file| verify_displaced(&file));
    if let Err(error) = result {
        return match exchange_file_in(source, directory, stage, target) {
            Ok(()) => Err(error),
            Err(rollback) => Err(error.context(format!(
                "Cannot restore the displaced target after verification failed: {rollback}"
            ))),
        };
    }
    let displaced = open_in(source, stage, Access::Edit)?;
    remove_file_in(source, &displaced, stage)
}

#[cfg(windows)]
fn stable_publication_parent(path: &Path, expected: &File) -> Result<File> {
    use std::os::windows::fs::OpenOptionsExt;
    use windows_sys::Win32::Storage::FileSystem::{
        FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT, FILE_SHARE_READ, FILE_SHARE_WRITE,
    };

    let parent = path.parent().context("Missing publication parent")?;
    let directory = OpenOptions::new()
        .read(true)
        .custom_flags(FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT)
        .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE)
        .open(parent)?;
    ensure!(
        directory.metadata()?.is_dir()
            && FileIdentity::of(&directory)? == FileIdentity::of(expected)?,
        "Publication parent changed: {}",
        visible_path(parent)
    );
    Ok(directory)
}

#[cfg(windows)]
fn replace_file(target: &Path, replacement: &Path, backup: Option<&Path>) -> std::io::Result<()> {
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::Storage::FileSystem::ReplaceFileW;

    let wide = |path: &Path| {
        path.as_os_str()
            .encode_wide()
            .chain([0])
            .collect::<Vec<_>>()
    };
    let target = wide(target);
    let replacement = wide(replacement);
    let backup = backup.map(wide);
    let backup = backup
        .as_ref()
        .map_or(std::ptr::null(), |path| path.as_ptr());
    // The paths and optional backup buffer are live, NUL-terminated UTF-16.
    if unsafe {
        ReplaceFileW(
            target.as_ptr(),
            replacement.as_ptr(),
            backup,
            0,
            std::ptr::null(),
            std::ptr::null(),
        )
    } == 0
    {
        Err(std::io::Error::last_os_error())
    } else {
        Ok(())
    }
}

#[cfg(windows)]
fn displaced_publication_path(stage: &Path, target: &Path) -> PathBuf {
    let name = literal_file_name(stage).expect("checked stage name");
    let name = name.to_string_lossy();
    let suffix = name
        .strip_prefix(".sedx-restore-")
        .or_else(|| name.strip_prefix(".sedx-scratch-"))
        .unwrap_or(&name);
    target.with_file_name(format!(".sedx-displaced-{suffix}"))
}

#[cfg(windows)]
pub(crate) fn displaced_restore_path(stage: &Path, target: &Path) -> PathBuf {
    displaced_publication_path(stage, target)
}

#[cfg(windows)]
fn publish_file_checked_in(
    source: &File,
    directory: &File,
    file: File,
    stage: &Path,
    target: &Path,
    before_exchange: impl FnOnce() -> Result<()>,
    verify_displaced: impl FnOnce(&File) -> Result<()>,
) -> Result<()> {
    before_exchange()?;
    let stage_path = verified_output_location(source, stage)?;
    let target_path = verified_output_location(directory, target)?;
    let _source_parent = stable_publication_parent(&stage_path, source)?;
    let _target_parent = stable_publication_parent(&target_path, directory)?;
    let backup = displaced_publication_path(stage, target);
    let backup_path = verified_output_location(directory, &backup)?;
    ensure!(
        inspect_output_in(directory, &backup)?.is_none(),
        "Displaced target backup already exists: {}",
        visible_path(&backup)
    );
    // ReplaceFileW opens the replacement exclusively.
    drop(file);
    replace_file(&target_path, &stage_path, Some(&backup_path))?;

    let displaced = open_in(directory, &backup, Access::Read)?;
    if let Err(error) = verify_displaced(&displaced) {
        drop(displaced);
        return match replace_file(&target_path, &backup_path, None) {
            Ok(()) => Err(error),
            Err(rollback) => Err(error.context(format!(
                "Cannot restore the displaced target after verification failed: {rollback}. Original preserved at {}",
                visible_path(&backup)
            ))),
        };
    }
    drop(displaced);
    let displaced = open_in(directory, &backup, Access::Delete)?;
    remove_file_in(directory, &displaced, &backup)
}

pub(crate) fn open_edit_target_in(directory: &File, path: &Path) -> Result<File> {
    open_in(directory, path, Access::Edit)
}

#[cfg(unix)]
fn publish_file_in(
    source: &File,
    directory: &File,
    _file: &File,
    stage: &Path,
    target: &Path,
    replace: bool,
) -> Result<()> {
    use std::ffi::CString;
    use std::os::fd::AsRawFd;
    use std::os::unix::ffi::OsStrExt;

    let name = |path| -> Result<_> {
        Ok(CString::new(
            literal_file_name(path)
                .context("Expected a file name")?
                .as_bytes(),
        )?)
    };
    let stage = name(stage)?;
    let target = name(target)?;
    let source = source.as_raw_fd();
    let fd = directory.as_raw_fd();
    // Both directory descriptors and single-component names stay valid for each call.
    let result = if replace {
        unsafe { libc::renameat(source, stage.as_ptr(), fd, target.as_ptr()) }
    } else {
        #[cfg(target_os = "linux")]
        let result = unsafe {
            libc::syscall(
                libc::SYS_renameat2,
                source,
                stage.as_ptr(),
                fd,
                target.as_ptr(),
                libc::RENAME_NOREPLACE,
            ) as libc::c_int
        };
        #[cfg(target_os = "macos")]
        let result = unsafe {
            libc::renameatx_np(
                source,
                stage.as_ptr(),
                fd,
                target.as_ptr(),
                libc::RENAME_EXCL,
            )
        };
        #[cfg(not(any(target_os = "linux", target_os = "macos")))]
        let result = unsafe {
            if libc::linkat(source, stage.as_ptr(), fd, target.as_ptr(), 0) == 0 {
                libc::unlinkat(source, stage.as_ptr(), 0)
            } else {
                -1
            }
        };
        result
    };
    if result < 0 {
        return Err(std::io::Error::last_os_error().into());
    }
    Ok(())
}

#[cfg(windows)]
fn publish_file_in(
    _source: &File,
    directory: &File,
    file: &File,
    _stage: &Path,
    target: &Path,
    replace: bool,
) -> Result<()> {
    use std::os::windows::{ffi::OsStrExt, io::AsRawHandle};
    use windows_sys::{
        Wdk::Storage::FileSystem::{
            FILE_RENAME_INFORMATION, FILE_RENAME_INFORMATION_0, FileRenameInformation,
            NtSetInformationFile,
        },
        Win32::{Foundation::RtlNtStatusToDosError, System::IO::IO_STATUS_BLOCK},
    };

    let name: Vec<_> = literal_file_name(target)
        .context("Expected a file name")?
        .encode_wide()
        .collect();
    ensure!(
        name.iter()
            .copied()
            .all(|unit| unit != 0 && unit != u16::from(b':')),
        "Invalid restore file name"
    );
    let offset = std::mem::offset_of!(FILE_RENAME_INFORMATION, FileName);
    let name_bytes = std::mem::size_of_val(name.as_slice());
    let size = (offset + name_bytes).max(size_of::<FILE_RENAME_INFORMATION>());
    // Allocate an aligned buffer for the header and variable-length name.
    let mut buffer = vec![
        FILE_RENAME_INFORMATION::default();
        size.div_ceil(size_of::<FILE_RENAME_INFORMATION>())
    ];
    buffer[0].Anonymous = FILE_RENAME_INFORMATION_0 {
        Flags: u32::from(replace),
    };
    buffer[0].RootDirectory = directory.as_raw_handle();
    buffer[0].FileNameLength = u32::try_from(name_bytes)?;
    // The aligned allocation has room for the header and the full UTF-16 name.
    unsafe {
        buffer
            .as_mut_ptr()
            .cast::<u8>()
            .add(offset)
            .cast::<u16>()
            .copy_from_nonoverlapping(name.as_ptr(), name.len());
        // Use the NT interface for a name relative to the bound directory.
        let mut io_status = IO_STATUS_BLOCK::default();
        let status = NtSetInformationFile(
            file.as_raw_handle(),
            &mut io_status,
            buffer.as_ptr().cast(),
            u32::try_from(size)?,
            FileRenameInformation,
        );
        if status < 0 {
            return Err(
                std::io::Error::from_raw_os_error(RtlNtStatusToDosError(status) as i32).into(),
            );
        }
    }
    Ok(())
}

pub(crate) fn open_untruncated_output_in(directory: &File, path: &Path) -> Result<File> {
    open_operand_in(
        directory,
        path,
        Access::Write,
        Some(0o666),
        "File not found",
    )
}

pub(crate) fn probe_output_parent(directory: &File, path: &Path) -> Result<bool> {
    let name = format!(".sedx-output-probe-{}", uuid::Uuid::new_v4());
    let name = OsStr::new(&name);
    // The empty probe inherits the same umask and directory ACL as the final output.
    let file = open_relative(directory, name, Access::Probe, Some(0o666))
        .with_context(|| format!("Cannot create script output: {}", visible_path(path)))?;
    #[cfg(unix)]
    {
        use rustix::fs::{Access, AtFlags, accessat};

        // Check read permission without using another descriptor at the file limit.
        let access = accessat(directory, name, Access::READ_OK, AtFlags::EACCESS);
        unlink_owned_child(directory, name, &file)
            .with_context(|| format!("Cannot remove output probe for {}", visible_path(path)))?;
        match access {
            Ok(()) => Ok(true),
            Err(rustix::io::Errno::ACCESS) => Ok(false),
            Err(error) => Err(error)
                .with_context(|| format!("Cannot check read access for {}", visible_path(path))),
        }
    }
    #[cfg(windows)]
    {
        drop(file);
        Ok(true)
    }
}

#[cfg(unix)]
fn unlink_owned_child(directory: &File, name: &OsStr, file: &File) -> Result<()> {
    use rustix::fs::{AtFlags, fstat, statat};

    // Verify the name without opening another descriptor, even at RLIMIT_NOFILE.
    let owned = fstat(file)?;
    let entry = statat(directory, name, AtFlags::SYMLINK_NOFOLLOW)?;
    ensure!(
        (entry.st_dev, entry.st_ino) == (owned.st_dev, owned.st_ino),
        "Temporary entry was replaced"
    );
    unlink_child(directory, name, 0)?;
    Ok(())
}

#[cfg(unix)]
fn unlink_child(directory: &File, name: &OsStr, flags: libc::c_int) -> std::io::Result<()> {
    use std::ffi::CString;
    use std::os::fd::AsRawFd;
    use std::os::unix::ffi::OsStrExt;

    let name = CString::new(name.as_bytes())?;
    // The fd is borrowed and the NUL-terminated name is a single component.
    if unsafe { libc::unlinkat(directory.as_raw_fd(), name.as_ptr(), flags) } == 0 {
        return Ok(());
    }
    Err(std::io::Error::last_os_error())
}

pub(crate) fn open_output_parent(path: &Path) -> Result<File> {
    open_file_parent(path, false)
}

fn open_file_parent(path: &Path, read_source: bool) -> Result<File> {
    if literal_file_name(path).is_none() {
        // Walk read operands even with a trailing slash so a missing
        // directory stays distinguishable from an existing directory or link.
        if read_source {
            open_directory(path, false)?;
        }
        #[cfg(unix)]
        if path.as_os_str().as_encoded_bytes().ends_with(b"/") {
            return Err(std::io::Error::from_raw_os_error(libc::EISDIR).into());
        }
        // A terminal "." or ".." can only name a directory. Resolve its
        // directory components securely to retain a missing-component error.
        if !read_source {
            open_directory(path, false)?;
        }
        anyhow::bail!(
            "Expected a regular file without symlinks: {}",
            visible_path(path)
        );
    }
    open_directory(output_parent(path), false)
}

fn open_directory_anchor(path: &Path) -> Result<File> {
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
    checked_directory(options.open(path), path)
}

pub(crate) fn create_output_in(directory: &File, path: &Path) -> Result<File> {
    let name = literal_file_name(path)
        .with_context(|| format!("Expected a file name: {}", visible_path(path)))?;
    open_relative(directory, name, Access::Write, Some(0o666))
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
fn open_relative(
    directory: &File,
    name: &OsStr,
    access: Access,
    create: Option<u32>,
) -> std::io::Result<File> {
    use std::ffi::CString;
    use std::os::fd::{AsRawFd, FromRawFd};
    use std::os::unix::ffi::OsStrExt;

    #[cfg(target_os = "linux")]
    let (directory_access, inspect_access) = (libc::O_PATH, libc::O_PATH);
    #[cfg(target_vendor = "apple")]
    let (directory_access, inspect_access) = (libc::O_SEARCH, libc::O_EVTONLY);
    #[cfg(not(any(target_os = "linux", target_vendor = "apple")))]
    let (directory_access, inspect_access) = (libc::O_RDONLY, libc::O_RDONLY);

    let name = CString::new(name.as_bytes())?;
    let flags = match access {
        Access::Directory => directory_access | libc::O_DIRECTORY,
        Access::Inspect => inspect_access,
        Access::Read => libc::O_RDONLY,
        Access::Write | Access::Probe => libc::O_WRONLY,
        Access::Append => libc::O_WRONLY | libc::O_APPEND,
        Access::Edit => libc::O_RDWR,
    };
    let flags = flags
        | libc::O_NOFOLLOW
        | libc::O_CLOEXEC
        | libc::O_NONBLOCK
        | if create.is_some() {
            libc::O_CREAT | libc::O_EXCL
        } else {
            0
        };
    // The fd is borrowed and the NUL-terminated name is a single component.
    // The OS applies the umask to the supplied mode when creating a file.
    let fd = unsafe {
        libc::openat(
            directory.as_raw_fd(),
            name.as_ptr(),
            flags,
            create.unwrap_or(0) as libc::c_uint,
        )
    };
    if fd < 0 {
        return Err(std::io::Error::last_os_error());
    }
    // openat returned a new descriptor owned by this call.
    Ok(unsafe { File::from_raw_fd(fd) })
}

#[cfg(unix)]
fn create_child_directory(directory: &File, name: &OsStr) -> std::io::Result<()> {
    match make_child_directory(directory, name) {
        Err(error) if error.kind() == ErrorKind::AlreadyExists => Ok(()),
        result => result,
    }
}

#[cfg(unix)]
fn make_child_directory(directory: &File, name: &OsStr) -> std::io::Result<()> {
    use std::ffi::CString;
    use std::os::fd::AsRawFd;
    use std::os::unix::ffi::OsStrExt;

    let name = CString::new(name.as_bytes())?;
    // The borrowed fd and NUL-terminated name are valid during mkdirat.
    if unsafe { libc::mkdirat(directory.as_raw_fd(), name.as_ptr(), 0o700) } == 0 {
        return Ok(());
    }
    Err(std::io::Error::last_os_error())
}

#[cfg(windows)]
fn create_child_directory(directory: &File, name: &OsStr) -> std::io::Result<()> {
    open_relative(directory, name, Access::Directory, Some(0)).map(drop)
}

#[cfg(windows)]
fn open_relative(
    directory: &File,
    name: &OsStr,
    access: Access,
    create: Option<u32>,
) -> std::io::Result<File> {
    use std::os::windows::{
        ffi::OsStrExt,
        io::{AsRawHandle, FromRawHandle},
    };
    use std::ptr::{null, null_mut};
    use windows_sys::{
        Wdk::{
            Foundation::OBJECT_ATTRIBUTES,
            Storage::FileSystem::{
                FILE_CREATE, FILE_DELETE_ON_CLOSE, FILE_DIRECTORY_FILE, FILE_NON_DIRECTORY_FILE,
                FILE_OPEN, FILE_OPEN_IF, FILE_OPEN_REPARSE_POINT, FILE_SYNCHRONOUS_IO_NONALERT,
                NtCreateFile,
            },
        },
        Win32::{
            Foundation::{
                HANDLE, OBJ_CASE_INSENSITIVE, OBJ_DONT_REPARSE, RtlNtStatusToDosError,
                UNICODE_STRING,
            },
            Storage::FileSystem::{
                DELETE, FILE_APPEND_DATA, FILE_ATTRIBUTE_NORMAL, FILE_GENERIC_READ,
                FILE_GENERIC_WRITE, FILE_READ_ATTRIBUTES, FILE_SHARE_DELETE, FILE_SHARE_READ,
                FILE_SHARE_WRITE, FILE_TRAVERSE, FILE_WRITE_ATTRIBUTES, SYNCHRONIZE,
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
    let desired_access = match access {
        Access::Directory => FILE_READ_ATTRIBUTES | FILE_TRAVERSE,
        Access::DeleteDirectory => FILE_READ_ATTRIBUTES | FILE_TRAVERSE | DELETE,
        Access::Inspect => FILE_READ_ATTRIBUTES,
        Access::Read => FILE_GENERIC_READ,
        Access::Write => FILE_GENERIC_WRITE,
        Access::Append => FILE_APPEND_DATA | FILE_READ_ATTRIBUTES,
        Access::Probe => FILE_GENERIC_WRITE | DELETE,
        Access::Edit => FILE_GENERIC_READ | FILE_GENERIC_WRITE,
        Access::Temporary => FILE_GENERIC_READ | FILE_GENERIC_WRITE | DELETE,
        Access::Delete => FILE_GENERIC_READ | FILE_WRITE_ATTRIBUTES | DELETE,
        Access::Publish => {
            use windows_sys::Win32::Storage::FileSystem::WRITE_DAC;
            FILE_GENERIC_READ | FILE_GENERIC_WRITE | DELETE | WRITE_DAC
        }
    };
    let disposition = match (access, create) {
        (_, None) => FILE_OPEN,
        (Access::Directory, Some(_)) => FILE_OPEN_IF,
        (_, Some(_)) => FILE_CREATE,
    };
    let options = match access {
        Access::Directory | Access::DeleteDirectory => FILE_DIRECTORY_FILE,
        Access::Inspect => 0,
        Access::Probe | Access::Temporary => FILE_NON_DIRECTORY_FILE | FILE_DELETE_ON_CLOSE,
        _ => FILE_NON_DIRECTORY_FILE,
    };
    let mut handle: HANDLE = null_mut();
    let mut status_block = IO_STATUS_BLOCK::default();
    // The directory, name buffer and attribute structure outlive the call.
    // The output slots are writable and the optional inputs are absent.
    let status = unsafe {
        NtCreateFile(
            &mut handle,
            desired_access | SYNCHRONIZE,
            &attributes,
            &mut status_block,
            null(),
            FILE_ATTRIBUTE_NORMAL,
            FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
            disposition,
            options | FILE_OPEN_REPARSE_POINT | FILE_SYNCHRONOUS_IO_NONALERT,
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

#[derive(Clone, Copy, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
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

pub(crate) fn is_link(metadata: &Metadata) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        use windows_sys::Win32::Storage::FileSystem::FILE_ATTRIBUTE_REPARSE_POINT;
        metadata.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0
    }
    #[cfg(not(windows))]
    metadata.file_type().is_symlink()
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::io::{Read, Write};

    #[cfg(target_os = "linux")]
    #[test]
    fn output_probe_cleans_up_with_only_one_free_descriptor() -> Result<()> {
        use std::{os::unix::process::CommandExt, process::Command};

        const CHILD: &str = "SEDX_TEST_OUTPUT_PROBE_LIMIT";
        if std::env::var_os(CHILD).is_some() {
            let temp = tempfile::tempdir()?;
            let path = temp.path().join("output");
            let parent = open_output_parent(&path)?;
            let mut held = Vec::new();
            loop {
                match File::open("/dev/null") {
                    Ok(file) => held.push(file),
                    Err(error) if error.raw_os_error() == Some(libc::EMFILE) => break,
                    Err(error) => return Err(error.into()),
                }
            }
            drop(
                held.pop()
                    .context("Expected a descriptor to free for the probe")?,
            );
            probe_output_parent(&parent, &path)?;
            drop(held);
            assert!(fs::read_dir(temp.path())?.next().is_none());
            return Ok(());
        }

        let mut command = Command::new(std::env::current_exe()?);
        command.env(CHILD, "1").args([
            "--exact",
            "path_policy::tests::output_probe_cleans_up_with_only_one_free_descriptor",
        ]);
        // SAFETY: The child hook only calls setrlimit and reads errno.
        unsafe {
            command.pre_exec(|| {
                let limit = libc::rlimit {
                    rlim_cur: 32,
                    rlim_max: 32,
                };
                if libc::setrlimit(libc::RLIMIT_NOFILE, &limit) == 0 {
                    Ok(())
                } else {
                    Err(io::Error::last_os_error())
                }
            });
        }
        let output = command.output()?;
        assert!(output.status.success(), "{output:?}");
        assert!(String::from_utf8_lossy(&output.stdout).contains("1 passed"));
        Ok(())
    }

    #[test]
    fn parent_step_rejects_reparented_directory() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let root = temp.path().canonicalize()?;
        let child = root.join("original/child");
        let replacement = root.join("replacement");
        fs::create_dir_all(&child)?;
        fs::create_dir(&replacement)?;
        let result = open_directory_with(&child.join(".."), false, |path, _, _| {
            if path == child {
                fs::rename(&child, replacement.join("child"))?;
            }
            Ok(())
        });
        let error = result.unwrap_err();
        assert!(
            error
                .to_string()
                .contains("Directory changed while resolving"),
            "{error:#}"
        );
        Ok(())
    }

    #[test]
    fn bound_temporary_file_is_cleaned_up_after_its_parent_moves() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let root = temp.path().canonicalize()?;
        let parent = root.join("parent");
        let moved = root.join("moved");
        fs::create_dir(&parent)?;
        let directory = open_output_parent(&parent.join("input"))?;
        let (file, scratch) = ScratchPath::create(&parent, Some(FileIdentity::of(&directory)?))?;
        drop(file);
        fs::rename(&parent, &moved)?;

        assert!(scratch.reopen(false).is_ok());
        drop(scratch);
        assert_eq!(fs::read_dir(moved)?.count(), 0);
        Ok(())
    }

    #[test]
    fn scratch_cleanup_checks_identity_without_reading_the_entry() -> Result<()> {
        use std::os::unix::fs::PermissionsExt;

        let temp = tempfile::tempdir()?;
        let (file, scratch) = ScratchPath::create(temp.path(), None)?;
        let path = scratch.path.clone();
        file.set_permissions(fs::Permissions::from_mode(0o000))?;
        drop(file);
        drop(scratch);
        assert!(!path.exists());

        let (_file, scratch) = ScratchPath::create(temp.path(), None)?;
        let moved = temp.path().join("moved");
        fs::rename(&scratch.path, &moved)?;
        fs::write(&scratch.path, b"replacement")?;
        let path = scratch.path.clone();
        drop(scratch);
        assert_eq!(fs::read(path)?, b"replacement");
        assert!(moved.is_file());
        Ok(())
    }

    #[test]
    fn opened_parent_supports_read_and_write_after_rename() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let root = temp.path().canonicalize()?;
        let parent = root.join("active");
        let archive = root.join("archive");
        fs::create_dir(&parent)?;
        let path = parent.join("record");
        fs::write(&path, b"record\n")?;
        let directory = open_output_parent(&path)?;
        fs::rename(parent, &archive)?;

        let mut contents = Vec::new();
        open_in(&directory, &path, Access::Read)?.read_to_end(&mut contents)?;
        assert_eq!(contents, b"record\n");
        let output = path.with_file_name("new-record");
        create_output_in(&directory, &output)?.write_all(&contents)?;
        assert_eq!(fs::read(archive.join("new-record"))?, contents);
        assert!(create_output_in(&directory, &output).is_err());
        Ok(())
    }
    #[test]
    fn restore_publication_keeps_the_open_parent_and_exclusive_destination() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let root = temp.path().canonicalize()?;
        let parent = root.join("active");
        let archive = root.join("archive");
        fs::create_dir(&parent)?;
        let stage = parent.join("stage");
        let target = parent.join("record");
        let directory = open_output_parent(&target)?;
        let mut file = create_restore_file_in(&directory, &stage)?;
        file.write_all(b"restored\n")?;
        fs::write(&target, b"existing\n")?;
        fs::rename(parent, &archive)?;

        assert!(publish_restore_file(&directory, &file, &stage, &target, false).is_err());
        assert_eq!(fs::read(archive.join("record"))?, b"existing\n");
        publish_restore_file(&directory, &file, &stage, &target, true)?;
        assert_eq!(fs::read(archive.join("record"))?, b"restored\n");
        assert!(!archive.join("stage").exists());
        Ok(())
    }
    #[test]
    fn resolved_input_keeps_the_identity_of_its_ancestor() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let root = temp.path().canonicalize()?;
        let outer = root.join("outer");
        let inner = outer.join("inner");
        fs::create_dir_all(&inner)?;
        let input = inner.join("input");
        fs::write(&input, b"record\n")?;
        let (resolved, binding, _) = resolve_operand(&outer.join("inner/../inner/input"), true)?
            .context("Missing fixture")?;
        assert_eq!(resolved, input);
        assert!(open_bound_input(&resolved, Some(binding)).is_ok());

        let moved = root.join("moved");
        fs::rename(&outer, &moved)?;
        std::os::unix::fs::symlink(&moved, &outer)?;
        assert!(open_bound_input(&resolved, Some(binding)).is_err());

        fs::remove_file(outer.as_path())?;
        fs::create_dir_all(&inner)?;
        fs::hard_link(moved.join("inner/input"), &input)?;
        assert!(open_bound_input(&resolved, Some(binding)).is_err());
        Ok(())
    }
    #[test]
    fn script_io_rejects_a_changed_parent_after_validation() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let root = temp.path().canonicalize()?;
        let parent = root.join("active");
        let archive = root.join("archive");
        fs::create_dir(&parent)?;
        let input = parent.join("record");
        let output = parent.join("output");
        fs::write(&input, b"record\n")?;
        let input_name = input.to_str().context("fixture path must be UTF-8")?;
        let output_name = output.to_str().context("fixture path must be UTF-8")?;
        let mut parents = ScriptParents::default();
        parents.capture_file(input_name, true)?;
        parents.capture_file(output_name, false)?;
        fs::rename(&parent, &archive)?;
        fs::create_dir(&parent)?;
        fs::write(&input, b"other\n")?;

        assert!(parents.read(input_name, false).is_err());
        assert!(parents.read(input_name, true).is_err());
        assert!(parents.directory(output_name).is_err());
        assert!(!output.exists());
        assert_eq!(fs::read(archive.join("record"))?, b"record\n");
        assert_eq!(fs::read(input)?, b"other\n");
        Ok(())
    }

    #[test]
    fn checked_publication_exchanges_back_an_unverified_target() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let root = temp.path().canonicalize()?;
        let stage = root.join("stage");
        let target = root.join("target");
        fs::write(&target, b"original\n")?;
        let directory = open_output_parent(&target)?;
        let expected = open_in(&directory, &target, Access::Inspect)?;
        let mut file = create_restore_file_in(&directory, &stage)?;
        file.write_all(b"prepared\n")?;

        let result = publish_file_checked_in(
            &directory,
            &directory,
            file.try_clone()?,
            &stage,
            &target,
            || {
                fs::remove_file(&target)?;
                fs::write(&target, b"external\n")?;
                Ok(())
            },
            |displaced| {
                ensure!(
                    FileIdentity::of(displaced)? == FileIdentity::of(&expected)?,
                    "target changed"
                );
                Ok(())
            },
        );
        assert!(result.is_err());
        assert_eq!(fs::read(&target)?, b"external\n");
        assert_eq!(fs::read(&stage)?, b"prepared\n");

        let expected = open_in(&directory, &target, Access::Inspect)?;
        publish_file_checked_in(
            &directory,
            &directory,
            file,
            &stage,
            &target,
            || Ok(()),
            |displaced| {
                ensure!(
                    FileIdentity::of(displaced)? == FileIdentity::of(&expected)?,
                    "target changed"
                );
                Ok(())
            },
        )?;
        assert_eq!(fs::read(&target)?, b"prepared\n");
        assert!(!stage.exists());
        Ok(())
    }
}

#[cfg(all(test, windows))]
mod windows_tests {
    use super::*;
    use std::io::Write;

    #[test]
    fn checked_publication_restores_an_unverified_target() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let root = temp.path().canonicalize()?;
        let stage = root.join("stage");
        let target = root.join("target");
        let backup = displaced_publication_path(&stage, &target);
        fs::write(&target, b"original\r\n")?;
        let directory = open_output_parent(&target)?;
        let expected = open_in(&directory, &target, Access::Inspect)?;
        let mut file = create_restore_file_in(&directory, &stage)?;
        file.write_all(b"prepared\r\n")?;

        let result = publish_file_checked_in(
            &directory,
            &directory,
            file,
            &stage,
            &target,
            || {
                fs::rename(&target, root.join("original"))?;
                fs::write(&target, b"external\r\n")?;
                Ok(())
            },
            |displaced| {
                ensure!(
                    FileIdentity::of(displaced)? == FileIdentity::of(&expected)?,
                    "target changed"
                );
                Ok(())
            },
        );
        let failure = result.unwrap_err();
        assert!(
            format!("{failure:#}").contains("target changed"),
            "{failure:#}"
        );
        assert_eq!(fs::read(&target)?, b"external\r\n");

        let mut file = create_restore_file_in(&directory, &stage)?;
        file.write_all(b"prepared\r\n")?;
        let expected = open_in(&directory, &target, Access::Inspect)?;
        publish_file_checked_in(
            &directory,
            &directory,
            file,
            &stage,
            &target,
            || Ok(()),
            |displaced| {
                ensure!(
                    FileIdentity::of(displaced)? == FileIdentity::of(&expected)?,
                    "target changed"
                );
                Ok(())
            },
        )?;
        // Windows completes deletion after the last handle to the displaced file closes.
        drop(expected);
        assert_eq!(fs::read(&target)?, b"prepared\r\n");
        assert!(!backup.exists());
        Ok(())
    }
}
