pub mod address;
pub mod commands;
pub mod errors;
pub mod flow;
pub mod group;
pub mod io;
pub mod substitution;

use crate::cli::RegexFlavor;
use crate::command::{Address, Command};
use anyhow::{Result, anyhow, bail};
pub use errors::format_parse_error;

/// Unified parser that supports sed syntax with configurable regex flavor.
pub struct Parser {
    regex_flavor: RegexFlavor,
    script_file_end_from_tail: Option<usize>,
    synthetic_lf_after_cr_from_tail: Vec<usize>,
}

impl Parser {
    /// Create a parser that interprets substitution patterns and
    /// replacements in the given regex flavor.
    pub fn new(regex_flavor: RegexFlavor) -> Self {
        Self {
            regex_flavor,
            script_file_end_from_tail: None,
            synthetic_lf_after_cr_from_tail: Vec::new(),
        }
    }

    #[allow(dead_code, reason = "used by CLI script-file parsing")]
    pub(crate) fn with_script_file_prefix(mut self, expression: &str, file_len: usize) -> Self {
        if file_len > 0 {
            self.script_file_end_from_tail = Some(expression.len() - file_len);
        }
        self
    }

    #[allow(dead_code, reason = "used by CLI script-fragment parsing")]
    pub(crate) fn with_synthetic_lf_after_cr(
        mut self,
        expression: &str,
        mut offsets: Vec<usize>,
    ) -> Self {
        // Lookahead and nested groups parse suffixes of the same script.
        for offset in &mut offsets {
            *offset = expression.len() - *offset;
        }
        self.synthetic_lf_after_cr_from_tail = offsets;
        self
    }

    /// Parse a sed-style expression into a flat list of commands.
    pub fn parse(&self, expression: &str) -> Result<Vec<Command>> {
        let (commands, _) = parse_commands(expression, 0, true, Some(self))?;
        Ok(commands)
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
            RegexFlavor::PCRE => crate::bre_converter::convert_pcre_replacement(replacement),
            RegexFlavor::BRE => crate::bre_converter::convert_sed_backreferences(replacement),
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

fn decode_script_file_text_line_endings(text: &str) -> String {
    let mut result = String::with_capacity(text.len());
    for line in text.split_inclusive('\n') {
        let body = line.strip_suffix('\n').unwrap_or(line);
        let prefix = body.trim_end_matches('\\');
        result.push_str(prefix);
        // Backslash pairs end in a literal backslash. An odd backslash
        // consumes the line ending, which is already represented by LF.
        let backslashes = &body[prefix.len()..];
        result.push_str(&backslashes[..backslashes.len() / 2]);
        if line.ends_with('\n') {
            result.push('\n');
        }
    }
    result
}

// Scan the original sed field before numeric and control escapes expand.
fn sed_bracket_len(input: &str) -> Option<usize> {
    enum Position {
        Outer,
        AfterOpeningBracket,
        PosixBody(char),
        AfterPosixMarker(char),
    }

    use Position::*;

    let body = input.strip_prefix('[')?;
    let body = body.strip_prefix('^').unwrap_or(body);
    let body = body.strip_prefix(']').unwrap_or(body);
    let start = input.len() - body.len();
    let mut position = Outer;
    for (offset, ch) in body.char_indices() {
        position = match (position, ch) {
            (_, '\n') => return None,
            (Outer, '[') => AfterOpeningBracket,
            (position, '[') => position,
            (Outer | AfterOpeningBracket, ']') => return Some(start + offset + 1),
            (AfterOpeningBracket, marker @ (':' | '.' | '=')) => PosixBody(marker),
            (PosixBody(marker), ch) if ch == marker => AfterPosixMarker(marker),
            (AfterPosixMarker(_), ']') => Outer,
            // A repeated marker in this position is part of the body.
            (PosixBody(marker) | AfterPosixMarker(marker), _) => PosixBody(marker),
            (Outer | AfterOpeningBracket, _) => Outer,
        };
    }
    None
}

// The delimiter is structural only outside bracket expressions. Keep the
// source escapes for the dialect-specific normalization that follows scanning.
fn find_field_end(mut input: &str, delimiter: char, pattern: bool, sed: bool) -> Option<usize> {
    let len = input.len();
    while let Some(ch) = input.chars().next() {
        if sed && ch == '\n' {
            return None;
        }
        if ch == delimiter {
            return Some(len - input.len());
        }
        let width = match ch {
            '[' if pattern && sed => sed_bracket_len(input)?,
            '[' if pattern => match crate::bre_converter::bracket_len(input, false) {
                Some(width) => width,
                // Keep the modern parser's compiler diagnostics.
                None => {
                    return find_unescaped(input, |ch| ch == delimiter)
                        .map(|pos| len - input.len() + pos);
                }
            },
            '\\' if sed && pattern && input.starts_with(r"\c") => {
                2 + input[2..].chars().next()?.len_utf8()
            }
            '\\' => 1 + input[1..].chars().next()?.len_utf8(),
            _ => ch.len_utf8(),
        };
        input = &input[width..];
    }
    None
}

fn uses_sed_regex(parser: Option<&Parser>) -> bool {
    parser.is_some_and(|p| p.regex_flavor != RegexFlavor::PCRE)
}

// GNU match_slash only removes delimiter quoting outside bracket expressions.
#[derive(Clone, Copy, PartialEq, Eq)]
enum FieldKind {
    Pattern,
    Replacement,
    Translation,
}

fn unquote_field(mut field: &str, delimiter: char, kind: FieldKind) -> String {
    let pattern = kind == FieldKind::Pattern;
    let mut out = String::new();
    while let Some(ch) = field.chars().next() {
        if pattern
            && ch == '['
            && let Some(width) = sed_bracket_len(field)
        {
            out.push_str(&field[..width]);
            field = &field[width..];
            continue;
        }
        field = &field[ch.len_utf8()..];
        if ch == '\\'
            && let Some(next) = field.chars().next()
        {
            let quoted_delimiter = next == delimiter && (pattern || next != '&');
            let continued_translation = kind == FieldKind::Translation && next == '\n';
            if !quoted_delimiter && !continued_translation {
                out.push(ch);
            }
            out.push(next);
            field = &field[next.len_utf8()..];
            if pattern
                && next == 'c'
                && let Some(control) = field.chars().next()
            {
                out.push(control);
                field = &field[control.len_utf8()..];
            }
        } else {
            out.push(ch);
        }
    }
    out
}

fn split_at_command(input: &str, pos: usize, expected: char) -> Result<(&str, &str)> {
    input
        .split_at_checked(pos)
        .and_then(|(address, rest)| Some((address, rest.strip_prefix(expected)?)))
        .ok_or_else(|| anyhow!("expected command '{expected}' at byte {pos}"))
}

pub fn parse_sed_expression(expr: &str) -> Result<Vec<Command>> {
    let (commands, _) = parse_commands(expr, 0, true, None)?;
    Ok(commands)
}

// A group consumes its own closing brace and returns the remainder to its caller.
fn parse_commands<'a>(
    mut input: &'a str,
    depth: usize,
    check_brace_ambiguity: bool,
    parser: Option<&Parser>,
) -> Result<(Vec<Command>, &'a str)> {
    let sed = uses_sed_regex(parser);
    let mut commands = Vec::new();
    loop {
        input = input.trim_start_matches(|ch: char| script_space(ch, sed) || ch == ';');
        if input.is_empty() {
            if depth != 0 {
                bail!("group command is missing closing '}}'");
            }
            return Ok((commands, input));
        }
        if input.starts_with('#') {
            input = input.split_once('\n').map_or("", |(_, rest)| rest);
            continue;
        }
        if let Some(rest) = input.strip_prefix('}') {
            if depth == 0 {
                bail!("unexpected closing '}}'");
            }
            return Ok((commands, rest));
        }

        let (pos, comma) =
            address::scan_prefix_with_modifiers(input, sed, parser.is_some() && !sed)?;
        let ch = input[pos..]
            .chars()
            .next()
            .ok_or_else(|| anyhow!("missing command after address"))?;
        if ch == '{' {
            let (command, rest) =
                group::parse_group_at(input, pos, depth, check_brace_ambiguity, parser)?;
            input = rest.trim_start_matches([' ', '\t']);
            if !is_group_boundary(input) {
                bail!("unexpected trailing content after group command: {input} (expected ';')");
            }
            commands.push(command);
        } else {
            let args_start = pos + ch.len_utf8();
            let args = &input[args_start..];
            // The parser and group lookahead always visit suffixes of the script.
            let in_script_file = parser
                .and_then(|parser| parser.script_file_end_from_tail)
                .is_some_and(|tail_len| input.len() > tail_len);
            if in_script_file && matches!(ch, 'a' | 'i' | 'c')
                || comma.is_some() && matches!(ch, 'a' | 'i')
            {
                let args = args.trim_start_matches([' ', '\t']);
                if !in_script_file && (args.is_empty() || args.starts_with('\n')) {
                    bail!("missing text for '{ch}' command");
                }
                let (text, lead_len) = match args.strip_prefix('\\') {
                    Some(text) if text.starts_with('\n') => (&text[1..], 0),
                    // GNU sed consumes the inline lead-in before scanning escapes.
                    // An initial backslash here cannot continue the physical line.
                    Some(text) if in_script_file => {
                        (text, text.chars().next().map_or(0, char::len_utf8))
                    }
                    Some(text) => (text, 0),
                    None => (args, 0),
                };
                let end = lead_len
                    + find_unescaped(&text[lead_len..], |ch| ch == '\n')
                        .unwrap_or(text.len() - lead_len);
                let text_arg = if in_script_file {
                    decode_script_file_text_line_endings(&text[..end])
                } else {
                    text[..end].replace("\\\n", "\n")
                };
                let addr_part = &input[..pos];
                let command = match ch {
                    'c' => Command::Change {
                        text: text_arg,
                        range: address::parse_range(addr_part, sed)?
                            .unwrap_or((Address::Any, Address::Any)),
                    },
                    'a' => Command::Append {
                        text: text_arg,
                        address: address::parse_address_field(addr_part, sed, false)?
                            .unwrap_or(Address::Any),
                    },
                    _ => Command::Insert {
                        text: text_arg,
                        address: address::parse_address_field(addr_part, sed, false)?
                            .unwrap_or(Address::Any),
                    },
                };
                commands.push(command);
                input = &text[end..];
                continue;
            }
            if comma.is_some() && matches!(ch, 'r' | 'R' | 'w' | 'W') {
                // GNU treats semicolons and braces in these filenames as data.
                let end = args_start + args.find('\n').unwrap_or(args.len());
                commands.push(parse_command_at(&input[..end], pos, ch, parser)?);
                input = &input[end..];
                continue;
            }
            if ch == 'y' {
                let (command, rest) = parse_transliteration(&input[..pos], args, sed)?;
                commands.push(command);
                input = rest;
                continue;
            }
            let trailing = match ch {
                's' => {
                    let tail = substitution::substitution_fields(args, sed)?.2;
                    substitution::check_substitution_tail(
                        tail,
                        depth,
                        check_brace_ambiguity,
                        parser,
                    )?;
                    tail
                }
                'i' | 'a' | 'c' => args.strip_prefix('\\').unwrap_or(args),
                _ => args,
            };
            let has_literal_braces = matches!(
                ch,
                'i' | 'a' | 'c' | 'r' | 'R' | 'w' | 'W' | ':' | 'b' | 't' | 'T'
            );
            let command_char = ch;
            // Braced arguments can contain semicolons and can nest inside groups.
            let mut argument_depth = 0;
            let separator = find_unescaped(trailing, |ch| {
                match ch {
                    '{' if has_literal_braces => argument_depth += 1,
                    '}' if argument_depth > 0 => argument_depth -= 1,
                    '}' => return depth != 0 || !has_literal_braces,
                    ';' => return argument_depth == 0,
                    '\n' if !matches!(command_char, 'i' | 'a' | 'c') => return true,
                    _ => {}
                }
                false
            });
            let end = input.len() - trailing.len() + separator.unwrap_or(trailing.len());
            let rest = &input[end..];
            let has_substitution_crlf = ch == 's'
                && input[..end].ends_with('\r')
                && rest.starts_with('\n')
                && !parser.is_some_and(|p| p.synthetic_lf_after_cr_from_tail.contains(&rest.len()));
            let command_end = end + usize::from(has_substitution_crlf);
            commands.push(parse_command_at(&input[..command_end], pos, ch, parser)?);
            input = rest;
        }
    }
}

fn is_group_boundary(rest: &str) -> bool {
    rest.is_empty() || rest.starts_with([';', '}', '#', '\n'])
}

// Check whether the candidate substitution leaves a script that can still close
// the enclosing groups. Disable nested brace probes during this lookahead.
fn closes_enclosing_groups(mut rest: &str, depth: usize, parser: Option<&Parser>) -> bool {
    if rest.match_indices('}').nth(depth - 1).is_none() {
        return false;
    }
    for level in (1..=depth).rev() {
        let Ok((_, remaining)) = parse_commands(rest, level, false, parser) else {
            return false;
        };
        rest = remaining.trim_start_matches([' ', '\t']);
        if !is_group_boundary(rest) {
            return false;
        }
    }
    parse_commands(rest, 0, false, parser).is_ok()
}

#[allow(dead_code, reason = "public library API also compiled into the CLI")]
pub fn parse_single_command(cmd: &str) -> Result<Command> {
    let mut commands = parse_sed_expression(cmd)?;
    if commands.len() > 1 {
        bail!("expected a single command");
    }
    commands.pop().ok_or_else(|| anyhow!("Empty command"))
}

fn script_space(ch: char, sed: bool) -> bool {
    if sed {
        ch.is_ascii_whitespace() || ch == '\u{b}'
    } else {
        ch.is_whitespace()
    }
}

fn parse_command_at(
    cmd: &str,
    pos: usize,
    char_at_pos: char,
    parser: Option<&Parser>,
) -> Result<Command> {
    let sed = uses_sed_regex(parser);
    if "dpqQhHgGxnNPD=Fz".contains(char_at_pos)
        && !cmd[pos + 1..]
            .trim_matches(|ch: char| {
                if sed {
                    matches!(ch, ' ' | '\t' | '\n')
                } else {
                    ch.is_whitespace()
                }
            })
            .is_empty()
    {
        bail!("unexpected content after '{char_at_pos}' command (expected ';')");
    }
    // A substitution delimiter may be whitespace, including at the end of the command.
    let cmd = if char_at_pos == 's' {
        cmd
    } else {
        cmd.trim_end()
    };
    match char_at_pos {
        's' => substitution::parse_substitution_at(cmd, pos, parser),
        'i' => commands::parse_insert_at(cmd, pos, sed),
        'a' => commands::parse_append_at(cmd, pos, sed),
        'c' => commands::parse_change_at(cmd, pos, sed),
        'd' => commands::parse_delete_at(cmd, pos, sed),
        'p' => commands::parse_print_at(cmd, pos, sed),
        'q' => commands::parse_quit_at(cmd, pos, sed),
        'Q' => commands::parse_quit_without_print_at(cmd, pos, sed),
        'h' => commands::parse_hold_at(cmd, pos, sed),
        'H' => commands::parse_hold_append_at(cmd, pos, sed),
        'g' => commands::parse_get_at(cmd, pos, sed),
        'G' => commands::parse_get_append_at(cmd, pos, sed),
        'x' => commands::parse_exchange_at(cmd, pos, sed),
        'n' => commands::parse_next_at(cmd, pos, sed),
        'N' => commands::parse_next_append_at(cmd, pos, sed),
        'P' => commands::parse_print_first_line_at(cmd, pos, sed),
        'D' => commands::parse_delete_first_line_at(cmd, pos, sed),
        ':' if pos == 0 => flow::parse_label(cmd),
        'b' | 't' | 'T' => flow::parse_flow(cmd, pos, char_at_pos, sed),
        '=' => commands::parse_print_line_number_at(cmd, pos, sed),
        'F' => commands::parse_print_filename_at(cmd, pos, sed),
        'z' => commands::parse_clear_pattern_space_at(cmd, pos, sed),
        'r' => io::parse_read_file_at(cmd, pos, sed),
        'R' => io::parse_read_line_at(cmd, pos, sed),
        'w' => io::parse_write_file_at(cmd, pos, sed),
        'W' => io::parse_write_first_line_at(cmd, pos, sed),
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

fn parse_transliteration<'a>(
    address: &str,
    args: &'a str,
    sed: bool,
) -> Result<(Command, &'a str)> {
    let (delimiter, fields) = args
        .split_at_checked(1)
        .filter(|(delimiter, _)| delimiter.is_ascii())
        .ok_or_else(|| {
            if args.is_empty() {
                anyhow!("missing delimiter after 'y'")
            } else {
                anyhow!("delimiter character is not a single-byte character")
            }
        })?;
    let delimiter = delimiter.as_bytes()[0] as char;
    if delimiter == '\n' {
        bail!("unterminated 'y' command (expected delimiter before newline)");
    }
    let read_field = |field: &'a str| -> Result<_> {
        let end = find_field_end(field, delimiter, false, true)
            .ok_or_else(|| anyhow!("unterminated 'y' command (missing '{delimiter}' delimiter)"))?;
        Ok((
            unquote_field(&field[..end], delimiter, FieldKind::Translation),
            &field[end + 1..],
        ))
    };
    let (source, rest) = read_field(fields)?;
    let (destination, rest) = read_field(rest)?;
    let rest = rest.trim_start_matches([' ', '\t']);
    if !rest.is_empty() && !rest.starts_with([';', '}', '\n', '#']) {
        bail!("unexpected content after 'y' command (expected ';' or newline)");
    }
    let table = crate::transliteration::TranslationTable::new(&source, &destination)?;
    Ok((
        Command::Transliterate {
            table,
            range: address::parse_range(address, sed)?,
        },
        rest,
    ))
}
