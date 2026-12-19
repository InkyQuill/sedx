use crate::command::{Address, Command};
use crate::parser::address::{parse_address_field, parse_address_for, parse_range};
use crate::parser::errors::format_parse_error;
use anyhow::{Result, anyhow};

pub fn find_command_char(cmd: &str) -> Option<(usize, char)> {
    let (pos, _) = super::address::scan_address_prefix(cmd).ok()?;
    let ch = cmd[pos..].chars().next()?;
    is_command_char(ch).then_some((pos, ch))
}

pub(super) fn is_command_char(ch: char) -> bool {
    "sydpqQiachHgGxnNPD:btT=lFzrRwW{}".contains(ch)
}

#[allow(dead_code, reason = "public library API also compiled into the CLI")]
pub fn parse_delete(cmd: &str) -> Result<Command> {
    let (pos, _) = find_command_char(cmd).ok_or_else(|| anyhow!("Delete command missing 'd'"))?;
    parse_delete_at(cmd, pos, false)
}

pub(super) fn parse_delete_at(cmd: &str, pos: usize, sed: bool) -> Result<Command> {
    let range = parse_range(&cmd[..pos], sed)?.unwrap_or((Address::Any, Address::Any));
    Ok(Command::Delete { range })
}

#[allow(dead_code, reason = "public library API also compiled into the CLI")]
pub fn parse_print(cmd: &str) -> Result<Command> {
    let (pos, _) = find_command_char(cmd).ok_or_else(|| anyhow!("Print command missing 'p'"))?;
    parse_print_at(cmd, pos, false)
}

pub(super) fn parse_print_at(cmd: &str, pos: usize, sed: bool) -> Result<Command> {
    let range = parse_range(&cmd[..pos], sed)?.unwrap_or((Address::Any, Address::Any));
    Ok(Command::Print { range })
}

#[allow(dead_code, reason = "public library API also compiled into the CLI")]
pub fn parse_quit(cmd: &str) -> Result<Command> {
    parse_quit_command(cmd, 'q')
}

pub(super) fn parse_quit_at(cmd: &str, pos: usize, sed: bool) -> Result<Command> {
    let (address, status) = parse_quit_arguments(cmd, pos, sed, 'q')?;
    Ok(Command::Quit { address, status })
}

#[allow(dead_code, reason = "public library API also compiled into the CLI")]
pub fn parse_quit_without_print(cmd: &str) -> Result<Command> {
    parse_quit_command(cmd, 'Q')
}

pub(super) fn parse_quit_without_print_at(cmd: &str, pos: usize, sed: bool) -> Result<Command> {
    let (address, status) = parse_quit_arguments(cmd, pos, sed, 'Q')?;
    Ok(Command::QuitWithoutPrint { address, status })
}

fn parse_quit_command(cmd: &str, expected: char) -> Result<Command> {
    match super::parse_single_command(cmd)? {
        command @ Command::Quit { .. } if expected == 'q' => Ok(command),
        command @ Command::QuitWithoutPrint { .. } if expected == 'Q' => Ok(command),
        _ => Err(anyhow!("expected command '{expected}'")),
    }
}

fn parse_quit_arguments(
    cmd: &str,
    pos: usize,
    sed: bool,
    command: char,
) -> Result<(Option<Address>, u8)> {
    let (address, arguments) = super::split_at_command(cmd, pos, command)?;
    let address = if address.trim().is_empty() {
        None
    } else {
        Some(parse_address_for(address, sed)?)
    };
    let mut status = 0i32;
    // GNU sed saturates the decimal operand at INT_MAX. The process status
    // observed by the caller is the low eight bits.
    for digit in arguments.trim_matches([' ', '\t']).bytes() {
        if !digit.is_ascii_digit() {
            return Err(anyhow!("invalid exit status after '{command}' command"));
        }
        status = status
            .saturating_mul(10)
            .saturating_add(i32::from(digit - b'0'));
    }
    Ok((address, status as u8))
}

#[allow(dead_code, reason = "public library API also compiled into the CLI")]
pub fn parse_insert(cmd: &str) -> Result<Command> {
    let pos = find_command_char(cmd)
        .filter(|&(_, ch)| ch == 'i')
        .map_or(cmd.len(), |(pos, _)| pos);
    parse_insert_at(cmd, pos, false)
}

pub(super) fn parse_insert_at(cmd: &str, pos: usize, sed: bool) -> Result<Command> {
    let Some((addr_part, text)) = super::split_at_command(cmd, pos, 'i')
        .ok()
        .and_then(|(address, rest)| Some((address, rest.strip_prefix('\\')?)))
    else {
        let suggestion = if cmd.contains('i') && !cmd.contains("i\\") {
            Some(
                "Insert command requires a backslash after 'i':\n  Format: [address]i\\text\n  Example: 5i\\INSERTED LINE\n  Example: /pattern/i\\New line before match",
            )
        } else {
            None
        };
        return Err(anyhow!(
            "{}",
            format_parse_error(cmd, None, "invalid insert command format", suggestion)
        ));
    };

    let text = text.strip_prefix('\n').unwrap_or(text);

    let address = parse_address_field(addr_part, sed, false)?.unwrap_or(Address::Any);

    Ok(Command::Insert {
        text: super::decode_command_text(text, false)?.0,
        address,
    })
}

#[allow(dead_code, reason = "public library API also compiled into the CLI")]
pub fn parse_append(cmd: &str) -> Result<Command> {
    let pos = find_command_char(cmd)
        .filter(|&(_, ch)| ch == 'a')
        .map_or(cmd.len(), |(pos, _)| pos);
    parse_append_at(cmd, pos, false)
}

pub(super) fn parse_append_at(cmd: &str, pos: usize, sed: bool) -> Result<Command> {
    let Some((addr_part, text)) = super::split_at_command(cmd, pos, 'a')
        .ok()
        .and_then(|(address, rest)| Some((address, rest.strip_prefix('\\')?)))
    else {
        let suggestion = if cmd.contains('a') && !cmd.contains("a\\") {
            Some(
                "Append command requires a backslash after 'a':\n  Format: [address]a\\text\n  Example: 5a\\APPENDED LINE\n  Example: /pattern/a\\New line after match",
            )
        } else {
            None
        };
        return Err(anyhow!(
            "{}",
            format_parse_error(cmd, None, "invalid append command format", suggestion)
        ));
    };

    let text = text.strip_prefix('\n').unwrap_or(text);

    let address = parse_address_field(addr_part, sed, false)?.unwrap_or(Address::Any);

    let (text, joins_next) = super::decode_command_text(text, true)?;
    Ok(Command::Append {
        text,
        joins_next,
        address,
    })
}

#[allow(dead_code, reason = "public library API also compiled into the CLI")]
pub fn parse_change(cmd: &str) -> Result<Command> {
    let pos = find_command_char(cmd)
        .filter(|&(_, ch)| ch == 'c')
        .map_or(cmd.len(), |(pos, _)| pos);
    parse_change_at(cmd, pos, false)
}

pub(super) fn parse_change_at(cmd: &str, pos: usize, sed: bool) -> Result<Command> {
    let Some((addr_part, text)) = super::split_at_command(cmd, pos, 'c')
        .ok()
        .and_then(|(address, rest)| Some((address, rest.strip_prefix('\\')?)))
    else {
        let suggestion = if cmd.contains('c') && !cmd.contains("c\\") {
            Some(
                "Change command requires a backslash after 'c':\n  Format: [address]c\\text\n  Example: 5,10c\\REPLACED LINES\n  Example: /pattern/c\\Line replacement",
            )
        } else {
            None
        };
        return Err(anyhow!(
            "{}",
            format_parse_error(cmd, None, "invalid change command format", suggestion)
        ));
    };

    let text = text.strip_prefix('\n').unwrap_or(text);

    let range = parse_range(addr_part, sed)?;
    let range = range.unwrap_or((Address::Any, Address::Any));

    Ok(Command::Change {
        text: super::decode_command_text(text, false)?.0,
        range,
    })
}

#[allow(dead_code, reason = "public library API also compiled into the CLI")]
pub fn parse_hold(cmd: &str) -> Result<Command> {
    let (pos, _) = find_command_char(cmd).ok_or_else(|| anyhow!("Hold command missing 'h'"))?;
    parse_hold_at(cmd, pos, false)
}

pub(super) fn parse_hold_at(cmd: &str, pos: usize, sed: bool) -> Result<Command> {
    let addr_part = &cmd[..pos];
    let range = parse_range(addr_part, sed)?;
    Ok(Command::Hold { range })
}

#[allow(dead_code, reason = "public library API also compiled into the CLI")]
pub fn parse_hold_append(cmd: &str) -> Result<Command> {
    let (pos, _) =
        find_command_char(cmd).ok_or_else(|| anyhow!("Hold append command missing 'H'"))?;
    parse_hold_append_at(cmd, pos, false)
}

pub(super) fn parse_hold_append_at(cmd: &str, pos: usize, sed: bool) -> Result<Command> {
    let addr_part = &cmd[..pos];
    let range = parse_range(addr_part, sed)?;
    Ok(Command::HoldAppend { range })
}

#[allow(dead_code, reason = "public library API also compiled into the CLI")]
pub fn parse_get(cmd: &str) -> Result<Command> {
    let (pos, _) = find_command_char(cmd).ok_or_else(|| anyhow!("Get command missing 'g'"))?;
    parse_get_at(cmd, pos, false)
}

pub(super) fn parse_get_at(cmd: &str, pos: usize, sed: bool) -> Result<Command> {
    let addr_part = &cmd[..pos];
    let range = parse_range(addr_part, sed)?;
    Ok(Command::Get { range })
}

#[allow(dead_code, reason = "public library API also compiled into the CLI")]
pub fn parse_get_append(cmd: &str) -> Result<Command> {
    let (pos, _) =
        find_command_char(cmd).ok_or_else(|| anyhow!("Get append command missing 'G'"))?;
    parse_get_append_at(cmd, pos, false)
}

pub(super) fn parse_get_append_at(cmd: &str, pos: usize, sed: bool) -> Result<Command> {
    let addr_part = &cmd[..pos];
    let range = parse_range(addr_part, sed)?;
    Ok(Command::GetAppend { range })
}

#[allow(dead_code, reason = "public library API also compiled into the CLI")]
pub fn parse_exchange(cmd: &str) -> Result<Command> {
    let (pos, _) = find_command_char(cmd).ok_or_else(|| anyhow!("Exchange command missing 'x'"))?;
    parse_exchange_at(cmd, pos, false)
}

pub(super) fn parse_exchange_at(cmd: &str, pos: usize, sed: bool) -> Result<Command> {
    let addr_part = &cmd[..pos];
    let range = parse_range(addr_part, sed)?;
    Ok(Command::Exchange { range })
}

#[allow(dead_code, reason = "public library API also compiled into the CLI")]
pub fn parse_next(cmd: &str) -> Result<Command> {
    let (pos, _) = find_command_char(cmd).ok_or_else(|| anyhow!("Next command missing 'n'"))?;
    parse_next_at(cmd, pos, false)
}

pub(super) fn parse_next_at(cmd: &str, pos: usize, sed: bool) -> Result<Command> {
    let addr_part = &cmd[..pos];
    let range = parse_range(addr_part, sed)?;
    Ok(Command::Next { range })
}

#[allow(dead_code, reason = "public library API also compiled into the CLI")]
pub fn parse_next_append(cmd: &str) -> Result<Command> {
    let (pos, _) =
        find_command_char(cmd).ok_or_else(|| anyhow!("Next append command missing 'N'"))?;
    parse_next_append_at(cmd, pos, false)
}

pub(super) fn parse_next_append_at(cmd: &str, pos: usize, sed: bool) -> Result<Command> {
    let addr_part = &cmd[..pos];
    let range = parse_range(addr_part, sed)?;
    Ok(Command::NextAppend { range })
}

#[allow(dead_code, reason = "public library API also compiled into the CLI")]
pub fn parse_print_first_line(cmd: &str) -> Result<Command> {
    let (pos, _) =
        find_command_char(cmd).ok_or_else(|| anyhow!("Print first line command missing 'P'"))?;
    parse_print_first_line_at(cmd, pos, false)
}

pub(super) fn parse_print_first_line_at(cmd: &str, pos: usize, sed: bool) -> Result<Command> {
    let addr_part = &cmd[..pos];
    let range = parse_range(addr_part, sed)?;
    Ok(Command::PrintFirstLine { range })
}

#[allow(dead_code, reason = "public library API also compiled into the CLI")]
pub fn parse_delete_first_line(cmd: &str) -> Result<Command> {
    let (pos, _) =
        find_command_char(cmd).ok_or_else(|| anyhow!("Delete first line command missing 'D'"))?;
    parse_delete_first_line_at(cmd, pos, false)
}

pub(super) fn parse_delete_first_line_at(cmd: &str, pos: usize, sed: bool) -> Result<Command> {
    let addr_part = &cmd[..pos];
    let range = parse_range(addr_part, sed)?;
    Ok(Command::DeleteFirstLine { range })
}

#[allow(dead_code, reason = "public library API also compiled into the CLI")]
pub fn parse_print_line_number(cmd: &str) -> Result<Command> {
    let (pos, _) =
        find_command_char(cmd).ok_or_else(|| anyhow!("Print line number command missing '='"))?;
    parse_print_line_number_at(cmd, pos, false)
}

pub(super) fn parse_print_line_number_at(cmd: &str, pos: usize, sed: bool) -> Result<Command> {
    let address_part = &cmd[..pos];
    let range = parse_address_field(address_part, sed, false)?;
    Ok(Command::PrintLineNumber { range })
}

pub(super) fn parse_list_at(
    cmd: &str,
    pos: usize,
    sed: bool,
    default_width: usize,
) -> Result<Command> {
    let args = cmd[pos + 1..].trim_start_matches([' ', '\t']);
    let digits = args.trim_start_matches(|ch: char| ch.is_ascii_digit());
    if !digits.trim_matches([' ', '\t']).is_empty() {
        anyhow::bail!("extra characters after 'l' command (expected an optional decimal width)");
    }
    let width = if digits.len() == args.len() {
        default_width
    } else {
        args[..args.len() - digits.len()]
            .parse()
            .unwrap_or(usize::MAX)
    };
    let range = parse_address_field(&cmd[..pos], sed, false)?;
    Ok(Command::List { range, width })
}

#[allow(dead_code, reason = "public library API also compiled into the CLI")]
pub fn parse_print_filename(cmd: &str) -> Result<Command> {
    let (pos, _) =
        find_command_char(cmd).ok_or_else(|| anyhow!("Print filename command missing 'F'"))?;
    parse_print_filename_at(cmd, pos, false)
}

pub(super) fn parse_print_filename_at(cmd: &str, pos: usize, sed: bool) -> Result<Command> {
    let address_part = &cmd[..pos];
    let range = parse_address_field(address_part, sed, false)?;
    Ok(Command::PrintFilename { range })
}

#[allow(dead_code, reason = "public library API also compiled into the CLI")]
pub fn parse_clear_pattern_space(cmd: &str) -> Result<Command> {
    let (pos, _) =
        find_command_char(cmd).ok_or_else(|| anyhow!("Clear pattern space command missing 'z'"))?;
    parse_clear_pattern_space_at(cmd, pos, false)
}

pub(super) fn parse_clear_pattern_space_at(cmd: &str, pos: usize, sed: bool) -> Result<Command> {
    let address_part = &cmd[..pos];
    let range = parse_address_field(address_part, sed, false)?;
    Ok(Command::ClearPatternSpace { range })
}
