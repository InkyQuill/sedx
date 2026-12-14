use crate::command::Command;
use crate::parser::address::parse_address;
use crate::parser::errors::format_parse_error;
use anyhow::{Result, anyhow, bail};

#[allow(dead_code, reason = "public library API also compiled into the CLI")]
pub fn is_inside_pattern_address(cmd: &str, pos: usize) -> bool {
    let mut limit = pos.min(cmd.len());
    while !cmd.is_char_boundary(limit) {
        limit -= 1;
    }
    super::address::scan_address_prefix(&cmd[..limit]).is_err()
}

pub fn parse_read_file(cmd: &str) -> Result<Command> {
    let cmd = cmd.trim();
    let r_pos = super::commands::find_command_char(cmd)
        .filter(|&(_, ch)| ch == 'r')
        .map(|(pos, _)| pos)
        .ok_or_else(|| anyhow!("Read file command missing 'r'"))?;

    let address_part = &cmd[..r_pos];
    let rest_part = &cmd[r_pos..];
    let range = if address_part.trim().is_empty() {
        None
    } else {
        Some(parse_address(address_part.trim())?)
    };

    let filename_part = &rest_part[1..];
    let filename = filename_part.trim();
    if filename.is_empty() {
        bail!(
            "{}",
            format_parse_error(
                cmd,
                None,
                "read file command requires a filename",
                Some(
                    "Read file format: [address]r filename\nExample: 5r header.txt\n         /pat/r data.txt"
                ),
            )
        );
    }

    Ok(Command::ReadFile {
        filename: filename.to_string(),
        range,
    })
}

pub fn parse_write_file(cmd: &str) -> Result<Command> {
    let cmd = cmd.trim();
    let w_pos = super::commands::find_command_char(cmd)
        .filter(|&(_, ch)| ch == 'w')
        .map(|(pos, _)| pos)
        .ok_or_else(|| anyhow!("Write file command missing 'w'"))?;

    let address_part = &cmd[..w_pos];
    let rest_part = &cmd[w_pos..];
    let range = if address_part.trim().is_empty() {
        None
    } else {
        Some(parse_address(address_part.trim())?)
    };

    let filename_part = &rest_part[1..];
    let filename = filename_part.trim();
    if filename.is_empty() {
        bail!(
            "{}",
            format_parse_error(
                cmd,
                None,
                "write file command requires a filename",
                Some(
                    "Write file format: [address]w filename\nExample: 5w output.txt\n         /pat/w log.txt"
                ),
            )
        );
    }

    Ok(Command::WriteFile {
        filename: filename.to_string(),
        range,
    })
}

pub fn parse_read_line(cmd: &str) -> Result<Command> {
    let cmd = cmd.trim();
    let r_pos = super::commands::find_command_char(cmd)
        .filter(|&(_, ch)| ch == 'R')
        .map(|(pos, _)| pos)
        .ok_or_else(|| anyhow!("Read line command missing 'R'"))?;

    let address_part = &cmd[..r_pos];
    let rest_part = &cmd[r_pos..];
    let range = if address_part.trim().is_empty() {
        None
    } else {
        Some(parse_address(address_part.trim())?)
    };

    let filename_part = &rest_part[1..];
    let filename = filename_part.trim();
    if filename.is_empty() {
        bail!(
            "{}",
            format_parse_error(
                cmd,
                None,
                "read line command requires a filename",
                Some(
                    "Read line format: [address]R filename\nExample: 5R data.txt\n         /pat/R input.txt"
                ),
            )
        );
    }

    Ok(Command::ReadLine {
        filename: filename.to_string(),
        range,
    })
}

pub fn parse_write_first_line(cmd: &str) -> Result<Command> {
    let cmd = cmd.trim();
    let w_pos = super::commands::find_command_char(cmd)
        .filter(|&(_, ch)| ch == 'W')
        .map(|(pos, _)| pos)
        .ok_or_else(|| anyhow!("Write first line command missing 'W'"))?;

    let address_part = &cmd[..w_pos];
    let rest_part = &cmd[w_pos..];
    let range = if address_part.trim().is_empty() {
        None
    } else {
        Some(parse_address(address_part.trim())?)
    };

    let filename_part = &rest_part[1..];
    let filename = filename_part.trim();
    if filename.is_empty() {
        bail!(
            "{}",
            format_parse_error(
                cmd,
                None,
                "write first line command requires a filename",
                Some(
                    "Write first line format: [address]W filename\nExample: 5W output.txt\n         /pat/W log.txt"
                ),
            )
        );
    }

    Ok(Command::WriteFirstLine {
        filename: filename.to_string(),
        range,
    })
}
