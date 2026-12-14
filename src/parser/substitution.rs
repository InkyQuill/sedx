use crate::command::{Command, SubstitutionFlags};
use crate::parser::address::parse_optional_range;
use crate::parser::commands::find_command_char;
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
    parse_substitution_at(cmd, pos)
}

pub(super) fn parse_substitution_at(cmd: &str, pos: usize) -> Result<Command> {
    let (address, fields) = super::split_at_command(cmd, pos, 's')?;
    let (pattern, replacement, flags) = substitution_fields(fields)?;
    let flags = flags.trim_end();
    // Unknown flags are still ignored, but a second set of substitution fields
    // after any recognized flags requires a command separator.
    let next_substitution = flags
        .trim_start_matches(|ch| matches!(ch, 'g' | 'p' | 'i' | 'I' | '0'..='9'))
        .strip_prefix('s');
    if flags.contains(char::is_whitespace)
        || next_substitution.is_some_and(|fields| substitution_fields(fields).is_ok())
    {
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
