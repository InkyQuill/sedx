use crate::command::{Command, SubstitutionFlags};
use crate::file_processor::common::{delimit_replacement_references, prepare_replacement};
use crate::parser::address::{parse_range, scan_prefix};
use crate::parser::commands::{find_command_char, is_command_char};
use anyhow::{Result, anyhow, bail};

/// Parse a single contiguous occurrence number alongside the letter flags.
pub fn fold_substitution_flags(flags: &str) -> Result<SubstitutionFlags> {
    fold_flags(flags, false)
}

fn fold_flags(mut flags: &str, sed: bool) -> Result<SubstitutionFlags> {
    let mut out = SubstitutionFlags::default();
    let has_write = write_flag_offset(flags).is_some();
    while let Some(flag) = flags.chars().next() {
        if flag.is_ascii_digit() {
            if out.nth.is_some() {
                bail!("duplicate numeric substitution flag (use one number, e.g. 2g)");
            }
            let rest = flags.trim_start_matches(|c: char| c.is_ascii_digit());
            out.nth = Some(
                flags[..flags.len() - rest.len()]
                    .parse()
                    .map_err(|_| anyhow!("numeric substitution flag is too large"))?,
            );
            flags = rest;
            continue;
        }
        match flag {
            'm' | 'M' => out.multiline = true,
            ' ' | '\t' if sed || has_write => (),
            'w' => {
                let filename = super::io::line_filename(&flags[1..]);
                if filename.is_empty() {
                    bail!("substitution flag 'w' requires a filename");
                }
                out.write_filename = Some(filename.to_owned());
                break;
            }
            'g' => out.global = true,
            'p' => out.print = true,
            'i' | 'I' => out.case_insensitive = true,
            // check_substitution_tail excludes joined commands before
            // accepting legacy suffixes such as sg and 2s.
            's' => (),
            _ => {
                bail!(
                    "unknown substitution flag '{flag}' (expected g, p, i, I, m, M, w filename or a number)"
                )
            }
        }
        flags = &flags[flag.len_utf8()..];
    }
    Ok(out)
}

#[allow(dead_code, reason = "public library API also compiled into the CLI")]
pub fn parse_substitution(cmd: &str) -> Result<Command> {
    let (pos, _) = find_command_char(cmd)
        .filter(|&(_, ch)| ch == 's')
        .ok_or_else(|| anyhow!("Substitution command missing 's'"))?;
    let (_, fields) = super::split_at_command(cmd, pos, 's')?;
    check_substitution_tail(substitution_fields(fields, false)?.2, 0, true, None)?;
    parse_substitution_at(cmd, pos, None)
}

fn is_substitution_flag(ch: char) -> bool {
    matches!(ch, 'g' | 'p' | 'i' | 'I' | 'm' | 'M' | '0'..='9')
}

fn is_flag_or_blank(ch: char) -> bool {
    is_substitution_flag(ch) || matches!(ch, ' ' | '\t')
}

// The write operand consumes the rest of the physical script line.
pub(super) fn write_flag_offset(tail: &str) -> Option<usize> {
    let rest = tail.trim_start_matches(is_flag_or_blank);
    rest.starts_with('w').then_some(tail.len() - rest.len())
}

// A candidate substitution may itself end in a legacy suffix. Check only
// that suffix here, without looking for more fields in the following commands.
fn substitution_boundary<'a>(
    tail: &'a str,
    group_depth: usize,
    parser: Option<&super::Parser>,
) -> Option<&'a str> {
    if write_flag_offset(tail).is_some() {
        return Some(tail.find('\n').map_or("", |end| &tail[end..]));
    }
    let end = super::find_unescaped(tail, |ch| matches!(ch, ';' | '}' | '#')).unwrap_or(tail.len());
    let (suffix, rest) = tail.split_at(end);
    if suffix.trim_end().contains(char::is_whitespace)
        || check_substitution_tail(suffix, group_depth, false, parser).is_err()
    {
        return None;
    }
    Some(rest)
}

// Inspect the whole tail before splitting. An adjacent address or substitution
// can use a semicolon or closing brace within its fields.
pub(super) fn check_substitution_tail(
    tail: &str,
    group_depth: usize,
    check_brace_ambiguity: bool,
    parser: Option<&super::Parser>,
) -> Result<()> {
    if write_flag_offset(tail).is_some() {
        return Ok(());
    }
    let sed = super::uses_sed_regex(parser);
    if tail.trim_start_matches(is_flag_or_blank).starts_with('#') {
        return Ok(());
    }
    let after_flags = tail.trim_start_matches(is_substitution_flag);
    let flags = &tail[..tail.len() - after_flags.len()];
    let after_blanks = after_flags.trim_start_matches([' ', '\t']);
    if after_blanks.starts_with(['#', '\n']) || after_blanks.starts_with("\r\n") {
        return Ok(());
    }
    // The backslash makes a trailing lowercase 'i' the start of an insert command.
    let separator_error =
        || anyhow!("unexpected content after substitution command (expected ';')");
    if flags.ends_with('i') && after_flags.starts_with('\\') {
        return Err(separator_error());
    }
    // Trailing digits can begin either a match number or an address.
    let numeric_start = flags.trim_end_matches(|ch: char| ch.is_ascii_digit()).len();
    let next = &tail[numeric_start..];
    let (pos, _) = scan_prefix(next, sed)?;
    let address = &next[..pos];
    let missing_separator = match next[pos..].chars().next() {
        Some('s') => {
            let fields = &next[pos + 1..];
            // A digit alone can be a match number.
            let has_explicit_address = address.trim().chars().any(|ch| !ch.is_ascii_digit());
            let starts_substitution = fields.chars().next().is_some_and(|delimiter| {
                if group_depth != 0 && delimiter == '}' {
                    return check_brace_ambiguity
                        && substitution_fields(fields, sed).is_ok_and(|(_, _, tail)| {
                            substitution_boundary(tail, group_depth, parser).is_some_and(|rest| {
                                !rest.is_empty()
                                    && super::closes_enclosing_groups(rest, group_depth, parser)
                            })
                        });
                }
                if matches!(delimiter, ';' | '}') {
                    // A boundary character can itself open a substitution.
                    return substitution_fields(fields, sed).is_ok();
                }
                let end = super::find_unescaped(fields, |ch| matches!(ch, ';' | '}'))
                    .unwrap_or(fields.len());
                let field_prefix = &fields[..end];
                // A non-flag or a second delimiter before the boundary marks
                // a joined substitution, even if incomplete.
                if !field_prefix.trim_end().chars().all(is_substitution_flag)
                    || super::find_unescaped(&field_prefix[delimiter.len_utf8()..], |ch| {
                        ch == delimiter
                    })
                    .is_some()
                {
                    return true;
                }

                // The apparent suffix may open a field that spans the first
                // semicolon or brace. Require a command boundary after both
                // fields so "sg;s/g/g/" keeps its legacy interpretation.
                substitution_fields(fields, sed).is_ok_and(|(_, _, tail)| {
                    substitution_boundary(tail, group_depth, parser).is_some_and(|rest| {
                        rest.is_empty() || rest.starts_with([';', '#']) || group_depth != 0
                    })
                })
            });
            has_explicit_address || starts_substitution
        }
        Some(ch) if ch != '}' && is_command_char(ch) => {
            if address.is_empty() && next[pos..].trim_end().len() == ch.len_utf8() {
                bail!("unknown substitution flag '{ch}' (expected ';' before a command)");
            }
            true
        }
        // A pattern address belongs to a separate command even if the command
        // is missing or its letter is invalid.
        _ => address.contains(['/', '\\']),
    };
    if missing_separator {
        return Err(separator_error());
    }
    Ok(())
}

pub(super) fn parse_substitution_at(
    cmd: &str,
    pos: usize,
    parser: Option<&super::Parser>,
) -> Result<Command> {
    let (address, fields) = super::split_at_command(cmd, pos, 's')?;
    let sed = super::uses_sed_regex(parser);
    let (pattern, replacement, flags) = substitution_fields(fields, sed)?;
    let (flags, options, allow_blanks) = if let Some(write) = write_flag_offset(flags) {
        (
            flags.split('\n').next().unwrap_or_default(),
            &flags[..write],
            sed,
        )
    } else {
        let (flags, inline_comment) = flags
            .split_once('#')
            .map_or((flags, false), |(flags, _)| (flags, true));
        let allow_blanks = sed || inline_comment;
        // The CR in a physical CRLF can also be the closing delimiter.
        let flags = flags
            .strip_suffix("\r\n")
            .or_else(|| flags.strip_suffix('\n'))
            .unwrap_or(flags);
        if flags.contains('\r') {
            bail!("unknown substitution flag '\\r' (expected LF immediately after CR)");
        }
        let flags = if allow_blanks {
            flags
        } else {
            flags.trim_end()
        };
        if flags
            .contains(|ch: char| ch.is_whitespace() && !(allow_blanks && matches!(ch, ' ' | '\t')))
        {
            bail!("unexpected content after substitution command (expected ';')");
        }
        (flags, flags, allow_blanks)
    };
    let parsed_flags = if allow_blanks {
        fold_flags(flags, true)?
    } else {
        fold_substitution_flags(flags)?
    };
    if parser.is_some_and(|p| p.regex_flavor != crate::cli::RegexFlavor::PCRE) {
        if options.contains('s') {
            bail!("unknown substitution flag 's'");
        }
        if options.matches('g').count() > 1 || options.matches('p').count() > 1 {
            bail!("duplicate substitution flag");
        }
        if parsed_flags.nth == Some(0) {
            bail!("substitution number cannot be zero");
        }
    }
    if parser.is_some_and(|p| p.regex_flavor == crate::cli::RegexFlavor::PCRE)
        && parsed_flags.multiline
    {
        bail!("multiline flags require BRE or ERE mode");
    }
    let flags = parsed_flags;
    // Convert while the delimiter is known. The unflavored public parser
    // returns the original fields for callers inspecting syntax.
    let (pattern, replacement) = if let Some(parser) = parser {
        let delimiter = fields
            .chars()
            .next()
            .ok_or_else(|| anyhow!("missing delimiter"))?;
        if parser.regex_flavor != crate::cli::RegexFlavor::PCRE {
            if !delimiter.is_ascii() {
                bail!("delimiter character is not a single-byte character");
            }
            return Ok(Command::Substitution {
                pattern: super::unquote_field(pattern, delimiter, super::FieldKind::Pattern),
                replacement: super::unquote_field(
                    replacement,
                    delimiter,
                    super::FieldKind::Replacement,
                ),
                flags,
                range: parse_range(address, sed)?,
            });
        }
        let pattern = {
            convert_field(
                pattern,
                delimiter,
                |part| parser.convert_pattern(part),
                |out| out.push(delimiter),
            )
            .unwrap_or_else(|| parser.convert_pattern(pattern))
        };
        let replacement = convert_field(
            replacement,
            delimiter,
            |part| {
                let part = prepare_replacement(&parser.convert_replacement(part));
                // Preserve decoded backslashes through the engine's escape pass.
                delimit_replacement_references(&part).replace('\\', r"\\")
            },
            |out| {
                if delimiter == '$' {
                    out.push('$');
                }
                out.push(delimiter);
            },
        )
        .unwrap_or_else(|| parser.convert_replacement(replacement));
        (pattern, replacement)
    } else {
        (pattern.to_owned(), replacement.to_owned())
    };
    Ok(Command::Substitution {
        pattern,
        replacement,
        flags,
        range: parse_range(address, sed)?,
    })
}

// Return borrowed fields so locating their boundaries leaves regex and replacement escapes intact.
pub(super) fn substitution_fields(input: &str, sed: bool) -> Result<(&str, &str, &str)> {
    let delimiter = input
        .chars()
        .next()
        .ok_or_else(|| anyhow!("missing delimiter after 's'"))?;
    let pattern = &input[delimiter.len_utf8()..];
    let pattern_end = super::find_field_end(pattern, delimiter, true, sed).ok_or_else(|| {
        anyhow!("missing closing delimiter: missing second '{delimiter}' delimiter after pattern")
    })?;
    let replacement = &pattern[pattern_end + delimiter.len_utf8()..];
    let replacement_end =
        super::find_field_end(replacement, delimiter, false, sed).ok_or_else(|| {
            anyhow!(
                "missing closing delimiter: missing third '{delimiter}' delimiter after replacement"
            )
        })?;
    Ok((
        &pattern[..pattern_end],
        &replacement[..replacement_end],
        &replacement[replacement_end + delimiter.len_utf8()..],
    ))
}

// Only an unpaired backslash quotes the delimiter. Convert the intervening
// runs independently so a quoted delimiter cannot become a backreference.
fn convert_field(
    field: &str,
    delimiter: char,
    convert: impl Fn(&str) -> String,
    literal: impl Fn(&mut String),
) -> Option<String> {
    let mut chars = field.char_indices();
    let mut start = 0;
    let mut out = String::new();
    while let Some((pos, ch)) = chars.next() {
        if ch == '\\'
            && let Some((end, escaped)) = chars.next()
            && escaped == delimiter
        {
            out.push_str(&convert(&field[start..pos]));
            literal(&mut out);
            start = end + delimiter.len_utf8();
        }
    }
    if start == 0 {
        return None;
    }
    out.push_str(&convert(&field[start..]));
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::parse_substitution;

    #[test]
    fn only_a_crlf_terminator_is_allowed_in_the_flag_suffix() {
        for script in ["s/1/X/", "s/1/X/g\r\n", "s/1/X\r/"] {
            assert!(parse_substitution(script).is_ok(), "{script:?}");
        }
        for script in ["s/1/X/\r", "s/1/X/g\r", "s/1/X/\r\r\n"] {
            let error = parse_substitution(script).unwrap_err();
            assert!(
                error
                    .to_string()
                    .contains(r"unknown substitution flag '\r'")
            );
        }
    }
}
