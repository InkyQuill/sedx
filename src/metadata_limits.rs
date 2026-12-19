use crate::{path_policy::open_regular_file, terminal_text::visible_path};
use anyhow::{Context, Result};
use std::fmt;
use std::fs::File;
use std::io::Read;
use std::path::Path;

#[derive(Debug)]
pub(crate) struct MetadataLimit(pub(crate) String);

impl fmt::Display for MetadataLimit {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.0)
    }
}

impl std::error::Error for MetadataLimit {}

pub(crate) fn check_bytes(path: &Path, size: u64, limit: u64) -> Result<()> {
    if size > limit {
        return Err(MetadataLimit(format!(
            "{} exceeds its limit of {limit} bytes (at least {size} bytes). Preserve a copy before repairing the record or recovering it manually.",
            visible_path(path)
        ))
        .into());
    }
    Ok(())
}

pub(crate) fn read_bytes(path: &Path, limit: u64) -> Result<Vec<u8>> {
    read_open_file(&open_regular_file(path)?, path, limit)
        .with_context(|| format!("Cannot read {}", visible_path(path)))
}

pub(crate) fn read_open_file(file: &File, path: &Path, limit: u64) -> Result<Vec<u8>> {
    check_bytes(path, file.metadata()?.len(), limit)?;
    read_bounded(file, path, limit)
}

fn read_bounded(reader: impl Read, path: &Path, limit: u64) -> Result<Vec<u8>> {
    let mut bytes = Vec::new();
    reader.take(limit + 1).read_to_end(&mut bytes)?;
    check_bytes(path, bytes.len() as u64, limit)?;
    Ok(bytes)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{Cursor, Seek, Write};

    #[test]
    fn growth_after_length_check_is_rejected_after_one_extra_byte() {
        let path = Path::new("operation.json");
        let mut file = tempfile::tempfile().unwrap();
        file.write_all(b"1234").unwrap();
        file.rewind().unwrap();
        check_bytes(path, file.metadata().unwrap().len(), 4).unwrap();
        let mut writer = file.try_clone().unwrap();
        writer.seek(std::io::SeekFrom::End(0)).unwrap();
        writer.write_all(b"567890").unwrap();
        file.rewind().unwrap();
        assert!(
            read_bounded(&mut file, path, 4)
                .unwrap_err()
                .is::<MetadataLimit>()
        );
        assert_eq!(file.stream_position().unwrap(), 5);
    }

    #[test]
    fn bounded_read_accepts_inclusive_limit() {
        for size in [3, 4, 5] {
            let path = Path::new("config.toml");
            let input = vec![b' '; size];
            let result = read_bounded(Cursor::new(&input), path, 4);
            if size <= 4 {
                assert_eq!(result.unwrap(), input);
            } else {
                assert!(result.unwrap_err().is::<MetadataLimit>());
            }
        }
    }
}
