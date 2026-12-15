use crate::command::{Address, Command};
use crate::parser::address::{parse_address_for, parse_range};
use crate::parser::errors::format_parse_error;
use anyhow::{Result, anyhow};

pub fn find_command_char(cmd: &str) -> Option<(usize, char)> {
    let (pos, _) = super::address::scan_address_prefix(cmd).ok()?;
    let ch = cmd[pos..].chars().next()?;
    is_command_char(ch).then_some((pos, ch))
}

pub(super) fn is_command_char(ch: char) -> bool {
    "sdpqQiachHgGxnNPD:btT=FzrRwW{}".contains(ch)
}

#[allow(dead_code, reason = "public library API also compiled into the CLI")]
pub fn parse_delete(cmd: &str) -> Result<Command> {
    let (pos, _) = find_command_char(cmd).ok_or_else(|| anyhow!("Delete command missing 'd'"))?;
    parse_delete_at(cmd, pos, false)
}

pub(super) fn parse_delete_at(cmd: &str, pos: usize, sed: bool) -> Result<Command> {
    let addr_part = &cmd[..pos];

    if addr_part.trim().is_empty() {
        return Ok(Command::Delete {
            range: (Address::LineNumber(1), Address::LastLine),
        });
    }

    let range = parse_range(addr_part, sed)?;
    match range {
        None => Ok(Command::Delete {
            range: (Address::LineNumber(1), Address::LastLine),
        }),
        Some(r) => Ok(Command::Delete { range: r }),
    }
}

#[allow(dead_code, reason = "public library API also compiled into the CLI")]
pub fn parse_print(cmd: &str) -> Result<Command> {
    let (pos, _) = find_command_char(cmd).ok_or_else(|| anyhow!("Print command missing 'p'"))?;
    parse_print_at(cmd, pos, false)
}

pub(super) fn parse_print_at(cmd: &str, pos: usize, sed: bool) -> Result<Command> {
    let addr_part = &cmd[..pos];

    if addr_part.trim().is_empty() {
        return Ok(Command::Print {
            range: (Address::LineNumber(1), Address::LastLine),
        });
    }

    let range = parse_range(addr_part, sed)?;
    match range {
        None => Ok(Command::Print {
            range: (Address::LineNumber(1), Address::LastLine),
        }),
        Some(r) => Ok(Command::Print { range: r }),
    }
}

#[allow(dead_code, reason = "public library API also compiled into the CLI")]
pub fn parse_quit(cmd: &str) -> Result<Command> {
    let (pos, _) = find_command_char(cmd).ok_or_else(|| anyhow!("Quit command missing 'q'"))?;
    parse_quit_at(cmd, pos, false)
}

pub(super) fn parse_quit_at(cmd: &str, pos: usize, sed: bool) -> Result<Command> {
    let addr_part = &cmd[..pos];
    let address = if addr_part.trim().is_empty() {
        None
    } else {
        Some(parse_address_for(addr_part, sed)?)
    };
    Ok(Command::Quit { address })
}

#[allow(dead_code, reason = "public library API also compiled into the CLI")]
pub fn parse_quit_without_print(cmd: &str) -> Result<Command> {
    let (pos, _) =
        find_command_char(cmd).ok_or_else(|| anyhow!("Quit without print command missing 'Q'"))?;
    parse_quit_without_print_at(cmd, pos, false)
}

pub(super) fn parse_quit_without_print_at(cmd: &str, pos: usize, sed: bool) -> Result<Command> {
    let addr_part = &cmd[..pos];
    let address = if addr_part.trim().is_empty() {
        None
    } else {
        Some(parse_address_for(addr_part, sed)?)
    };
    Ok(Command::QuitWithoutPrint { address })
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

    let address = if addr_part.trim_start().is_empty() {
        Address::LineNumber(1)
    } else {
        parse_address_for(addr_part, sed)?
    };

    Ok(Command::Insert {
        text: text.to_string(),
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

    let address = if addr_part.trim_start().is_empty() {
        Address::LastLine
    } else {
        parse_address_for(addr_part, sed)?
    };

    Ok(Command::Append {
        text: text.to_string(),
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
    let range = range.unwrap_or((Address::LineNumber(1), Address::LastLine));

    Ok(Command::Change {
        text: text.to_string(),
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
    let range = if address_part.trim().is_empty() {
        None
    } else {
        Some(parse_address_for(address_part, sed)?)
    };
    Ok(Command::PrintLineNumber { range })
}

#[allow(dead_code, reason = "public library API also compiled into the CLI")]
pub fn parse_print_filename(cmd: &str) -> Result<Command> {
    let (pos, _) =
        find_command_char(cmd).ok_or_else(|| anyhow!("Print filename command missing 'F'"))?;
    parse_print_filename_at(cmd, pos, false)
}

pub(super) fn parse_print_filename_at(cmd: &str, pos: usize, sed: bool) -> Result<Command> {
    let address_part = &cmd[..pos];
    let range = if address_part.trim().is_empty() {
        None
    } else {
        Some(parse_address_for(address_part, sed)?)
    };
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
    let range = if address_part.trim().is_empty() {
        None
    } else {
        Some(parse_address_for(address_part, sed)?)
    };
    Ok(Command::ClearPatternSpace { range })
}
