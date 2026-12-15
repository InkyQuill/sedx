use crate::command::Command;
use crate::parser::address::parse_range;
use anyhow::{Result, bail};

#[allow(dead_code, reason = "public library API also compiled into the CLI")]
pub fn parse_group(cmd: &str) -> Result<Command> {
    let command = super::parse_single_command(cmd)?;
    if !matches!(command, Command::Group { .. }) {
        bail!("group command is missing opening '{{'");
    }
    Ok(command)
}

pub(super) fn parse_group_at<'a>(
    cmd: &'a str,
    pos: usize,
    depth: usize,
    check_brace_ambiguity: bool,
    parser: Option<&super::Parser>,
) -> Result<(Command, &'a str)> {
    if depth >= super::MAX_NESTING {
        bail!("group nesting exceeds {} levels", super::MAX_NESTING);
    }
    let (address, body) = super::split_at_command(cmd, pos, '{')?;
    let range = parse_range(address, super::uses_sed_regex(parser))?;
    let (commands, rest) = super::parse_commands(body, depth + 1, check_brace_ambiguity, parser)?;
    if commands.is_empty() {
        bail!("empty group: no commands inside braces");
    }
    Ok((Command::Group { range, commands }, rest))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn invalid_opening_positions_return_errors() {
        for pos in [1, 2, 4, usize::MAX] {
            assert!(parse_group_at("ép", pos, 0, true, None).is_err());
        }
    }

    #[test]
    fn excessive_nesting_returns_an_error() {
        let expr = "{".repeat(super::super::MAX_NESTING + 1);
        assert!(
            parse_group(&expr)
                .unwrap_err()
                .to_string()
                .contains("nesting")
        );
    }
}
