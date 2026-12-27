use super::{ChangeType, LineChange, PatternEdit, SelectedPrefix, Sources};
use std::io::{self, Read, Write};

fn invalid(message: &'static str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message)
}

fn write_u8(writer: &mut impl Write, value: u8) -> io::Result<()> {
    writer.write_all(&[value])
}

fn write_usize(writer: &mut impl Write, value: usize) -> io::Result<()> {
    writer.write_all(
        &u64::try_from(value)
            .map_err(|_| invalid("index exceeds u64"))?
            .to_le_bytes(),
    )
}

fn write_option_usize(writer: &mut impl Write, value: Option<usize>) -> io::Result<()> {
    write_u8(writer, u8::from(value.is_some()))?;
    if let Some(value) = value {
        write_usize(writer, value)?;
    }
    Ok(())
}

fn write_string(writer: &mut impl Write, value: &str) -> io::Result<()> {
    write_usize(writer, value.len())?;
    writer.write_all(value.as_bytes())
}

fn write_option_string(writer: &mut impl Write, value: Option<&str>) -> io::Result<()> {
    write_u8(writer, u8::from(value.is_some()))?;
    if let Some(value) = value {
        write_string(writer, value)?;
    }
    Ok(())
}

struct Decoder<R> {
    reader: R,
}

impl<R: Read> Decoder<R> {
    fn read_u8(&mut self) -> io::Result<Option<u8>> {
        let mut byte = [0];
        loop {
            match self.reader.read(&mut byte) {
                Ok(0) => return Ok(None),
                Ok(_) => return Ok(Some(byte[0])),
                Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
                Err(error) => return Err(error),
            }
        }
    }

    fn required_u8(&mut self) -> io::Result<u8> {
        self.read_u8()?
            .ok_or_else(|| io::Error::from(io::ErrorKind::UnexpectedEof))
    }

    fn read_usize(&mut self) -> io::Result<Option<usize>> {
        let Some(first) = self.read_u8()? else {
            return Ok(None);
        };
        let mut bytes = [0; 8];
        bytes[0] = first;
        self.reader.read_exact(&mut bytes[1..])?;
        let value = usize::try_from(u64::from_le_bytes(bytes))
            .map_err(|_| invalid("index exceeds usize"))?;
        Ok(Some(value))
    }

    fn usize(&mut self) -> io::Result<usize> {
        self.read_usize()?
            .ok_or_else(|| io::Error::from(io::ErrorKind::UnexpectedEof))
    }

    fn option_usize(&mut self) -> io::Result<Option<usize>> {
        match self.required_u8()? {
            0 => Ok(None),
            1 => self.usize().map(Some),
            _ => Err(invalid("invalid optional index tag")),
        }
    }

    fn string(&mut self) -> io::Result<String> {
        let len = self.usize()?;
        let mut bytes = Vec::new();
        bytes
            .try_reserve_exact(len)
            .map_err(|_| invalid("string exceeds allocatable memory"))?;
        self.reader
            .by_ref()
            .take(len as u64)
            .read_to_end(&mut bytes)?;
        if bytes.len() != len {
            return Err(io::Error::from(io::ErrorKind::UnexpectedEof));
        }
        String::from_utf8(bytes).map_err(|_| invalid("record text is not UTF-8"))
    }

    fn option_string(&mut self) -> io::Result<Option<String>> {
        match self.required_u8()? {
            0 => Ok(None),
            1 => self.string().map(Some),
            _ => Err(invalid("invalid optional string tag")),
        }
    }

    fn sources(&mut self) -> io::Result<Sources> {
        match self.required_u8()? {
            0 => Ok(Sources::Missing),
            1 => self.option_usize().map(Sources::Single),
            2 => {
                let len = self.usize()?;
                let mut sources = Vec::new();
                sources
                    .try_reserve_exact(len)
                    .map_err(|_| invalid("source list exceeds allocatable memory"))?;
                for _ in 0..len {
                    sources.push(self.option_usize()?);
                }
                Ok(Sources::Multiple(sources))
            }
            _ => Err(invalid("invalid source-list tag")),
        }
    }
}

fn write_sources(writer: &mut impl Write, sources: &Sources) -> io::Result<()> {
    match sources {
        Sources::Missing => write_u8(writer, 0),
        Sources::Single(source) => {
            write_u8(writer, 1)?;
            write_option_usize(writer, *source)
        }
        Sources::Multiple(sources) => {
            write_u8(writer, 2)?;
            write_usize(writer, sources.len())?;
            for source in sources {
                write_option_usize(writer, *source)?;
            }
            Ok(())
        }
    }
}

pub(crate) fn write_change(writer: &mut impl Write, change: &LineChange) -> io::Result<()> {
    write_usize(writer, change.line_number)?;
    write_u8(
        writer,
        match change.change_type {
            ChangeType::Unchanged => 0,
            ChangeType::Modified => 1,
            ChangeType::Added => 2,
            ChangeType::Deleted => 3,
        },
    )?;
    write_string(writer, &change.content)?;
    write_option_string(writer, change.old_content.as_deref())
}

pub(crate) fn read_change(reader: &mut impl Read) -> io::Result<Option<LineChange>> {
    let mut decoder = Decoder { reader };
    let Some(line_number) = decoder.read_usize()? else {
        return Ok(None);
    };
    let change_type = match decoder.required_u8()? {
        0 => ChangeType::Unchanged,
        1 => ChangeType::Modified,
        2 => ChangeType::Added,
        3 => ChangeType::Deleted,
        _ => return Err(invalid("invalid change-type tag")),
    };
    Ok(Some(LineChange {
        line_number,
        change_type,
        content: decoder.string()?,
        old_content: decoder.option_string()?,
    }))
}

pub(in crate::file_processor) fn write_edit(
    writer: &mut impl Write,
    edit: &PatternEdit,
) -> io::Result<()> {
    write_usize(writer, edit.input.start)?;
    write_usize(writer, edit.input.end)?;
    write_usize(writer, edit.output.start)?;
    write_usize(writer, edit.output.end)?;
    write_option_usize(writer, edit.replacement)?;
    write_option_usize(writer, edit.selection.as_ref().map(Vec::len))?;
    if let Some(selection) = &edit.selection {
        for prefix in selection {
            write_usize(writer, prefix.output_start)?;
            write_sources(writer, &prefix.sources)?;
        }
    }
    Ok(())
}

pub(in crate::file_processor) fn read_edit(
    reader: &mut impl Read,
) -> io::Result<Option<PatternEdit>> {
    let mut decoder = Decoder { reader };
    let Some(input_start) = decoder.read_usize()? else {
        return Ok(None);
    };
    let input_end = decoder.usize()?;
    let output_start = decoder.usize()?;
    let output_end = decoder.usize()?;
    let replacement = decoder.option_usize()?;
    let selection = match decoder.required_u8()? {
        0 => None,
        1 => {
            let len = decoder.usize()?;
            let mut prefixes = Vec::new();
            prefixes
                .try_reserve_exact(len)
                .map_err(|_| invalid("selection exceeds allocatable memory"))?;
            for _ in 0..len {
                prefixes.push(SelectedPrefix {
                    output_start: decoder.usize()?,
                    sources: decoder.sources()?,
                });
            }
            Some(prefixes)
        }
        _ => return Err(invalid("invalid selection tag")),
    };
    Ok(Some(PatternEdit {
        input: input_start..input_end,
        output: output_start..output_end,
        replacement,
        selection,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn records_round_trip_and_reject_truncation() {
        let edit = PatternEdit {
            input: 2..4,
            output: 5..8,
            replacement: Some(6),
            selection: Some(vec![
                SelectedPrefix {
                    output_start: 5,
                    sources: Sources::Single(Some(2)),
                },
                SelectedPrefix {
                    output_start: 6,
                    sources: Sources::Multiple(vec![Some(2), None, Some(3)]),
                },
                SelectedPrefix {
                    output_start: 7,
                    sources: Sources::Missing,
                },
            ]),
        };
        let change = LineChange {
            line_number: 6,
            change_type: ChangeType::Modified,
            content: "new\n".into(),
            old_content: Some("old\n".into()),
        };
        let mut bytes = Vec::new();
        write_edit(&mut bytes, &edit).unwrap();
        write_change(&mut bytes, &change).unwrap();

        let mut reader = bytes.as_slice();
        let actual = read_edit(&mut reader).unwrap().unwrap();
        assert_eq!(actual.input, edit.input);
        assert_eq!(actual.output, edit.output);
        assert_eq!(actual.replacement, edit.replacement);
        let prefixes = actual.selection.unwrap();
        assert_eq!(prefixes.len(), 3);
        assert_eq!(prefixes[0].sources.as_slice(), [Some(2)]);
        assert_eq!(prefixes[1].sources.as_slice(), [Some(2), None, Some(3)]);
        assert_eq!(prefixes[2].sources.as_slice(), []);
        let actual = read_change(&mut reader).unwrap().unwrap();
        assert_eq!(actual.line_number, change.line_number);
        assert_eq!(actual.change_type, change.change_type);
        assert_eq!(actual.content, change.content);
        assert_eq!(actual.old_content, change.old_content);
        assert!(reader.is_empty());

        let mut change_bytes = Vec::new();
        write_change(&mut change_bytes, &change).unwrap();
        change_bytes.truncate(change_bytes.len() - 1);
        assert_eq!(
            read_change(&mut change_bytes.as_slice())
                .unwrap_err()
                .kind(),
            io::ErrorKind::UnexpectedEof
        );
    }
}
