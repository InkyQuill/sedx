use crate::batch_resources::{ScratchBudget, ScratchFile};
use crate::path_policy::{self, FileIdentity};
use anyhow::{Context, Result, ensure};
use std::collections::HashMap;
use std::fs::File;
use std::io;
use std::path::{Path, PathBuf};

#[derive(PartialEq, Eq, Hash)]
enum OutputKey {
    Existing(FileIdentity),
    New(PathBuf),
}

pub(super) struct StagedOutputs {
    budget: ScratchBudget,
    files: Vec<ScratchFile>,
    by_key: HashMap<OutputKey, usize>,
    destinations: Vec<(PathBuf, Option<FileIdentity>, usize)>,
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
        identity: Option<FileIdentity>,
    ) -> Result<(File, usize)> {
        let key = if let Some(identity) = identity {
            OutputKey::Existing(identity)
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
        self.destinations.push((path.to_owned(), identity, index));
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
        for (path, identity, _) in &self.destinations {
            if let Some(identity) = identity {
                Self::reopen_target(path, *identity)?;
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

    fn reopen_target(path: &Path, identity: FileIdentity) -> Result<File> {
        let destination = path_policy::open_untruncated_output(path, false)?;
        ensure!(
            FileIdentity::of(&destination)? == identity,
            "Script output changed identity after preparation: {}",
            path.display()
        );
        Ok(destination)
    }

    pub(super) fn publish(&self) -> Result<()> {
        self.verify()?;
        let mut published = vec![false; self.files.len()];
        let mut applied = Vec::new();
        for (position, (path, identity, index)) in self.destinations.iter().enumerate() {
            if published[*index] {
                continue;
            }
            let result = (|| -> Result<()> {
                let mut source = self.files[*index].reopen()?;
                let mut destination = if let Some(identity) = identity {
                    let file = Self::reopen_target(path, *identity)?;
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
