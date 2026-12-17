use std::borrow::Cow;
use std::fmt::Write as _;
use std::path::Path;

/// Render a user-supplied field before composing or styling a report.
pub(crate) fn visible(text: &str) -> Cow<'_, str> {
    escape(text, false)
}

/// Retain the layout of composed diagnostics and report records.
pub(crate) fn visible_lines(text: &str) -> Cow<'_, str> {
    escape(text, true)
}

/// Render spooled records without losing the values of invalid UTF-8 bytes.
#[allow(dead_code, reason = "used by CLI preview spooling")]
pub(crate) fn write_visible_records(
    mut writer: impl std::io::Write,
    bytes: &[u8],
) -> std::io::Result<()> {
    for chunk in bytes.utf8_chunks() {
        writer.write_all(visible_lines(chunk.valid()).as_bytes())?;
        for byte in chunk.invalid() {
            write!(writer, "\\x{byte:02x}")?;
        }
    }
    Ok(())
}

pub(crate) fn visible_path(path: &Path) -> String {
    visible(&path.to_string_lossy()).into_owned()
}

fn escape(text: &str, keep_newlines: bool) -> Cow<'_, str> {
    let needs_escape = |ch: char| ch.is_control() && !(keep_newlines && ch == '\n');
    let Some(start) = text.find(needs_escape) else {
        return Cow::Borrowed(text);
    };
    let mut rendered = String::with_capacity(text.len());
    rendered.push_str(&text[..start]);
    for ch in text[start..].chars() {
        match ch {
            '\n' if !keep_newlines => rendered.push_str(r"\n"),
            '\r' => rendered.push_str(r"\r"),
            '\t' => rendered.push_str(r"\t"),
            ch if needs_escape(ch) => {
                let _ = write!(rendered, "\\x{:02x}", u32::from(ch));
            }
            ch => rendered.push(ch),
        }
    }
    Cow::Owned(rendered)
}
