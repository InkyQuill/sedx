use anyhow::{Context, Result, ensure};
use std::fs::{self, File, Metadata, OpenOptions};
use std::io::ErrorKind;
use std::path::{Component, Path, PathBuf};

pub(crate) fn reject_parent_traversal(path: &Path) -> Result<()> {
    ensure!(
        !path
            .components()
            .any(|part| matches!(part, Component::ParentDir)),
        "Parent traversal is not allowed: {}",
        path.display()
    );
    Ok(())
}

pub(crate) fn validate_directory(path: &Path) -> Result<()> {
    walk_directory(path, false)
}

pub(crate) fn create_directory(path: &Path) -> Result<()> {
    walk_directory(path, true)
}

fn walk_directory(path: &Path, create_missing: bool) -> Result<()> {
    reject_parent_traversal(path)?;
    let mut current = PathBuf::new();
    for component in path.components() {
        current.push(component);
        // Windows drive/UNC prefixes are not directories by themselves.
        if matches!(component, Component::Prefix(_)) {
            continue;
        }
        let metadata = match fs::symlink_metadata(&current) {
            Err(error) if create_missing && error.kind() == ErrorKind::NotFound => {
                match fs::create_dir(&current) {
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
    }
    Ok(())
}

pub(crate) fn validate_file(path: &Path) -> Result<Option<Metadata>> {
    let parent = path.parent().context("File path must have a parent")?;
    validate_directory(parent)?;
    match fs::symlink_metadata(path) {
        Ok(metadata) => {
            ensure!(
                metadata.is_file() && !is_link(&metadata),
                "Expected a regular file without symlinks: {}",
                path.display()
            );
            Ok(Some(metadata))
        }
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(None),
        Err(error) => {
            Err(error).with_context(|| format!("Cannot inspect file: {}", path.display()))
        }
    }
}

pub(crate) fn open_regular_file(path: &Path) -> Result<File> {
    ensure!(
        validate_file(path)?.is_some(),
        "Backup file missing: {}",
        path.display()
    );
    let mut options = OpenOptions::new();
    options.read(true);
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
        .with_context(|| format!("Cannot open regular file: {}", path.display()))?;
    let metadata = file.metadata()?;
    ensure!(
        metadata.is_file() && !is_link(&metadata),
        "Expected a regular file without symlinks: {}",
        path.display()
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
