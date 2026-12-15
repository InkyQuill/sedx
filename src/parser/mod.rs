pub mod address;
pub mod commands;
pub mod errors;
pub mod flow;
pub mod group;
pub mod io;
pub mod substitution;

use crate::cli::RegexFlavor;
use crate::command::Command;
use anyhow::{Result, anyhow, bail};
pub use errors::format_parse_error;

/// Unified parser that supports sed syntax with configurable regex flavor.
pub struct Parser {
    regex_flavor: RegexFlavor,
}

impl Parser {
    /// Create a parser that interprets substitution patterns and
    /// replacements in the given regex flavor.
    pub fn new(regex_flavor: RegexFlavor) -> Self {
        Self { regex_flavor }
    }

    /// Parse a sed-style expression into a flat list of commands.
    pub fn parse(&self, expression: &str) -> Result<Vec<Command>> {
        let mut commands = parse_sed_expression(expression)?;
        for cmd in &mut commands {
            self.apply_flavor_to_substitutions(cmd);
        }
        Ok(commands)
    }

    /// Recursively walks a Command tree and, for every Substitution
    /// variant, rewrites its pattern and replacement into the canonical
    /// PCRE form understood by the downstream regex engine.
    fn apply_flavor_to_substitutions(&self, cmd: &mut Command) {
        match cmd {
            Command::Substitution {
                pattern,
                replacement,
                ..
            } => {
                *pattern = self.convert_pattern(pattern);
                *replacement = self.convert_replacement(replacement);
            }
            Command::Group { commands, .. } => {
                for inner in commands {
                    self.apply_flavor_to_substitutions(inner);
                }
            }
            _ => {}
        }
    }

    fn convert_pattern(&self, pattern: &str) -> String {
        match self.regex_flavor {
            RegexFlavor::BRE => crate::bre_converter::convert_bre_to_pcre(pattern),
            RegexFlavor::ERE => crate::ere_converter::convert_ere_to_pcre_pattern(pattern),
            RegexFlavor::PCRE => pattern.to_string(),
        }
    }

    fn convert_replacement(&self, replacement: &str) -> String {
        match self.regex_flavor {
            RegexFlavor::ERE => crate::ere_converter::convert_ere_backreferences(replacement),
            RegexFlavor::BRE | RegexFlavor::PCRE => {
                crate::bre_converter::convert_sed_backreferences(replacement)
            }
        }
    }
}

// Parsing and processing both recurse through groups and nested addresses.
const MAX_NESTING: usize = 128;

fn find_unescaped(input: &str, mut matches: impl FnMut(char) -> bool) -> Option<usize> {
    let mut chars = input.char_indices();
    while let Some((pos, ch)) = chars.next() {
        if matches(ch) {
            return Some(pos);
        }
        if ch == '\\' {
            chars.next();
        }
    }
    None
}

fn split_at_command(input: &str, pos: usize, expected: char) -> Result<(&str, &str)> {
    input
        .split_at_checked(pos)
        .and_then(|(address, rest)| Some((address, rest.strip_prefix(expected)?)))
        .ok_or_else(|| anyhow!("expected command '{expected}' at byte {pos}"))
}

pub fn parse_sed_expression(expr: &str) -> Result<Vec<Command>> {
    let (commands, _) = parse_commands(expr, 0, true)?;
    Ok(commands)
}

// A group consumes its own closing brace and returns the remainder to its caller.
fn parse_commands(
    mut input: &str,
    depth: usize,
    check_brace_ambiguity: bool,
) -> Result<(Vec<Command>, &str)> {
    let mut commands = Vec::new();
    loop {
        input = input.trim_start_matches(|ch: char| ch.is_whitespace() || ch == ';');
        if input.is_empty() {
            if depth != 0 {
                bail!("group command is missing closing '}}'");
            }
            return Ok((commands, input));
        }
        if let Some(rest) = input.strip_prefix('}') {
            if depth == 0 {
                bail!("unexpected closing '}}'");
            }
            return Ok((commands, rest));
        }

        let (pos, _) = address::scan_address_prefix(input)?;
        let ch = input[pos..]
            .chars()
            .next()
            .ok_or_else(|| anyhow!("missing command after address"))?;
        if ch == '{' {
            let (command, rest) = group::parse_group_at(input, pos, depth, check_brace_ambiguity)?;
            input = rest.trim_start();
            if !input.is_empty() && !input.starts_with([';', '}']) {
                bail!("unexpected trailing content after group command: {input} (expected ';')");
            }
            commands.push(command);
        } else {
            let args_start = pos + ch.len_utf8();
            let args = &input[args_start..];
            let trailing = match ch {
                's' => {
                    let tail = substitution::substitution_fields(args)?.2;
                    substitution::check_substitution_tail(tail, depth, check_brace_ambiguity)?;
                    tail
                }
                'i' | 'a' | 'c' => args.strip_prefix('\\').unwrap_or(args),
                _ => args,
            };
            let has_literal_braces = matches!(
                ch,
                'i' | 'a' | 'c' | 'r' | 'R' | 'w' | 'W' | ':' | 'b' | 't' | 'T'
            );
            // Braced arguments can contain semicolons and can nest inside groups.
            let mut argument_depth = 0;
            let separator = find_unescaped(trailing, |ch| {
                match ch {
                    '{' if has_literal_braces => argument_depth += 1,
                    '}' if argument_depth > 0 => argument_depth -= 1,
                    '}' => return depth != 0 || !has_literal_braces,
                    ';' => return argument_depth == 0,
                    _ => {}
                }
                false
            });
            let end = input.len() - trailing.len() + separator.unwrap_or(trailing.len());
            commands.push(parse_command_at(&input[..end], pos, ch)?);
            input = &input[end..];
        }
    }
}

// Check whether the candidate substitution leaves a script that can still close
// the enclosing groups. Disable nested brace probes during this lookahead.
fn closes_enclosing_groups(mut rest: &str, depth: usize) -> bool {
    if rest.match_indices('}').nth(depth - 1).is_none() {
        return false;
    }
    for level in (1..=depth).rev() {
        let Ok((_, remaining)) = parse_commands(rest, level, false) else {
            return false;
        };
        rest = remaining.trim_start();
        if !rest.is_empty() && !rest.starts_with([';', '}']) {
            return false;
        }
    }
    parse_commands(rest, 0, false).is_ok()
}

#[allow(dead_code, reason = "public library API also compiled into the CLI")]
pub fn parse_single_command(cmd: &str) -> Result<Command> {
    let mut commands = parse_sed_expression(cmd)?;
    if commands.len() > 1 {
        bail!("expected a single command");
    }
    commands.pop().ok_or_else(|| anyhow!("Empty command"))
}

fn parse_command_at(cmd: &str, pos: usize, char_at_pos: char) -> Result<Command> {
    if "dpqQhHgGxnNPD=Fz".contains(char_at_pos) && !cmd[pos + 1..].trim().is_empty() {
        bail!("unexpected content after '{char_at_pos}' command (expected ';')");
    }
    // A substitution delimiter may be whitespace, including at the end of the command.
    let cmd = if char_at_pos == 's' {
        cmd
    } else {
        cmd.trim_end()
    };
    match char_at_pos {
        's' => substitution::parse_substitution_at(cmd, pos),
        'i' => commands::parse_insert(cmd),
        'a' => commands::parse_append(cmd),
        'c' => commands::parse_change(cmd),
        'd' => commands::parse_delete(cmd),
        'p' => commands::parse_print(cmd),
        'q' => commands::parse_quit(cmd),
        'Q' => commands::parse_quit_without_print(cmd),
        'h' => commands::parse_hold(cmd),
        'H' => commands::parse_hold_append(cmd),
        'g' => commands::parse_get(cmd),
        'G' => commands::parse_get_append(cmd),
        'x' => commands::parse_exchange(cmd),
        'n' => commands::parse_next(cmd),
        'N' => commands::parse_next_append(cmd),
        'P' => commands::parse_print_first_line(cmd),
        'D' => commands::parse_delete_first_line(cmd),
        ':' if pos == 0 => flow::parse_label(cmd),
        'b' | 't' | 'T' => flow::parse_flow(cmd, pos, char_at_pos),
        '=' => commands::parse_print_line_number(cmd),
        'F' => commands::parse_print_filename(cmd),
        'z' => commands::parse_clear_pattern_space(cmd),
        'r' => io::parse_read_file(cmd),
        'R' => io::parse_read_line(cmd),
        'w' => io::parse_write_file(cmd),
        'W' => io::parse_write_first_line(cmd),
        _ => Err(anyhow!(
            "{}",
            format_parse_error(
                cmd,
                Some(pos),
                &format!("unknown command character '{}'", char_at_pos),
                Some("Valid commands include: s, d, p, q, i, a, c, h, g, x, n, b, t, etc.")
            )
        )),
    }
}
