use crate::command::{Command, SubstitutionFlags};
use crate::parser::address::{parse_optional_range, scan_address_prefix};
use crate::parser::commands::{find_command_char, is_command_char};
use anyhow::{Result, anyhow, bail};

/// Fold a raw sed-flag character sequence into a SubstitutionFlags value.
pub fn fold_substitution_flags(flags: &[char]) -> SubstitutionFlags {
    let mut out = SubstitutionFlags::default();
    for flag in flags {
        match flag {
            'g' => out.global = true,
            'p' => out.print = true,
            'i' | 'I' => out.case_insensitive = true,
            '0'..='9' => {
                // ASCII digit guaranteed by the arm's pattern; to_digit can't fail.
                out.nth = Some(flag.to_digit(10).unwrap() as usize);
            }
            _ => {} // Ignore unknown flags
        }
    }
    out
}

#[allow(dead_code, reason = "public library API also compiled into the CLI")]
pub fn parse_substitution(cmd: &str) -> Result<Command> {
    let (pos, _) = find_command_char(cmd)
        .filter(|&(_, ch)| ch == 's')
        .ok_or_else(|| anyhow!("Substitution command missing 's'"))?;
    let (_, fields) = super::split_at_command(cmd, pos, 's')?;
    check_substitution_tail(substitution_fields(fields)?.2, 0, true)?;
    parse_substitution_at(cmd, pos)
}

fn is_substitution_flag(ch: char) -> bool {
    matches!(ch, 'g' | 'p' | 'i' | 'I' | '0'..='9')
}

// A candidate substitution may itself end in a legacy suffix. Check only
// that suffix here, without looking for more fields in the following commands.
fn substitution_boundary(tail: &str, group_depth: usize) -> Option<&str> {
    let end = super::find_unescaped(tail, |ch| matches!(ch, ';' | '}')).unwrap_or(tail.len());
    let (suffix, rest) = tail.split_at(end);
    if suffix.trim_end().contains(char::is_whitespace)
        || check_substitution_tail(suffix, group_depth, false).is_err()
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
) -> Result<()> {
    let after_flags = tail.trim_start_matches(is_substitution_flag);
    let flags = &tail[..tail.len() - after_flags.len()];
    // The backslash makes a trailing lowercase 'i' the start of an insert command.
    let separator_error =
        || anyhow!("unexpected content after substitution command (expected ';')");
    if flags.ends_with('i') && after_flags.starts_with('\\') {
        return Err(separator_error());
    }
    // Trailing digits can begin either a match number or an address.
    let numeric_start = flags.trim_end_matches(|ch: char| ch.is_ascii_digit()).len();
    let next = &tail[numeric_start..];
    let (pos, _) = scan_address_prefix(next)?;
    let address = &next[..pos];
    let missing_separator = match next[pos..].chars().next() {
        Some('s') => {
            let fields = &next[pos + 1..];
            // A digit alone can be a match number.
            let has_explicit_address = address.trim().chars().any(|ch| !ch.is_ascii_digit());
            let starts_substitution = fields.chars().next().is_some_and(|delimiter| {
                if group_depth != 0 && delimiter == '}' {
                    return check_brace_ambiguity
                        && substitution_fields(fields).is_ok_and(|(_, _, tail)| {
                            substitution_boundary(tail, group_depth).is_some_and(|rest| {
                                !rest.is_empty()
                                    && super::closes_enclosing_groups(rest, group_depth)
                            })
                        });
                }
                if matches!(delimiter, ';' | '}') {
                    // A boundary character can itself open a substitution.
                    return substitution_fields(fields).is_ok();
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
                substitution_fields(fields).is_ok_and(|(_, _, tail)| {
                    substitution_boundary(tail, group_depth).is_some_and(|rest| {
                        rest.is_empty() || rest.starts_with(';') || group_depth != 0
                    })
                })
            });
            has_explicit_address || starts_substitution
        }
        Some(ch) if ch != '}' && is_command_char(ch) => true,
        // A pattern address belongs to a separate command even if the command
        // is missing or its letter is invalid.
        _ => address.contains(['/', '\\']),
    };
    if missing_separator {
        return Err(separator_error());
    }
    Ok(())
}

pub(super) fn parse_substitution_at(cmd: &str, pos: usize) -> Result<Command> {
    let (address, fields) = super::split_at_command(cmd, pos, 's')?;
    let (pattern, replacement, flags) = substitution_fields(fields)?;
    let flags = flags.trim_end();
    if flags.contains(char::is_whitespace) {
        bail!("unexpected content after substitution command (expected ';')");
    }
    Ok(Command::Substitution {
        pattern: pattern.to_string(),
        replacement: replacement.to_string(),
        flags: fold_substitution_flags(&flags.chars().collect::<Vec<_>>()),
        range: parse_optional_range(address)?,
    })
}

// Return borrowed fields so locating their boundaries leaves regex and replacement escapes intact.
pub(super) fn substitution_fields(input: &str) -> Result<(&str, &str, &str)> {
    let delimiter = input
        .chars()
        .next()
        .ok_or_else(|| anyhow!("missing delimiter after 's'"))?;
    let pattern = &input[delimiter.len_utf8()..];
    let pattern_end = super::find_unescaped(pattern, |ch| ch == delimiter).ok_or_else(|| {
        anyhow!("missing closing delimiter: missing second '{delimiter}' delimiter after pattern")
    })?;
    let replacement = &pattern[pattern_end + delimiter.len_utf8()..];
    let replacement_end =
        super::find_unescaped(replacement, |ch| ch == delimiter).ok_or_else(|| {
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
