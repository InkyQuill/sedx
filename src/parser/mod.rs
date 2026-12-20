pub mod address;
pub mod commands;
pub mod errors;
pub mod flow;
pub mod group;
pub mod io;
pub mod substitution;

use crate::cli::RegexFlavor;
use crate::command::{Address, Command, CommandText};
use crate::terminal_text::visible;
use anyhow::{Result, anyhow, bail};
pub use errors::format_parse_error;
use std::ops::Range;

pub(crate) const DEFAULT_LIST_WIDTH: usize = 70;

/// Unified parser that supports sed syntax with configurable regex flavor.
pub struct Parser {
    regex_flavor: RegexFlavor,
    list_width: usize,
    script_file_ranges_from_tail: Vec<Range<usize>>,
    script_boundaries_from_tail: Vec<usize>,
}

impl Parser {
    /// Create a parser that interprets substitution patterns and
    /// replacements in the given regex flavor.
    pub fn new(regex_flavor: RegexFlavor) -> Self {
        Self {
            regex_flavor,
            list_width: DEFAULT_LIST_WIDTH,
            script_file_ranges_from_tail: Vec::new(),
            script_boundaries_from_tail: Vec::new(),
        }
    }

    /// Set the display width for list commands without a width operand.
    pub fn with_list_width(mut self, width: usize) -> Self {
        self.list_width = width;
        self
    }

    #[allow(dead_code, reason = "used by CLI script-source parsing")]
    pub(crate) fn with_script_sources(
        mut self,
        expression: &str,
        mut boundaries: Vec<usize>,
        mut file_ranges: Vec<Range<usize>>,
    ) -> Self {
        // Lookahead and nested groups parse suffixes of the same script.
        for offset in &mut boundaries {
            *offset = expression.len() - *offset;
        }
        for range in &mut file_ranges {
            *range = expression.len() - range.end..expression.len() - range.start;
        }
        file_ranges.reverse();
        self.script_boundaries_from_tail = boundaries;
        self.script_file_ranges_from_tail = file_ranges;
        self
    }

    fn is_script_file_byte(&self, offset_from_tail: usize) -> bool {
        let ranges = &self.script_file_ranges_from_tail;
        let index = ranges.partition_point(|range| range.end <= offset_from_tail);
        ranges
            .get(index)
            .is_some_and(|range| range.contains(&offset_from_tail))
    }

    fn current_script_source<'a>(&self, input: &'a str) -> &'a str {
        let boundaries = &self.script_boundaries_from_tail;
        let first = boundaries.partition_point(|&offset| offset > input.len());
        boundaries
            .get(first)
            .map_or(input, |&offset| &input[..input.len() - offset])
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

fn decode_command_text(text: &str, append: bool) -> Result<(CommandText, bool)> {
    use crate::file_processor::common::sed_regex::{TextKind, normalize};

    // GNU sed includes the appended record's LF in escape normalization.
    // A final control escape can consume it and join the next output record.
    let mut bytes = normalize(
        text,
        if append {
            TextKind::Append
        } else {
            TextKind::Command
        },
    )?;
    let joins_next = append && bytes.pop_if(|byte| *byte == b'\n').is_none();
    Ok((bytes.into(), joins_next))
}

fn scan_text_fragment(text: &str, lead_len: usize) -> (usize, bool) {
    let mut chars = text[lead_len..].char_indices();
    while let Some((pos, ch)) = chars.next() {
        let end = lead_len + pos;
        match ch {
            '\n' => return (end, false),
            '\\' if chars.next().is_none() => return (end, true),
            _ => {}
        }
    }
    (text.len(), false)
}

fn scan_command_text<'a>(
    mut text: &'a str,
    mut lead_len: usize,
    boundaries: &[usize],
    append: bool,
) -> Result<(CommandText, bool, &'a str)> {
    let mut pending = String::new();
    let first = boundaries.partition_point(|&offset| offset > text.len());
    let mut boundaries = boundaries[first..].iter().copied();
    loop {
        let boundary = boundaries.next();
        let fragment_end = boundary.map_or(text.len(), |offset| text.len() - offset);
        let (end, escaped_eof) = scan_text_fragment(&text[..fragment_end], lead_len);
        if escaped_eof && boundary.is_some() {
            // GNU sed drops the escape at source EOF, adds LF to the pending
            // text, and resumes scanning at the next source's first byte.
            pending.push_str(&text[..end]);
            pending.push('\n');
            text = &text[fragment_end + 1..];
            lead_len = 0;
        } else {
            let rest = if escaped_eof { "" } else { &text[end..] };
            if pending.is_empty() && !escaped_eof {
                let (text, joins_next) = decode_command_text(&text[..end], append)?;
                return Ok((text, joins_next, rest));
            }
            pending.push_str(&text[..end]);
            // At final escaped EOF GNU sed emits the pending bytes verbatim.
            let (text, joins_next) = if escaped_eof {
                (CommandText::Utf8(pending), false)
            } else {
                decode_command_text(&pending, append)?
            };
            return Ok((text, joins_next, rest));
        }
    }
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

        // A delimiter must close within its own source. The synthetic LF is
        // only a command separator, never an escaped newline in a field.
        let source = parser.map_or(input, |p| p.current_script_source(input));
        let (pos, comma) =
            address::scan_prefix_with_modifiers(source, sed, parser.is_some() && !sed)?;
        let ch = source[pos..]
            .chars()
            .next()
            .ok_or_else(|| anyhow!("missing command after address"))?;
        if ch == '{' {
            let (command, rest) =
                group::parse_group_at(input, pos, depth, check_brace_ambiguity, parser)?;
            input = rest.trim_start_matches([' ', '\t']);
            if !is_group_boundary(input) {
                bail!(
                    "unexpected trailing content after group command: {} (expected ';')",
                    visible(input)
                );
            }
            commands.push(command);
        } else {
            let args_start = pos + ch.len_utf8();
            let args = &input[args_start..];
            // The parser and group lookahead always visit suffixes of the script.
            let in_script_file =
                parser.is_some_and(|parser| parser.is_script_file_byte(input.len() - args_start));
            // Only a physical LF can supply empty text at the end of a script file.
            if in_script_file
                && matches!(ch, 'a' | 'i' | 'c')
                && source[args_start..]
                    .trim_start_matches([' ', '\t'])
                    .is_empty()
            {
                bail!("missing text for '{ch}' command");
            }
            let text_args = args.trim_start_matches([' ', '\t']);
            let insertion = matches!(ch, 'a' | 'i');
            if insertion || ch == 'c' && (sed || in_script_file || text_args.starts_with('\\')) {
                let boundaries =
                    parser.map_or(&[][..], |p| p.script_boundaries_from_tail.as_slice());
                // A physical LF supplies an empty argument, while the
                // synthetic LF joining script sources stands for source EOF.
                if text_args.is_empty() || boundaries.contains(&text_args.len()) {
                    bail!("missing text for '{ch}' command");
                }
                let addr_part = &input[..pos];
                if text_args == "\\" {
                    // The introducer reached EOF before any text was supplied.
                    // Keep the address evaluation even when no bytes are emitted.
                    let command = if ch == 'c' {
                        Command::Delete {
                            range: address::parse_range(addr_part, sed)?
                                .unwrap_or((Address::Any, Address::Any)),
                        }
                    } else {
                        Command::EmptyInsertion {
                            address: address::parse_address_field(addr_part, sed, false)?
                                .unwrap_or(Address::Any),
                        }
                    };
                    commands.push(command);
                    input = "";
                    continue;
                }
                let (text, lead_len) = match text_args.strip_prefix('\\') {
                    Some(text) if text.starts_with('\n') => (&text[1..], 0),
                    // GNU sed consumes the inline lead-in before scanning escapes.
                    Some(text) => (text, text.chars().next().map_or(0, char::len_utf8)),
                    None => (text_args, 0),
                };
                let (text_arg, joins_next, rest) =
                    scan_command_text(text, lead_len, boundaries, ch == 'a')?;
                let command = match ch {
                    'c' => Command::Change {
                        text: text_arg,
                        range: address::parse_range(addr_part, sed)?
                            .unwrap_or((Address::Any, Address::Any)),
                    },
                    'a' => Command::Append {
                        text: text_arg,
                        joins_next,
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
                input = rest;
                continue;
            }
            if matches!(ch, 'w' | 'W') || (sed || comma.is_some()) && matches!(ch, 'r' | 'R') {
                // GNU reads the filename to LF or the end of the source.
                let operand = &source[args_start..];
                let end = args_start + operand.find('\n').unwrap_or(operand.len());
                commands.push(parse_command_at(&input[..end], pos, ch, parser)?);
                input = &input[end..];
                continue;
            }
            if ch == 'y' {
                let source_args = &source[args_start..];
                let (command, rest) = parse_transliteration(&source[..pos], source_args, sed)?;
                commands.push(command);
                input = &args[source_args.len() - rest.len()..];
                continue;
            }
            let is_flow = matches!(ch, ':' | 'b' | 't' | 'T');
            if sed && is_flow {
                let operand = &source[args_start..];
                let name = operand.trim_start_matches([' ', '\t']);
                // GNU label names have no escape syntax. Leave the delimiter
                // for the command loop, including a brace or the next command.
                let name_end = name
                    .find([' ', '\t', '\n', ';', '}', '#'])
                    .unwrap_or(name.len());
                let end = source.len() - name.len() + name_end;
                commands.push(parse_command_at(&source[..end], pos, ch, parser)?);
                input = &input[end..];
                continue;
            }
            let has_literal_braces = is_flow || matches!(ch, 'r' | 'R');
            // A trailing backslash in a label or filename cannot escape
            // the synthetic LF and absorb the next source's command.
            let trailing_end = if has_literal_braces {
                source.len()
            } else {
                input.len()
            };
            let trailing = match ch {
                's' => {
                    let source_args = &source[args_start..];
                    let (_, _, field_tail) = substitution::substitution_fields(source_args, sed)?;
                    let tail_start = source.len() - field_tail.len();
                    if substitution::write_flag_offset(field_tail).is_some() {
                        let end = tail_start + field_tail.find('\n').unwrap_or(field_tail.len());
                        commands.push(parse_command_at(&input[..end], pos, ch, parser)?);
                        input = &input[end..];
                        continue;
                    }
                    let tail = &input[tail_start..];
                    substitution::check_substitution_tail(
                        tail,
                        depth,
                        check_brace_ambiguity,
                        parser,
                    )?;
                    tail
                }
                _ => &input[args_start..trailing_end],
            };
            // Braced arguments can contain semicolons and can nest inside groups.
            let mut argument_depth = 0;
            // Label names do not use backslash quoting. Keep the comment
            // marker visible even when the name ends in a backslash.
            let flow_end = if is_flow {
                trailing.find(['#', '\n']).unwrap_or(trailing.len())
            } else {
                trailing.len()
            };
            let allows_comment = !matches!(ch, 'r' | 'R' | 'c');
            let separator = find_unescaped(&trailing[..flow_end], |ch| {
                match ch {
                    '{' if has_literal_braces => argument_depth += 1,
                    '}' if argument_depth > 0 => argument_depth -= 1,
                    '}' => return depth != 0 || !has_literal_braces,
                    '#' if allows_comment => return true,
                    ';' => return argument_depth == 0,
                    '\n' => return true,
                    _ => {}
                }
                false
            });
            let end = trailing_end - trailing.len() + separator.unwrap_or(flow_end);
            let rest = &input[end..];
            let has_substitution_crlf = ch == 's'
                && input[..end].ends_with('\r')
                && rest.starts_with('\n')
                && !parser.is_some_and(|p| p.script_boundaries_from_tail.contains(&rest.len()));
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
    // Whitespace can be a delimiter or part of a filename or label.
    let cmd = if matches!(char_at_pos, 's' | 'l' | 'w' | 'W')
        || sed && matches!(char_at_pos, 'r' | 'R' | ':' | 'b' | 't' | 'T')
    {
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
        ':' if pos == 0 => flow::parse_label_with_dialect(cmd, sed),
        'b' | 't' | 'T' => flow::parse_flow(cmd, pos, char_at_pos, sed),
        '=' => commands::parse_print_line_number_at(cmd, pos, sed),
        'l' => commands::parse_list_at(
            cmd,
            pos,
            sed,
            parser.map_or(DEFAULT_LIST_WIDTH, |p| p.list_width),
        ),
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
