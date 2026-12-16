use crate::file_processor::common::sed_regex::{TextKind, normalize};
use anyhow::{Result, ensure};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

/// A compiled positional character mapping.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TranslationTable {
    multibyte: bool,
    pairs: Vec<(Vec<u8>, Vec<u8>)>,
}

impl TranslationTable {
    pub(crate) fn new(source: &str, destination: &str) -> Result<Self> {
        let multibyte = multibyte_locale()?;
        let source = normalize(source, TextKind::Literal)?;
        let destination = normalize(destination, TextKind::Literal)?;
        let source = characters(&source, multibyte);
        let mut destination = characters(&destination, multibyte);
        let mut pairs = BTreeMap::new();
        let length_error = "'y' command strings have different lengths";
        for from in source {
            let to = destination
                .next()
                .ok_or_else(|| anyhow::anyhow!(length_error))?;
            if multibyte {
                // In GNU sed a malformed input byte can match the first byte
                // of a multibyte source character. The first pair wins.
                if from.len() > 1 {
                    pairs
                        .entry(from[..1].to_vec())
                        .or_insert_with(|| to.to_vec());
                }
                pairs.entry(from.to_vec()).or_insert_with(|| to.to_vec());
            } else {
                pairs.insert(from.to_vec(), to.to_vec());
            }
        }
        ensure!(destination.next().is_none(), length_error);
        Ok(Self {
            multibyte,
            pairs: pairs.into_iter().collect(),
        })
    }

    pub(crate) fn is_empty(&self) -> bool {
        self.pairs.is_empty()
    }

    pub(crate) fn characters<'a>(&self, input: &'a [u8]) -> impl Iterator<Item = &'a [u8]> {
        characters(input, self.multibyte)
    }

    pub(crate) fn translate<'a>(&'a self, character: &'a [u8]) -> &'a [u8] {
        self.pairs
            .binary_search_by(|(from, _)| from.as_slice().cmp(character))
            .map_or(character, |index| &self.pairs[index].1)
    }
}

fn characters(mut input: &[u8], multibyte: bool) -> impl Iterator<Item = &[u8]> {
    std::iter::from_fn(move || {
        let first = *input.first()?;
        let width = match first {
            0xc2..=0xdf if multibyte => 2,
            0xe0..=0xef if multibyte => 3,
            0xf0..=0xf4 if multibyte => 4,
            _ => 1,
        };
        let width = if width > 1
            && input
                .get(..width)
                .is_some_and(|s| std::str::from_utf8(s).is_ok())
        {
            width
        } else {
            1
        };
        let (character, rest) = input.split_at(width);
        input = rest;
        Some(character)
    })
}

#[cfg(all(target_os = "linux", target_env = "gnu"))]
fn multibyte_locale() -> Result<bool> {
    crate::file_processor::common::locale_regex::multibyte_locale()
}

#[cfg(not(all(target_os = "linux", target_env = "gnu")))]
fn multibyte_locale() -> Result<bool> {
    Ok(["LC_ALL", "LC_CTYPE", "LANG"]
        .into_iter()
        .filter_map(|name| std::env::var(name).ok())
        .find(|value| !value.is_empty())
        .is_none_or(|value| {
            let value = value.to_ascii_lowercase();
            value.contains("utf-8") || value.contains("utf8")
        }))
}
