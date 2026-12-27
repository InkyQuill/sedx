use crate::batch_resources::{ScratchBudget, ScratchOutput};
use crate::path_policy::{self, FileIdentity};
use crate::terminal_text::visible_path;
use anyhow::{Context, Result, ensure};
use std::collections::HashMap;
use std::fs::File;
use std::io;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

#[derive(PartialEq, Eq, Hash)]
enum OutputKey {
    Existing(FileIdentity),
    New(PathBuf),
}

#[derive(PartialEq, Eq)]
struct OutputSnapshot {
    identity: FileIdentity,
    len: u64,
    modified: SystemTime,
    #[cfg(unix)]
    changed: (i64, i64),
}

impl OutputSnapshot {
    fn capture(file: &File, identity: FileIdentity) -> io::Result<Self> {
        #[cfg(unix)]
        use std::os::unix::fs::MetadataExt;

        // A sed write destination can be writable without being readable.
        let metadata = file.metadata()?;
        Ok(Self {
            identity,
            len: metadata.len(),
            modified: metadata.modified()?,
            #[cfg(unix)]
            changed: (metadata.ctime(), metadata.ctime_nsec()),
        })
    }
}

enum DestinationSnapshot {
    Existing {
        file: OutputSnapshot,
        parent: FileIdentity,
    },
    Missing {
        parent: FileIdentity,
        readable: bool,
    },
}

struct StagedFile {
    scratch: ScratchOutput,
    readable: bool,
}

pub(super) struct StagedOutputs {
    budget: ScratchBudget,
    files: Vec<StagedFile>,
    by_key: HashMap<OutputKey, usize>,
    destinations: Vec<(PathBuf, DestinationSnapshot, usize)>,
}

impl StagedOutputs {
    pub(super) fn new(budget: ScratchBudget) -> Self {
        Self {
            budget,
            files: Vec::new(),
            by_key: HashMap::new(),
            destinations: Vec::new(),
        }
    }

    pub(super) fn is_empty(&self) -> bool {
        self.destinations.is_empty()
    }

    pub(super) fn names(&self) -> impl DoubleEndedIterator<Item = &Path> {
        self.destinations.iter().map(|(path, _, _)| path.as_path())
    }

    pub(super) fn open(
        &mut self,
        path: &Path,
        directory: &File,
        existing: Option<(&File, FileIdentity)>,
    ) -> Result<(File, usize)> {
        let (key, snapshot) = if let Some((file, identity)) = existing {
            (
                OutputKey::Existing(identity),
                DestinationSnapshot::Existing {
                    file: OutputSnapshot::capture(file, identity)?,
                    parent: FileIdentity::of(directory)?,
                },
            )
        } else {
            (
                OutputKey::New(path_policy::verified_output_location(directory, path)?),
                DestinationSnapshot::Missing {
                    parent: FileIdentity::of(directory)?,
                    readable: path_policy::probe_output_parent(directory, path)?,
                },
            )
        };
        let (scratch, index) = if let Some(&index) = self.by_key.get(&key) {
            (self.files[index].scratch.reopen()?, index)
        } else {
            let index = self.files.len();
            let (output, writer) = ScratchOutput::new(&std::env::temp_dir(), &self.budget)?;
            self.files.push(StagedFile {
                scratch: output,
                readable: !matches!(
                    snapshot,
                    DestinationSnapshot::Missing {
                        readable: false,
                        ..
                    }
                ),
            });
            self.by_key.insert(key, index);
            (writer, index)
        };
        self.destinations.push((path.to_owned(), snapshot, index));
        Ok((scratch, index))
    }

    pub(super) fn reader(&self, path: &Path) -> Result<Option<File>> {
        if self.is_empty() {
            return Ok(None);
        }
        let key = if let Some(meta) = path_policy::validate_operand(path)? {
            OutputKey::Existing(path_policy::operand_identity(path, &meta)?)
        } else if let Some(location) = path_policy::file_location(path)? {
            OutputKey::New(location)
        } else {
            return Ok(None);
        };
        // Private scratch is readable even when a new destination would not be.
        self.by_key
            .get(&key)
            .map(|&index| &self.files[index])
            .filter(|file| file.readable)
            .map(|file| file.scratch.reopen().map_err(Into::into))
            .transpose()
    }

    pub(super) fn reserve_through(&mut self, index: usize, length: u64) -> io::Result<()> {
        self.files[index].scratch.reserve_through(length)
    }

    pub(super) fn finish(&mut self) {
        for file in &mut self.files {
            file.scratch.finish();
        }
    }

    pub(super) fn verify(&self) -> Result<()> {
        for (path, snapshot, _) in &self.destinations {
            Self::verify_destination(path, snapshot)?;
        }
        Ok(())
    }

    fn verify_destination(path: &Path, snapshot: &DestinationSnapshot) -> Result<()> {
        match snapshot {
            DestinationSnapshot::Existing { file, parent } => {
                Self::reopen_target(path, file, *parent)?;
            }
            DestinationSnapshot::Missing { parent, readable } => {
                let directory = Self::reopen_parent(path, *parent)?;
                ensure!(
                    path_policy::inspect_output_in(&directory, path)?.is_none(),
                    "Script output appeared after preparation: {}",
                    visible_path(path)
                );
                ensure!(
                    path_policy::probe_output_parent(&directory, path)? == *readable,
                    "Script output read access changed after preparation: {}",
                    visible_path(path)
                );
            }
        }
        Ok(())
    }

    fn reopen_parent(path: &Path, parent: FileIdentity) -> Result<File> {
        let directory = path_policy::open_output_parent(path).with_context(|| {
            format!(
                "Cannot verify script output directory for {}",
                visible_path(path)
            )
        })?;
        ensure!(
            FileIdentity::of(&directory)? == parent,
            "Script output directory changed after preparation: {}",
            visible_path(path)
        );
        Ok(directory)
    }

    fn reopen_target(path: &Path, snapshot: &OutputSnapshot, parent: FileIdentity) -> Result<File> {
        let directory = Self::reopen_parent(path, parent)?;
        let destination =
            path_policy::open_existing_output_in(&directory, path)?.with_context(|| {
                format!(
                    "Script output disappeared after preparation: {}",
                    visible_path(path)
                )
            })?;
        let identity = FileIdentity::of(&destination)?;
        ensure!(
            OutputSnapshot::capture(&destination, identity)? == *snapshot,
            "Script output changed after preparation: {}",
            visible_path(path)
        );
        Ok(destination)
    }

    pub(super) fn publish(&self) -> Result<()> {
        let published = vec![false; self.files.len()];
        for (path, snapshot, index) in &self.destinations {
            Self::verify_destination(path, snapshot)
                .with_context(|| self.publish_failure(path, *index, &published, &[]))?;
        }
        self.publish_verified()
    }

    fn publish_verified(&self) -> Result<()> {
        let mut published = vec![false; self.files.len()];
        let mut applied = Vec::new();
        for (path, snapshot, index) in &self.destinations {
            if published[*index] {
                continue;
            }
            let result = (|| -> Result<()> {
                let mut source = self.files[*index].scratch.reopen()?;
                let mut destination = match snapshot {
                    DestinationSnapshot::Existing { file, parent } => {
                        let file = Self::reopen_target(path, file, *parent)?;
                        path_policy::truncate_output(&file, path)?;
                        file
                    }
                    DestinationSnapshot::Missing { parent, .. } => {
                        let directory = Self::reopen_parent(path, *parent)?;
                        path_policy::create_output_in(&directory, path)?
                    }
                };
                io::copy(&mut source, &mut destination)?;
                Ok(())
            })();
            result.with_context(|| self.publish_failure(path, *index, &published, &applied))?;
            published[*index] = true;
            applied.push(visible_path(path));
        }
        Ok(())
    }

    fn publish_failure(
        &self,
        path: &Path,
        failed: usize,
        published: &[bool],
        applied: &[String],
    ) -> String {
        let mut listed = published.to_vec();
        listed[failed] = true;
        let untouched = self
            .destinations
            .iter()
            .filter(|(_, _, index)| !std::mem::replace(&mut listed[*index], true))
            .map(|(path, _, _)| visible_path(path))
            .collect::<Vec<_>>()
            .join(", ");
        format!(
            "Cannot publish script output {}. Published: [{}]. Untouched: [{}].",
            visible_path(path),
            applied.join(", "),
            untouched
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{fs, io::Write};

    #[cfg(unix)]
    #[test]
    fn new_output_uses_the_open_directory_after_a_rename() -> Result<()> {
        let directory = tempfile::tempdir()?;
        let root = directory.path().canonicalize()?;
        let parent = root.join("box");
        fs::create_dir(&parent)?;
        let output = parent.join("side");
        let opened = path_policy::open_output_parent(&output)?;
        fs::rename(&parent, root.join("original"))?;
        fs::create_dir(&parent)?;
        path_policy::create_output_in(&opened, &output)?.write_all(b"y\n")?;
        assert_eq!(fs::read(root.join("original/side"))?, b"y\n");
        assert!(!output.exists());
        Ok(())
    }

    #[test]
    fn publish_stops_after_first_write_when_next_parent_changes() -> Result<()> {
        let directory = tempfile::tempdir()?;
        let root = directory.path().canonicalize()?;
        let parent = root.join("box");
        fs::create_dir(&parent)?;
        let first = root.join("first");
        let problem = parent.join("second");
        let tail = root.join("tail");
        let mut staged = StagedOutputs::new(ScratchBudget::default());
        for path in [&first, &problem, &tail] {
            let directory = path_policy::open_output_parent(path)?;
            let (mut output, index) = staged.open(path, &directory, None)?;
            staged.reserve_through(index, 2)?;
            output.write_all(b"y\n")?;
        }
        staged.verify()?;
        // Change the parent after the common check. Each destination is
        // checked again immediately before opening it for publication.
        fs::rename(&parent, root.join("original"))?;
        fs::create_dir(&parent)?;
        let error = staged.publish_verified().unwrap_err();
        let diagnostic = format!("{error:#}");
        assert!(diagnostic.contains(&format!(
            "Cannot publish script output {}",
            problem.display()
        )));
        assert!(diagnostic.contains(&format!("Published: [{}]", first.display())));
        assert!(diagnostic.contains(&format!("Untouched: [{}]", tail.display())));
        assert!(diagnostic.contains("directory changed after preparation"));
        assert_eq!(fs::read(first)?, b"y\n");
        assert!(!problem.exists());
        assert!(!root.join("original/second").exists());
        assert!(!tail.exists());
        Ok(())
    }
    #[cfg(unix)]
    #[test]
    fn existing_output_stays_intact_when_an_ancestor_changes() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let root = temp.path().canonicalize()?;
        let outer = root.join("outer");
        let parent = outer.join("inner");
        fs::create_dir_all(&parent)?;
        let path = parent.join("record");
        fs::write(&path, b"before\n")?;
        let directory = path_policy::open_output_parent(&path)?;
        let file =
            path_policy::open_existing_output_in(&directory, &path)?.context("missing output")?;
        let mut staged = StagedOutputs::new(ScratchBudget::default());
        let (mut output, index) =
            staged.open(&path, &directory, Some((&file, FileIdentity::of(&file)?)))?;
        staged.reserve_through(index, 6)?;
        output.write_all(b"after\n")?;
        staged.verify()?;
        let original = root.join("original");
        fs::rename(&outer, &original)?;
        std::os::unix::fs::symlink(&original, &outer)?;

        assert!(staged.publish().is_err());
        assert_eq!(fs::read(original.join("inner/record"))?, b"before\n");
        Ok(())
    }

    #[test]
    fn newly_created_destination_is_preserved_when_prepared_output_is_published() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let path = temp.path().canonicalize()?.join("record");
        let directory = path_policy::open_output_parent(&path)?;
        let mut staged = StagedOutputs::new(ScratchBudget::default());
        let (mut output, index) = staged.open(&path, &directory, None)?;
        staged.reserve_through(index, 6)?;
        output.write_all(b"after\n")?;
        fs::write(&path, b"keep\n")?;

        assert!(staged.publish().is_err());
        assert_eq!(fs::read(path)?, b"keep\n");
        Ok(())
    }
}
