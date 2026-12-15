use crate::cli::RegexFlavor;
use crate::command::{Address, Command, SubstitutionFlags};
use crate::regex_error::compile_regex_with_context;
use anyhow::{Context, Result};
use regex::Regex;
use std::path::Path;

/// Preserve mode bits across a caller-supplied rewrite. The processors use their
/// own open handles directly, so this remains for library callers.
#[allow(dead_code)]
pub fn preserve_perms_after<F: FnOnce() -> Result<()>>(path: &Path, write: F) -> Result<()> {
    let before = crate::path_policy::validate_operand(path)?;
    write()?;
    if let Some(metadata) = before
        && let Ok(file) = crate::path_policy::open_input(path)
    {
        let _ = file.set_permissions(metadata.permissions());
    }
    Ok(())
}

pub struct AddressContext<'a> {
    pub line: &'a str,
    pub line_number: usize,
    pub total_lines: Option<usize>,
    pub is_last_line: bool,
}

pub fn matches_address(address: &Address, context: &AddressContext<'_>) -> bool {
    match address {
        Address::LineNumber(n) => {
            if *n == 0 {
                context.line_number == 0
            } else {
                context.line_number == *n
            }
        }
        Address::Pattern(pattern) | Address::RangeEndPattern(pattern) => Regex::new(pattern)
            .map(|re| re.is_match(context.line))
            .unwrap_or(false),
        Address::FirstLine => context.line_number == 1,
        Address::LastLine => context
            .total_lines
            .map_or(context.is_last_line, |total| context.line_number == total),
        Address::Negated(inner) => !matches_address(inner, context),
        Address::Relative { base, offset } => {
            let base_line = match base.as_ref() {
                Address::LineNumber(n) => *n as isize,
                _ => context.line_number as isize,
            };
            base_line + *offset == context.line_number as isize
        }
        Address::Step { start, step } => {
            context.line_number >= *start && (context.line_number - *start).is_multiple_of(*step)
        }
    }
}

fn validate_address_pattern(address: &Address) -> Result<()> {
    match address {
        Address::Pattern(pattern) | Address::RangeEndPattern(pattern) => {
            Regex::new(pattern).with_context(|| format!("Invalid regex address /{pattern}/"))?;
        }
        Address::Negated(inner) | Address::Relative { base: inner, .. } => {
            validate_address_pattern(inner)?;
        }
        Address::LineNumber(_) | Address::FirstLine | Address::LastLine | Address::Step { .. } => {}
    }
    Ok(())
}

fn validate_command_address_patterns(command: &Command) -> Result<()> {
    let range = match command {
        Command::Substitution { range, .. }
        | Command::Group { range, .. }
        | Command::Hold { range }
        | Command::HoldAppend { range }
        | Command::Get { range }
        | Command::GetAppend { range }
        | Command::Exchange { range }
        | Command::Next { range }
        | Command::NextAppend { range }
        | Command::PrintFirstLine { range }
        | Command::DeleteFirstLine { range }
        | Command::Branch { range, .. }
        | Command::Test { range, .. }
        | Command::TestFalse { range, .. } => range.as_ref(),
        Command::Delete { range } | Command::Print { range } | Command::Change { range, .. } => {
            Some(range)
        }
        Command::Insert { address, .. } | Command::Append { address, .. } => {
            return validate_address_pattern(address);
        }
        Command::Quit { address }
        | Command::QuitWithoutPrint { address }
        | Command::ReadFile { range: address, .. }
        | Command::WriteFile { range: address, .. }
        | Command::ReadLine { range: address, .. }
        | Command::WriteFirstLine { range: address, .. }
        | Command::PrintLineNumber { range: address }
        | Command::PrintFilename { range: address }
        | Command::ClearPatternSpace { range: address } => {
            return address.as_ref().map_or(Ok(()), validate_address_pattern);
        }
        Command::Label { .. } => None,
    };

    if let Some((start, end)) = range {
        validate_address_pattern(start)?;
        if end != start {
            validate_address_pattern(end)?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn matches_last_line_from_total_line_count() {
        let context = AddressContext {
            line: "last",
            line_number: 3,
            total_lines: Some(3),
            is_last_line: false,
        };

        assert!(matches_address(&Address::LastLine, &context));
    }

    #[test]
    fn matches_last_line_from_streaming_lookahead() {
        let context = AddressContext {
            line: "last",
            line_number: 3,
            total_lines: None,
            is_last_line: true,
        };

        assert!(matches_address(&Address::LastLine, &context));
    }

    #[test]
    fn matches_negated_pattern_address() {
        let context = AddressContext {
            line: "alpha",
            line_number: 1,
            total_lines: Some(1),
            is_last_line: true,
        };

        assert!(matches_address(
            &Address::Negated(Box::new(Address::Pattern("bravo".to_string()))),
            &context,
        ));
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum ChangeType {
    Unchanged, // Line not modified
    Modified,  // Line content changed
    Added,     // New line inserted
    Deleted,   // Line removed
}

#[derive(Debug, Clone)]
pub struct LineChange {
    pub line_number: usize,
    pub change_type: ChangeType,
    pub content: String,
    /// Pre-change content, populated on `ChangeType::Modified` variants so
    /// that consumers inspecting a `LineChange` can show the before/after
    /// pair. Read from the `#[cfg(test)]` block in `diff_formatter.rs` and
    /// from any downstream library consumer that iterates a `FileDiff`.
    /// The sedx binary itself only writes this field; the `dead_code`
    /// allow is necessary until a non-test reader lands in production.
    #[allow(dead_code)]
    pub old_content: Option<String>,
}

pub(super) fn deleted_line(line_number: usize, content: String) -> LineChange {
    LineChange {
        line_number,
        change_type: ChangeType::Deleted,
        content,
        old_content: None,
    }
}

pub fn contains_input_read(commands: &[Command]) -> bool {
    commands.iter().any(|command| match command {
        Command::Next { .. } | Command::NextAppend { .. } => true,
        Command::Group { commands, .. } => contains_input_read(commands),
        _ => false,
    })
}

pub(super) fn tracks_quiet_selection(commands: &[Command]) -> bool {
    commands.iter().any(|command| match command {
        Command::Next { .. } | Command::NextAppend { .. } | Command::Quit { .. } => true,
        Command::Group { commands, .. } => tracks_quiet_selection(commands),
        _ => false,
    })
}

#[derive(serde::Serialize, serde::Deserialize)]
pub(super) struct SelectedPrefix {
    pub output_start: usize,
    pub input_count: usize,
}

/// A pattern space can span multiple physical input lines after N.
#[derive(serde::Serialize, serde::Deserialize)]
pub(super) struct PatternEdit {
    pub input: std::ops::Range<usize>,
    pub output: std::ops::Range<usize>,
    pub replacement: Option<usize>,
    pub report_replacement_source: bool,
    pub selection: Option<Vec<SelectedPrefix>>,
}

impl PatternEdit {
    pub fn selected_changes<T: PartialEq>(
        &self,
        old: &[T],
        new: &[T],
        include_unchanged: bool,
        old_text: impl Fn(&T) -> String,
        new_text: impl Fn(&T) -> String,
    ) -> Vec<LineChange> {
        let prefixes = self.selection.as_deref().expect("selected pattern");
        // Each print starts at the beginning of the pattern. A later print
        // can duplicate that prefix and also select newly appended input.
        let mut sources = vec![None; new.len()];
        let mut retained = 0;
        for prefix in prefixes {
            for index in retained..prefix.input_count {
                sources[prefix.output_start - self.output.start + index] = Some(index);
            }
            retained = retained.max(prefix.input_count);
        }

        // A change replaces the first physical line still unaccounted for
        // after earlier prints from this pattern.
        if let Some(replacement) = self.replacement
            && retained < old.len()
        {
            sources[replacement - self.output.start] = Some(retained);
            retained += 1;
        }

        let mut changes = Vec::new();
        for (index, (line, source)) in new.iter().zip(sources).enumerate() {
            let previous = source.map(|source| &old[source]);
            let change_type = match previous {
                Some(previous) if previous == line && include_unchanged => ChangeType::Unchanged,
                Some(previous) if previous == line => continue,
                Some(_) => ChangeType::Modified,
                None => ChangeType::Added,
            };
            changes.push(LineChange {
                line_number: match source {
                    Some(source)
                        if self.report_replacement_source
                            && self.replacement == Some(self.output.start + index) =>
                    {
                        self.input.start + source + 1
                    }
                    _ => self.output.start + index + 1,
                },
                old_content: previous
                    .filter(|_| change_type == ChangeType::Modified)
                    .map(&old_text),
                change_type,
                content: new_text(line),
            });
        }
        changes.extend(
            old.iter()
                .enumerate()
                .skip(retained)
                .map(|(index, line)| deleted_line(self.input.start + index + 1, old_text(line))),
        );
        changes
    }

    pub fn changes(
        &self,
        old: impl IntoIterator<Item = String>,
        new: impl IntoIterator<Item = String>,
    ) -> impl Iterator<Item = LineChange> {
        let mut old = old.into_iter();
        let added_or_replaced = self
            .output
            .clone()
            .zip(new)
            .map(|(index, content)| {
                let replaced = self.replacement == Some(index);
                LineChange {
                    line_number: if replaced && self.report_replacement_source {
                        self.input.start + 1
                    } else {
                        index + 1
                    },
                    change_type: if replaced {
                        ChangeType::Modified
                    } else {
                        ChangeType::Added
                    },
                    content,
                    old_content: replaced.then(|| old.next()).flatten(),
                }
            })
            .collect::<Vec<_>>();
        let first_deleted = self.input.start + usize::from(self.replacement.is_some());
        added_or_replaced.into_iter().chain(
            (first_deleted..)
                .zip(old)
                .map(|(index, line)| deleted_line(index + 1, line)),
        )
    }
}

pub(super) fn negated_step_end(range: &(Address, Address)) -> Option<&Address> {
    match range {
        (Address::Step { .. }, Address::Negated(end))
            if matches!(end.as_ref(), Address::LineNumber(_) | Address::LastLine) =>
        {
            Some(end)
        }
        _ => None,
    }
}

pub(super) fn original_line_text(line: &[u8]) -> String {
    let content = line
        .strip_suffix(b"\r\n")
        .or_else(|| line.strip_suffix(b"\n"))
        .unwrap_or(line);
    String::from_utf8_lossy(content).into_owned()
}

pub(super) fn output_line_text(line: &[u8]) -> String {
    String::from_utf8_lossy(line.strip_suffix(b"\n").unwrap_or(line)).into_owned()
}

pub(super) fn source_line_content(line: &str) -> &str {
    line.strip_suffix("\r\n")
        .or_else(|| line.strip_suffix('\n'))
        .unwrap_or(line)
}

// Keep an input CRLF in the comparison when the script emits those exact
// bytes. Otherwise compare against the line content the script received.
pub(super) fn rewrite_diff_input(original: &str, rewritten: &str) -> String {
    let mut rewritten = rewritten.split_inclusive('\n');
    let mut baseline = String::with_capacity(original.len());
    for line in original.split_inclusive('\n') {
        if rewritten.next() == Some(line) {
            baseline.push_str(line);
        } else {
            baseline.push_str(source_line_content(line));
            baseline.push('\n');
        }
    }
    baseline
}

pub(super) fn diff_line_changes(
    old_text: &str,
    new_text: &str,
    include_unchanged: bool,
) -> Vec<LineChange> {
    use similar::{DiffTag, TextDiff};

    let diff = TextDiff::from_lines(old_text, new_text);
    let old_lines = diff.old_lookup();
    let new_lines = diff.new_lookup();
    let mut changes = Vec::new();

    for op in diff.ops() {
        let (tag, old, mut new) = op.as_tag_tuple();
        if tag == DiffTag::Equal {
            if include_unchanged {
                changes.extend(new.map(|index| LineChange {
                    line_number: index + 1,
                    change_type: ChangeType::Unchanged,
                    content: new_lines[index].trim_end_matches('\n').to_owned(),
                    old_content: None,
                }));
            }
            continue;
        }

        // Pair replacements within this operation. An earlier insertion or
        // deletion can shift the new range without changing the pairing.
        for old_index in old {
            let old_content = old_lines[old_index].trim_end_matches('\n').to_owned();
            changes.push(match new.next() {
                Some(new_index) => LineChange {
                    line_number: new_index + 1,
                    change_type: ChangeType::Modified,
                    content: new_lines[new_index].trim_end_matches('\n').to_owned(),
                    old_content: Some(old_content),
                },
                None => LineChange {
                    line_number: old_index + 1,
                    change_type: ChangeType::Deleted,
                    content: old_content,
                    old_content: None,
                },
            });
        }
        changes.extend(new.map(|index| LineChange {
            line_number: index + 1,
            change_type: ChangeType::Added,
            content: new_lines[index].trim_end_matches('\n').to_owned(),
            old_content: None,
        }));
    }

    changes
}

#[derive(Debug)]
pub struct FileDiff {
    pub file_path: String,
    pub changes: Vec<LineChange>,
    pub all_lines: Vec<(usize, String, ChangeType)>, // (line_number, content, change_type)
    pub printed_lines: Vec<String>,                  // Lines from print commands
    pub is_streaming: bool, // True if processed in streaming mode (all_lines may be empty)
}

#[derive(Clone, Copy, Hash, PartialEq, Eq)]
pub struct MixedRangeKey {
    pub command_index: usize,
    pub group_command_index: Option<usize>,
}

#[derive(Clone, PartialEq)]
pub enum MixedRangeState {
    LookingForPattern,
    InRangeUntilLine { target_line: usize },
    InRangeUntilPattern { end_pattern: String },
    Finished,
}

#[derive(Clone, PartialEq)]
pub enum PatternRangeState {
    LookingForStart,
    InRange,
}

/// Shared substitution logic to ensure consistency between streaming and in-memory modes.
pub struct SubstitutionEngine {
    regex_flavor: RegexFlavor,
}

impl SubstitutionEngine {
    pub fn new(regex_flavor: RegexFlavor) -> Self {
        Self { regex_flavor }
    }

    /// Validate address and substitution patterns before processing any file lines.
    pub fn validate_patterns(&self, commands: &[Command]) -> Result<()> {
        for command in commands {
            validate_command_address_patterns(command)?;
            match command {
                Command::Substitution { pattern, flags, .. } => {
                    compile_regex_with_context(pattern, self.regex_flavor, flags.case_insensitive)?;
                }
                Command::Group { commands, .. } => self.validate_patterns(commands)?,
                _ => {}
            }
        }
        Ok(())
    }

    /// Apply substitution to a single line
    pub fn apply(
        &self,
        line: &str,
        pattern: &str,
        replacement: &str,
        flags: &SubstitutionFlags,
    ) -> Result<String> {
        let global = flags.global;
        let case_insensitive = flags.case_insensitive;
        let nth_occurrence = flags.nth;

        let processed_replacement = prepare_replacement(replacement);

        let re = compile_regex_with_context(pattern, self.regex_flavor, case_insensitive)?;

        let replacement = processed_replacement.as_str();
        match nth_occurrence {
            Some(0) => Ok(re.replace_all(line, replacement).into_owned()),
            Some(n) => {
                let mut result = String::with_capacity(line.len());
                let mut last_end = 0;
                for captures in re.captures_iter(line).skip(n - 1) {
                    let matched = captures
                        .get(0)
                        .expect("a capture set includes the whole match");
                    result.push_str(&line[last_end..matched.start()]);
                    captures.expand(replacement, &mut result);
                    last_end = matched.end();
                    if !global {
                        break;
                    }
                }
                result.push_str(&line[last_end..]);
                Ok(result)
            }
            None if global => Ok(re.replace_all(line, replacement).into_owned()),
            None => Ok(re.replace(line, replacement).into_owned()),
        }
    }

    /// Process escape sequences in replacement string
    /// Supports: \n, \t, \r, \\, \xHH, \uHHHH
    #[allow(dead_code, reason = "public library API also compiled into the CLI")]
    pub fn process_replacement_escapes(&self, replacement: &str) -> String {
        decode_replacement_escapes(replacement, false)
    }
}

pub(crate) fn prepare_replacement(replacement: &str) -> String {
    decode_replacement_escapes(replacement, true)
}

fn decode_replacement_escapes(replacement: &str, for_expansion: bool) -> String {
    let mut result = String::with_capacity(replacement.len());
    let mut chars = replacement.chars().peekable();
    let mut fragment_start = 0;

    while let Some(c) = chars.next() {
        if c == '\\' {
            match chars.peek() {
                Some('n') => {
                    result.push('\n');
                    chars.next();
                }
                Some('t') => {
                    result.push('\t');
                    chars.next();
                }
                Some('r') => {
                    result.push('\r');
                    chars.next();
                }
                Some('\\') => {
                    result.push('\\');
                    chars.next();
                }
                Some(&kind @ ('x' | 'u')) => {
                    chars.next();
                    let width = if kind == 'x' { 2 } else { 4 };
                    let mut codepoint = 0;
                    let mut digits = 0;
                    for _ in 0..width {
                        let Some(digit) = chars.peek().and_then(|c| c.to_digit(16)) else {
                            break;
                        };
                        chars.next();
                        codepoint = codepoint * 16 + digit;
                        digits += 1;
                    }
                    if for_expansion {
                        // A decoded character is literal. Finish any preceding reference
                        // before appending it so it cannot change the reference's name.
                        let fragment = delimit_replacement_references(&result[fragment_start..]);
                        result.truncate(fragment_start);
                        result.push_str(&fragment);
                    }
                    if digits != 0
                        && let Some(decoded) = char::from_u32(codepoint)
                    {
                        if for_expansion && decoded == '$' {
                            result.push('$');
                        }
                        result.push(decoded);
                    }
                    fragment_start = result.len();
                }
                Some(&c) => {
                    // Unknown escape, keep as-is
                    result.push('\\');
                    result.push(c);
                    chars.next();
                }
                None => {
                    result.push('\\');
                }
            }
        } else if c == '$' {
            match chars.peek() {
                Some('$') => {
                    chars.next();
                    result.push_str("$$");
                }
                Some('&') => {
                    chars.next();
                    result.push_str("${0}");
                }
                _ => result.push('$'),
            }
        } else {
            result.push(c);
        }
    }

    result
}

// Make a replacement fragment safe to join with literal text. Capture
// names must end within the fragment, and stray dollars must stay literal.
pub(crate) fn delimit_replacement_references(mut fragment: &str) -> String {
    let mut out = String::with_capacity(fragment.len());
    while let Some((literal, suffix)) = fragment.split_once('$') {
        out.push_str(literal);
        if let Some(after_pair) = suffix.strip_prefix('$') {
            out.push_str("$$");
            fragment = after_pair;
            continue;
        }
        if let Some((_, rest)) = suffix
            .strip_prefix('{')
            .and_then(|name| name.split_once('}'))
        {
            out.push('$');
            out.push_str(&suffix[..suffix.len() - rest.len()]);
            fragment = rest;
            continue;
        }
        let rest = suffix.trim_start_matches(|ch: char| ch.is_ascii_alphanumeric() || ch == '_');
        if rest.len() == suffix.len() {
            out.push_str("$$");
        } else {
            out.push_str("${");
            out.push_str(&suffix[..suffix.len() - rest.len()]);
            out.push('}');
        }
        fragment = rest;
    }
    out.push_str(fragment);
    out
}
