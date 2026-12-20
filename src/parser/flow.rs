use crate::command::Command;
use crate::parser::address::parse_range;
use crate::parser::errors::format_parse_error;
use anyhow::{Result, anyhow};

#[allow(dead_code, reason = "public library API also compiled into the CLI")]
pub fn parse_label(cmd: &str) -> Result<Command> {
    parse_label_with_dialect(cmd.trim(), false)
}

pub(super) fn parse_label_with_dialect(cmd: &str, sed: bool) -> Result<Command> {
    // Remove the leading ':'
    let label_name = trim_label(
        cmd.strip_prefix(':')
            .ok_or_else(|| anyhow!("Label command missing ':'"))?,
        sed,
    );

    if label_name.is_empty() {
        return Err(anyhow!(
            "{}",
            format_parse_error(
                cmd,
                Some(1),
                "label name cannot be empty",
                Some(
                    "Label definition format: :labelname\nExample: :loop\n         :end\n         :retry\nNote: Label names are limited to 8 characters (GNU sed compatibility)"
                ),
            )
        ));
    }

    // GNU sed restricts label names to max 8 characters
    let label_char_count = label_name.chars().count();
    if label_char_count > 8 {
        let truncated_suggestion: String = label_name.chars().take(8).collect();
        return Err(anyhow!(
            "{}",
            format_parse_error(
                cmd,
                None,
                &format!("label name '{}' is too long (max 8 characters)", label_name),
                Some(&format!(
                    "Shorten the label name to 8 characters or less.\nSuggestion: {} (truncated)",
                    truncated_suggestion
                )),
            )
        ));
    }

    Ok(Command::Label {
        name: label_name.to_string(),
    })
}

#[allow(dead_code, reason = "public library API also compiled into the CLI")]
pub fn parse_branch(cmd: &str) -> Result<Command> {
    parse_flow(cmd, flow_position(cmd, 'b')?, 'b', false)
}

#[allow(dead_code, reason = "public library API also compiled into the CLI")]
pub fn parse_test(cmd: &str) -> Result<Command> {
    parse_flow(cmd, flow_position(cmd, 't')?, 't', false)
}

#[allow(dead_code, reason = "public library API also compiled into the CLI")]
pub fn parse_test_false(cmd: &str) -> Result<Command> {
    parse_flow(cmd, flow_position(cmd, 'T')?, 'T', false)
}

#[allow(dead_code, reason = "public library API also compiled into the CLI")]
fn flow_position(cmd: &str, expected: char) -> Result<usize> {
    super::commands::find_command_char(cmd)
        .filter(|&(_, ch)| ch == expected)
        .map(|(pos, _)| pos)
        .ok_or_else(|| anyhow!("Flow command missing '{expected}'"))
}

pub(super) fn parse_flow(cmd: &str, pos: usize, expected: char, sed: bool) -> Result<Command> {
    let (address, label) = super::split_at_command(cmd, pos, expected)?;
    let range = parse_range(address, sed)?;
    let label = Some(trim_label(label, sed))
        .filter(|label| !label.is_empty())
        .map(str::to_owned);
    match expected {
        'b' => Ok(Command::Branch { label, range }),
        't' => Ok(Command::Test { label, range }),
        'T' => Ok(Command::TestFalse { label, range }),
        _ => Err(anyhow!("Invalid flow command '{expected}'")),
    }
}

fn trim_label(label: &str, sed: bool) -> &str {
    if sed {
        label.trim_matches([' ', '\t'])
    } else {
        label.trim()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn invalid_command_positions_return_errors() {
        for pos in [1, 2, 4, usize::MAX] {
            assert!(parse_flow("éb", pos, 't', false).is_err());
        }
    }
}
