use std::io;
use std::path::Path;
use std::process::Output;
use std::time::Duration;

use assert_cmd::Command;
use serde::Deserialize;

#[derive(Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(from = "ByteFixture")]
pub struct Bytes(pub Vec<u8>);

#[derive(Deserialize)]
#[serde(untagged)]
enum ByteFixture {
    Text(String),
    Raw(Vec<u8>),
}

impl From<ByteFixture> for Bytes {
    fn from(value: ByteFixture) -> Self {
        match value {
            ByteFixture::Text(text) => Self(text.into_bytes()),
            ByteFixture::Raw(bytes) => Self(bytes),
        }
    }
}

impl std::fmt::Debug for Bytes {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "b\"{}\"", self.0.escape_ascii())
    }
}

impl Bytes {
    pub fn difference(&self, actual: &Self) -> Option<String> {
        if self == actual {
            return None;
        }
        let offset = self
            .0
            .iter()
            .zip(&actual.0)
            .position(|(a, b)| a != b)
            .unwrap_or(self.0.len().min(actual.0.len()));
        Some(format!(
            "byte offset {offset}, expected {self:?}, got {actual:?} (final LF: {} -> {})",
            self.0.ends_with(b"\n"),
            actual.0.ends_with(b"\n")
        ))
    }
}

pub fn run(command: &mut Command, dir: &Path, locale: &str, input: &[u8]) -> io::Result<Output> {
    command
        .current_dir(dir)
        .env("LC_ALL", locale)
        .env_remove("POSIXLY_CORRECT")
        .env_remove("LANGUAGE")
        .write_stdin(input)
        .timeout(Duration::from_secs(5))
        .output()
}
