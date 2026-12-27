#[cfg(all(target_os = "linux", target_env = "gnu"))]
use crate::file_processor::common::locale_regex::{Locale, character_widths, multibyte_locale};
use crate::file_processor::common::sed_regex::{TextKind, normalize};
use anyhow::{Result, ensure};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::sync::OnceLock;

/// A compiled positional character mapping.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TranslationTable {
    multibyte: bool,
    pairs: Vec<(Vec<u8>, Vec<u8>)>,
    #[serde(skip)]
    ascii: OnceLock<Option<Box<[u8; 128]>>>,
}

impl PartialEq for TranslationTable {
    fn eq(&self, other: &Self) -> bool {
        self.multibyte == other.multibyte && self.pairs == other.pairs
    }
}

impl TranslationTable {
    pub(crate) fn new(source: &str, destination: &str) -> Result<Self> {
        let source = normalize(source, TextKind::Literal)?;
        let destination = normalize(destination, TextKind::Literal)?;
        #[cfg(all(target_os = "linux", target_env = "gnu"))]
        return Locale::from_environment()?
            .with_active(|| Self::compile(&source, &destination, multibyte_locale()))?;
        #[cfg(not(all(target_os = "linux", target_env = "gnu")))]
        Self::compile(&source, &destination, multibyte_locale())
    }

    fn compile(source: &[u8], destination: &[u8], multibyte: bool) -> Result<Self> {
        let source = characters(source, multibyte);
        let mut destination = characters(destination, multibyte);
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
            ascii: OnceLock::new(),
        })
    }

    // Use the canonical pairs so duplicate precedence and deserialization
    // behave exactly like the general character lookup.
    pub(crate) fn ascii_map(&self) -> Option<&[u8; 128]> {
        self.ascii
            .get_or_init(|| {
                let mut map = std::array::from_fn(|i| i as u8);
                for (from, to) in &self.pairs {
                    let ([source], [target]) = (from.as_slice(), to.as_slice()) else {
                        return None;
                    };
                    if !source.is_ascii() || !target.is_ascii() {
                        return None;
                    }
                    map[*source as usize] = *target;
                }
                Some(Box::new(map))
            })
            .as_deref()
    }

    pub(crate) fn is_empty(&self) -> bool {
        self.pairs.is_empty()
    }

    #[cfg(all(target_os = "linux", target_env = "gnu"))]
    pub(crate) fn is_multibyte(&self) -> bool {
        self.multibyte
    }

    // On glibc, consume the iterator with the script's locale active.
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
    let mut width = character_widths();
    std::iter::from_fn(move || {
        input.first()?;
        let (character, rest) = input.split_at(if multibyte { width(input) } else { 1 });
        input = rest;
        Some(character)
    })
}

#[cfg(not(all(target_os = "linux", target_env = "gnu")))]
fn character_widths() -> impl FnMut(&[u8]) -> usize {
    |input| {
        let width = match input[0] {
            0xc2..=0xdf => 2,
            0xe0..=0xef => 3,
            0xf0..=0xf4 => 4,
            _ => return 1,
        };
        input
            .get(..width)
            .filter(|s| std::str::from_utf8(s).is_ok())
            .map_or(1, <[u8]>::len)
    }
}

#[cfg(not(all(target_os = "linux", target_env = "gnu")))]
fn multibyte_locale() -> bool {
    ["LC_ALL", "LC_CTYPE", "LANG"]
        .into_iter()
        .filter_map(|name| std::env::var(name).ok())
        .find(|value| !value.is_empty())
        .is_none_or(|value| {
            let value = value.to_ascii_lowercase();
            value.contains("utf-8") || value.contains("utf8")
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ascii_lookup_preserves_duplicate_rules_and_serialization() {
        for (multibyte, expected) in [(false, b'2'), (true, b'1')] {
            let table = TranslationTable::compile(b"aa", b"12", multibyte).unwrap();
            let encoded = serde_json::to_string(&table).unwrap();
            assert_eq!(table.ascii_map().unwrap()[b'a' as usize], expected);
            assert_eq!(table.ascii_map().unwrap()[0], 0);
            assert_eq!(serde_json::to_string(&table).unwrap(), encoded);
            let restored: TranslationTable = serde_json::from_str(&encoded).unwrap();
            assert_eq!(restored, table);
            assert_eq!(restored.ascii_map(), table.ascii_map());
        }
        for (from, to) in [(b"\xff", b"a"), (b"a", b"\xff")] {
            assert!(
                TranslationTable::compile(from, to, false)
                    .unwrap()
                    .ascii_map()
                    .is_none()
            );
        }
    }
}
