use crate::batch_resources::{ScratchBudget, ScratchFile};
use crate::path_policy::{self, FileIdentity};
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

pub(super) struct StagedOutputs {
    budget: ScratchBudget,
    files: Vec<ScratchFile>,
    by_key: HashMap<OutputKey, usize>,
    destinations: Vec<(PathBuf, Option<OutputSnapshot>, usize)>,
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
        existing: Option<(&File, FileIdentity)>,
    ) -> Result<(File, usize)> {
        let snapshot = existing
            .map(|(file, identity)| OutputSnapshot::capture(file, identity))
            .transpose()?;
        let key = if let Some(snapshot) = &snapshot {
            OutputKey::Existing(snapshot.identity)
        } else {
            path_policy::probe_output_parent(path)?;
            OutputKey::New(path_policy::file_location(path)?.context("Missing output parent")?)
        };
        let index = if let Some(&index) = self.by_key.get(&key) {
            index
        } else {
            let index = self.files.len();
            self.files
                .push(ScratchFile::new(&std::env::temp_dir(), &self.budget)?);
            self.by_key.insert(key, index);
            index
        };
        let scratch = self.files[index].reopen()?;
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
        self.by_key
            .get(&key)
            .map(|&index| self.files[index].reopen().map_err(Into::into))
            .transpose()
    }

    pub(super) fn reserve_through(&mut self, index: usize, length: u64) -> io::Result<()> {
        self.files[index].reserve_through(length)
    }

    pub(super) fn verify(&self) -> Result<()> {
        for (path, snapshot, _) in &self.destinations {
            if let Some(snapshot) = snapshot {
                Self::reopen_target(path, snapshot)?;
            } else {
                ensure!(
                    path_policy::validate_operand(path)?.is_none(),
                    "Script output appeared after preparation: {}",
                    path.display()
                );
                path_policy::probe_output_parent(path)?;
            }
        }
        Ok(())
    }

    fn reopen_target(path: &Path, snapshot: &OutputSnapshot) -> Result<File> {
        let destination = path_policy::open_untruncated_output(path, false)?;
        let identity = FileIdentity::of(&destination)?;
        ensure!(
            OutputSnapshot::capture(&destination, identity)? == *snapshot,
            "Script output changed after preparation: {}",
            path.display()
        );
        Ok(destination)
    }

    pub(super) fn publish(&self) -> Result<()> {
        self.verify()?;
        let mut published = vec![false; self.files.len()];
        let mut applied = Vec::new();
        for (position, (path, snapshot, index)) in self.destinations.iter().enumerate() {
            if published[*index] {
                continue;
            }
            let result = (|| -> Result<()> {
                let mut source = self.files[*index].reopen()?;
                let mut destination = if let Some(snapshot) = snapshot {
                    let file = Self::reopen_target(path, snapshot)?;
                    path_policy::truncate_output(&file, path)?;
                    file
                } else {
                    path_policy::create_output(path)?
                };
                io::copy(&mut source, &mut destination)?;
                Ok(())
            })();
            if let Err(error) = result {
                let mut listed = published;
                listed[*index] = true;
                let remaining = self.destinations[position + 1..]
                    .iter()
                    .filter(|(_, _, index)| !std::mem::replace(&mut listed[*index], true))
                    .map(|(path, _, _)| path.display().to_string())
                    .collect::<Vec<_>>()
                    .join(", ");
                return Err(error).with_context(|| {
                    format!(
                        "Cannot publish script output {}. Published: [{}]. Untouched: [{}].",
                        path.display(),
                        applied.join(", "),
                        remaining
                    )
                });
            }
            published[*index] = true;
            applied.push(path.display().to_string());
        }
        Ok(())
    }
}
