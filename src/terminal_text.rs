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

/// Keep ordinary paths verbatim and use a quoted form for exceptional paths.
#[allow(dead_code, reason = "used by CLI path queries")]
pub(crate) fn single_line_path(path: &Path) -> Cow<'_, str> {
    if let Some(text) = path.to_str()
        && !text.starts_with('"')
        && !text.chars().any(char::is_control)
    {
        return Cow::Borrowed(text);
    }

    let mut quoted = String::from("\"");
    for chunk in path.as_os_str().as_encoded_bytes().utf8_chunks() {
        for ch in chunk.valid().chars() {
            if ch.is_control() || matches!(ch, '"' | '\\') {
                quoted.extend(ch.escape_debug());
            } else {
                quoted.push(ch);
            }
        }
        for byte in chunk.invalid() {
            let _ = write!(quoted, "\\x{byte:02x}");
        }
    }
    quoted.push('"');
    Cow::Owned(quoted)
}

#[cfg(all(test, unix))]
#[test]
fn single_line_path_distinguishes_controls_literals_and_non_utf8_bytes() {
    use std::ffi::OsStr;
    use std::os::unix::ffi::OsStrExt;

    for (bytes, expected) in [
        (
            &b"home with spaces/.sedx/sedx.log"[..],
            r#"home with spaces/.sedx/sedx.log"#,
        ),
        (
            &b"home\n\r/.sedx/sedx.log"[..],
            r#""home\n\r/.sedx/sedx.log""#,
        ),
        (
            &b"home\\n\\r/.sedx/sedx.log"[..],
            r#"home\n\r/.sedx/sedx.log"#,
        ),
        (&b"\"home\\n\\r\""[..], r#""\"home\\n\\r\"""#),
        (&b"home\xff"[..], r#""home\xff""#),
    ] {
        assert_eq!(
            single_line_path(Path::new(OsStr::from_bytes(bytes))),
            expected
        );
    }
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

/// Quote a path for a copyable shell command while keeping controls visible.
#[allow(dead_code, reason = "used by CLI diagnostics")]
pub(crate) fn shell_path_arg(path: &Path) -> String {
    #[cfg(unix)]
    {
        use std::os::unix::ffi::OsStrExt;

        if let Some(path) = path
            .to_str()
            .filter(|path| !path.chars().any(char::is_control))
        {
            return format!("'{}'", path.replace('\'', "'\\''"));
        }
        // ANSI-C quoting reconstructs the original path bytes in Bash and Zsh.
        let mut quoted = String::from("$'");
        for chunk in path.as_os_str().as_bytes().utf8_chunks() {
            for ch in chunk.valid().chars() {
                match ch {
                    '\'' => quoted.push_str("\\'"),
                    '\\' => quoted.push_str("\\\\"),
                    ch if ch.is_control() => {
                        for byte in ch.encode_utf8(&mut [0; 4]).as_bytes() {
                            let _ = write!(quoted, "\\{byte:03o}");
                        }
                    }
                    ch => quoted.push(ch),
                }
            }
            for byte in chunk.invalid() {
                let _ = write!(quoted, "\\{byte:03o}");
            }
        }
        quoted.push('\'');
        quoted
    }
    #[cfg(windows)]
    {
        use std::os::windows::ffi::OsStrExt;

        if let Some(path) = path
            .to_str()
            .filter(|path| !path.chars().any(char::is_control))
        {
            return format!("'{}'", path.replace('\'', "''"));
        }
        // PowerShell reconstructs the original UTF-16 argument.
        let units = path
            .as_os_str()
            .encode_wide()
            .map(|unit| unit.to_string())
            .collect::<Vec<_>>();
        format!("(-join [char[]]@({}))", units.join(","))
    }
}
