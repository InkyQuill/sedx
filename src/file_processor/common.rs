#[cfg(all(target_os = "linux", target_env = "gnu"))]
pub(crate) mod locale_regex;
pub(crate) mod sed_regex;
pub(crate) mod spool;
use crate::cli::RegexFlavor;
use crate::command::{
    Address, AddressPattern, Command, CommandAddress, CommandText, SubstitutionFlags,
};
use crate::regex_error::compile_regex_with_context;
use anyhow::{Context, Result, ensure};
use regex::Regex;
pub use sed_regex::PreviousRegex;
use std::collections::HashMap;
use std::path::Path;
use std::sync::{Arc, Mutex};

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

#[allow(dead_code, reason = "public library API also compiled into the CLI")]
pub fn matches_address(address: &Address, context: &AddressContext<'_>) -> bool {
    SubstitutionEngine::new(RegexFlavor::PCRE).matches_address(address, context)
}

fn matches_address_with(
    address: &Address,
    context: &AddressContext<'_>,
    match_pattern: &impl Fn(AddressPattern<'_>, &str) -> bool,
) -> bool {
    match address {
        Address::Any => true,
        Address::Offset(_) | Address::Pair(..) => false,
        Address::RangeEnd(inner) => matches_address_with(inner, context, match_pattern),
        Address::NextMultiple(step) => *step == 0 || context.line_number.is_multiple_of(*step),
        Address::LineNumber(n) => {
            if *n == 0 {
                context.line_number == 0
            } else {
                context.line_number == *n
            }
        }
        Address::Pattern(_) | Address::RangeEndPattern(_) | Address::Regex { .. } => {
            let pattern = address.pattern().expect("regex address");
            match_pattern(pattern, context.line)
        }
        Address::FirstLine => context.line_number == 1,
        Address::LastLine => context
            .total_lines
            .map_or(context.is_last_line, |total| context.line_number == total),
        Address::Negated(inner) => !matches_address_with(inner, context, match_pattern),
        Address::Relative { base, offset } => {
            let base_line = match base.as_ref() {
                Address::LineNumber(n) => *n as isize,
                _ => context.line_number as isize,
            };
            base_line.saturating_add(*offset) == context.line_number as isize
        }
        Address::Step { start, step } => {
            *step != 0
                && context.line_number >= *start
                && (context.line_number - *start).is_multiple_of(*step)
        }
    }
}

fn validate_address_pattern(engine: &SubstitutionEngine, address: &Address) -> Result<()> {
    match address {
        Address::Pair(start, end) => {
            validate_address_pattern(engine, start)?;
            validate_address_pattern(engine, end)?;
        }
        Address::Pattern(_) | Address::RangeEndPattern(_) | Address::Regex { .. } => {
            let pattern = address.pattern().expect("regex address");
            if engine.byte_mode() {
                engine
                    .sed
                    .validate(
                        pattern.sed_source,
                        engine.extended(),
                        pattern.case_insensitive,
                        pattern.multiline,
                        None,
                    )
                    .or_else(|error| {
                        #[cfg(all(target_os = "linux", target_env = "gnu"))]
                        if error.is::<locale_regex::CompileMemoryExhausted>() {
                            return Err(error);
                        }
                        Err(error)
                            .with_context(|| format!("Invalid regex address /{}/", pattern.source))
                    })?;
            } else {
                engine
                    .validate_modern_pattern(
                        pattern.source,
                        pattern.case_insensitive,
                        pattern.multiline,
                    )
                    .with_context(|| format!("Invalid regex address /{}/", pattern.source))?;
            }
        }
        Address::Negated(inner)
        | Address::RangeEnd(inner)
        | Address::Relative { base: inner, .. } => {
            validate_address_pattern(engine, inner)?;
        }
        Address::LineNumber(_)
        | Address::FirstLine
        | Address::LastLine
        | Address::Step { .. }
        | Address::Any
        | Address::Offset(_)
        | Address::NextMultiple(_) => {}
    }
    Ok(())
}

fn validate_command_address_patterns(engine: &SubstitutionEngine, command: &Command) -> Result<()> {
    match command.address() {
        CommandAddress::Any => Ok(()),
        CommandAddress::Single(address) => validate_address_pattern(engine, address),
        CommandAddress::Range(start, end) => {
            validate_address_pattern(engine, start)?;
            validate_address_pattern(engine, end)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cache_preserves_entries_across_index_creation_and_failed_preparation() {
        let mut cache = ScriptCache::default();
        for i in 0..12 {
            let text = i.to_string();
            assert!(
                cache
                    .get_or_prepare(&text, |_| anyhow::bail!("invalid"))
                    .is_err()
            );
            assert_eq!(*cache.get_or_prepare(&text, |_| Ok(i)).unwrap(), i);
            for j in 0..=i {
                assert_eq!(
                    *cache
                        .get_or_prepare(&j.to_string(), |_| panic!("cache miss"))
                        .unwrap(),
                    j
                );
            }
        }
    }

    #[test]
    fn origin_tracking_stops_at_the_last_anchor_but_keeps_insertions() {
        let mut origins = Origins::default();
        assert!(!origins.needs_edit(0, 0));
        origins = Origins::input(0);
        assert!(origins.needs_edit(0, 0));
        assert!(!origins.needs_edit(0, 1));
        origins.append(4, &Origins::input(1));
        let edits = [(0..1, 3), (4..4, 1), (4..5, 2), (6..6, 1)];
        let retained: Vec<_> = edits
            .into_iter()
            .filter(|(range, _)| origins.needs_edit(range.start, range.end))
            .collect();
        assert_eq!(retained, [(0..1, 3), (4..4, 1)]);
        origins.substitute(&retained);
        assert_eq!(origins.as_slice(), &[(0, 0), (7, 1)]);
    }

    #[test]
    fn line_diff_preserves_types_positions_and_contents() {
        let changes = diff_line_changes(
            "drop\nfirst\nold\nsecond\n",
            "first\nnew\nsecond\nappend\n",
            true,
        );
        let rows: Vec<_> = changes
            .iter()
            .map(|line| {
                (
                    line.line_number,
                    &line.change_type,
                    line.content.as_str(),
                    line.old_content.as_deref(),
                )
            })
            .collect();
        assert_eq!(
            rows,
            [
                (1, &ChangeType::Deleted, "drop", None),
                (1, &ChangeType::Unchanged, "first", None),
                (2, &ChangeType::Modified, "new", Some("old")),
                (3, &ChangeType::Unchanged, "second", None),
                (4, &ChangeType::Added, "append", None),
            ]
        );
    }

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

#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
pub enum ChangeType {
    Unchanged, // Line not modified
    Modified,  // Line content changed
    Added,     // New line inserted
    Deleted,   // Line removed
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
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

/// Immutable command data shared by processors running the same script.
#[derive(Clone)]
pub(crate) struct PreparedScript {
    pub(super) commands: Arc<[Command]>,
    pub(super) flavor: RegexFlavor,
}

impl PreparedScript {
    pub(crate) fn commands(&self) -> &[Command] {
        &self.commands
    }

    pub(crate) fn new(mut commands: Vec<Command>, flavor: RegexFlavor) -> Self {
        store_literals(&mut commands, flavor);
        Self {
            commands: commands.into(),
            flavor,
        }
    }
}

fn store_literals(commands: &mut [Command], flavor: RegexFlavor) {
    if flavor == RegexFlavor::PCRE {
        return;
    }
    for command in commands {
        match command {
            Command::Group { commands, .. } => store_literals(commands, flavor),
            Command::Append { text, .. }
            | Command::Change { text, .. }
            | Command::Insert { text, .. } => {
                *text = CommandText::Utf8(sed_regex::store(text.as_bytes()));
            }
            _ => {}
        }
    }
}

/// GNU sed measures the escaped byte sequence and reserves a column for a
/// continuation backslash. The final dollar simply follows the last byte.
pub(super) fn list_pattern(text: &str, byte_mode: bool, width: usize) -> String {
    use std::borrow::Cow;

    let bytes = if byte_mode {
        Cow::Owned(sed_regex::bytes(text))
    } else {
        Cow::Borrowed(text.as_bytes())
    };
    let mut output = String::new();
    let mut column = 0;
    for &byte in bytes.iter() {
        let octal = [
            b'\\',
            b'0' + (byte >> 6),
            b'0' + ((byte >> 3) & 7),
            b'0' + (byte & 7),
        ];
        let literal = [byte];
        let escaped: &[u8] = match byte {
            b'\\' => br"\\",
            7 => br"\a",
            8 => br"\b",
            b'\t' => br"\t",
            b'\n' => br"\n",
            11 => br"\v",
            12 => br"\f",
            b'\r' => br"\r",
            b' '..=b'~' => &literal,
            _ => &octal,
        };
        if width != 0 && column + escaped.len() >= width {
            output.push_str("\\\n");
            column = 0;
        }
        output.extend(escaped.iter().copied().map(char::from));
        column += escaped.len();
    }
    output.push('$');
    output
}

pub(super) fn display_text(text: &str, byte_mode: bool) -> String {
    if byte_mode {
        String::from_utf8_lossy(&sed_regex::bytes(text)).into_owned()
    } else {
        text.to_owned()
    }
}

pub(super) fn display_changes(changes: &mut [LineChange]) {
    for change in changes {
        if !change.content.is_ascii() {
            change.content = display_text(&change.content, true);
        }
        if let Some(old) = &mut change.old_content
            && !old.is_ascii()
        {
            *old = display_text(old, true);
        }
    }
}

pub fn can_rewrite_files(commands: &[Command], quiet: bool) -> bool {
    commands_can_modify_files(commands, true) || quiet && contains_explicit_print(commands)
}

fn commands_can_modify_files(commands: &[Command], include_auxiliary_reads: bool) -> bool {
    for cmd in commands {
        match cmd {
            Command::Print { .. }
            | Command::Next { .. }
            | Command::NextAppend { .. }
            | Command::PrintFirstLine { .. }
            | Command::Label { .. }
            | Command::Branch { .. }
            | Command::Test { .. }
            | Command::TestFalse { .. }
            | Command::List { .. }
            | Command::PrintLineNumber { .. }
            | Command::PrintFilename { .. } => continue,
            Command::ReadFile { .. } | Command::ReadLine { .. } if !include_auxiliary_reads => {
                continue;
            }
            Command::Group {
                commands: inner, ..
            } => {
                if commands_can_modify_files(inner, include_auxiliary_reads) {
                    return true;
                }
            }
            _ => return true,
        }
    }
    false
}

pub(crate) fn contains_quit(commands: &[Command]) -> bool {
    commands.iter().any(|command| match command {
        Command::Quit { .. } | Command::QuitWithoutPrint { .. } => true,
        Command::Group { commands, .. } => contains_quit(commands),
        _ => false,
    })
}

fn contains_explicit_print(commands: &[Command]) -> bool {
    commands.iter().any(|command| match command {
        Command::Print { .. } | Command::PrintFirstLine { .. } => true,
        Command::Substitution { flags, .. } => flags.print,
        Command::Group { commands, .. } => contains_explicit_print(commands),
        _ => false,
    })
}

#[allow(dead_code, reason = "used by the CLI build of this module")]
pub(crate) fn contains_external_write(commands: &[Command]) -> bool {
    commands.iter().any(|command| match command {
        Command::Group { commands, .. } => contains_external_write(commands),
        command => command.output_filename().is_some(),
    })
}

pub fn contains_input_read(commands: &[Command]) -> bool {
    commands.iter().any(|command| match command {
        Command::Next { .. } | Command::NextAppend { .. } => true,
        Command::Group { commands, .. } => contains_input_read(commands),
        _ => false,
    })
}

/// Byte offsets at which physical input records entered a buffer.
#[derive(Clone, Default)]
pub(super) struct Origins(OriginAnchors);

#[derive(Clone, Default)]
enum OriginAnchors {
    #[default]
    Empty,
    Single((usize, usize)),
    Multiple(Vec<(usize, usize)>),
}

impl OriginAnchors {
    fn as_slice(&self) -> &[(usize, usize)] {
        match self {
            Self::Empty => &[],
            Self::Single(anchor) => std::slice::from_ref(anchor),
            Self::Multiple(anchors) => anchors,
        }
    }
}

#[derive(Clone, Default, serde::Serialize, serde::Deserialize)]
#[serde(untagged)]
pub(super) enum Sources {
    #[default]
    Missing,
    Single(Option<usize>),
    Multiple(Vec<Option<usize>>),
}

impl Sources {
    pub(super) fn as_slice(&self) -> &[Option<usize>] {
        match self {
            Self::Missing => &[],
            Self::Single(source) => std::slice::from_ref(source),
            Self::Multiple(sources) => sources,
        }
    }
}

impl Origins {
    pub fn input(index: usize) -> Self {
        Self(OriginAnchors::Single((0, index)))
    }

    pub fn append(&mut self, offset: usize, other: &Self) {
        let other = other.as_slice();
        if other.is_empty() {
            return;
        }
        match &mut self.0 {
            OriginAnchors::Empty => {
                self.0 = if let [anchor] = other {
                    OriginAnchors::Single((offset + anchor.0, anchor.1))
                } else {
                    OriginAnchors::Multiple(
                        other
                            .iter()
                            .map(|&(at, index)| (offset + at, index))
                            .collect(),
                    )
                };
            }
            OriginAnchors::Single(anchor) => {
                let first = *anchor;
                let mut anchors = Vec::with_capacity(other.len() + 1);
                anchors.push(first);
                anchors.extend(other.iter().map(|&(at, index)| (offset + at, index)));
                self.0 = OriginAnchors::Multiple(anchors);
            }
            OriginAnchors::Multiple(anchors) => {
                anchors.extend(other.iter().map(|&(at, index)| (offset + at, index)));
            }
        }
    }

    pub fn discard_prefix(&mut self, offset: usize) {
        match &mut self.0 {
            OriginAnchors::Empty => {}
            OriginAnchors::Single(anchor) => {
                if let Some(new_offset) = anchor.0.checked_sub(offset) {
                    anchor.0 = new_offset;
                } else {
                    self.0 = OriginAnchors::Empty;
                }
            }
            OriginAnchors::Multiple(anchors) => anchors.retain_mut(|(at, _)| {
                if let Some(new_offset) = at.checked_sub(offset) {
                    *at = new_offset;
                    true
                } else {
                    false
                }
            }),
        }
    }

    pub fn is_single_source(&self, index: usize, text_len: usize) -> bool {
        matches!(self.as_slice(), [(offset, source)] if *source == index && *offset <= text_len)
    }

    fn as_slice(&self) -> &[(usize, usize)] {
        self.0.as_slice()
    }

    pub fn sources(&self, text: &str) -> Sources {
        let mut anchors = self.as_slice().iter().peekable();
        let mut offset = 0;
        let mut next_source = |line: &str| {
            let end = offset + line.len();
            let mut source = None;
            while let Some(&(_, index)) = anchors.next_if(|&&(at, _)| at <= end) {
                source.get_or_insert(index);
            }
            offset = end + 1;
            source
        };
        let mut lines = text.split('\n');
        let first = next_source(lines.next().expect("split yields one record"));
        let Some(second) = lines.next() else {
            return Sources::Single(first);
        };
        let mut sources = Vec::with_capacity(2 + lines.size_hint().0);
        sources.push(first);
        sources.push(next_source(second));
        sources.extend(lines.map(next_source));
        Sources::Multiple(sources)
    }

    // Anchors are ordered by input offset. Only insertions can move
    // an anchor at the exact start of an edit.
    fn needs_edit(&self, start: usize, end: usize) -> bool {
        self.as_slice()
            .last()
            .is_some_and(|&(at, _)| start < at || (start == at && start == end))
    }

    fn substitute(&mut self, edits: &[(std::ops::Range<usize>, usize)]) {
        let mut edits = edits.iter().peekable();
        let mut before = 0;
        let mut after = 0;
        let mut retain = |(at, _): &mut (usize, usize)| {
            while let Some((old, new_len)) = edits.peek()
                && old.end <= *at
                // An insertion at an anchor precedes the original text.
                && (old.start < *at || old.is_empty())
            {
                after += old.start - before + new_len;
                before = old.end;
                edits.next();
            }
            if edits
                .peek()
                .is_some_and(|(old, _)| old.start < *at && *at < old.end)
            {
                return false;
            }
            *at = after + (*at - before);
            true
        };
        match &mut self.0 {
            OriginAnchors::Empty => {}
            OriginAnchors::Single(anchor) => {
                if !retain(anchor) {
                    self.0 = OriginAnchors::Empty;
                }
            }
            OriginAnchors::Multiple(anchors) => anchors.retain_mut(retain),
        }
    }
}

#[derive(serde::Serialize, serde::Deserialize)]
pub(super) struct SelectedPrefix {
    pub output_start: usize,
    pub sources: Sources,
}

/// A pattern space can span multiple physical input lines after N.
#[derive(serde::Serialize, serde::Deserialize)]
pub(super) struct PatternEdit {
    pub input: std::ops::Range<usize>,
    pub output: std::ops::Range<usize>,
    pub replacement: Option<usize>,
    pub selection: Option<Vec<SelectedPrefix>>,
}

impl PatternEdit {
    pub fn insertion(input: usize, output: std::ops::Range<usize>) -> Self {
        Self {
            input: input..input,
            output,
            replacement: None,
            selection: None,
        }
    }

    pub fn selected_changes<T: PartialEq>(
        &self,
        old: &[T],
        new: &[T],
        include_unchanged: bool,
        old_text: impl Fn(&T) -> String,
        new_text: impl Fn(&T) -> String,
    ) -> Vec<LineChange> {
        let prefixes = self.selection.as_deref().expect("selected pattern");
        let mut sources = vec![None; new.len()];
        let mut retained = vec![false; old.len()];
        for prefix in prefixes {
            let start = prefix.output_start - self.output.start;
            for (slot, origin) in sources
                .iter_mut()
                .skip(start)
                .zip(prefix.sources.as_slice())
            {
                let Some(index) = origin.and_then(|origin| origin.checked_sub(self.input.start))
                else {
                    continue;
                };
                if let Some(seen) = retained.get_mut(index)
                    && !*seen
                {
                    *slot = Some(index);
                    *seen = true;
                }
            }
        }

        // c replaces the first consumed input record that was not printed.
        if let Some(replacement) = self.replacement
            && let Some(index) = retained.iter().position(|&seen| !seen)
            && let Some(slot) = sources.get_mut(replacement - self.output.start)
        {
            *slot = Some(index);
            retained[index] = true;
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
                line_number: self.output.start + index + 1,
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
                .filter(|(index, _)| !retained[*index])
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
                    line_number: index + 1,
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

/// File-writing effects observed during execution, independent of stdout.
#[derive(Clone, Copy, Default)]
pub(super) struct FileEffects {
    pub edited: bool,
    pub selected: bool,
    pub metadata: bool,
    pub listed: bool,
    pub input_read: bool,
    pub quit_status: Option<u8>,
}

impl FileEffects {
    pub fn preserves_input(self, quiet: bool, commands: &[Command]) -> bool {
        if !quiet || self.edited || self.selected || contains_quit(commands) {
            return false;
        }
        // A list display cannot suppress a rewrite to an empty selection.
        if self.metadata || self.listed && !can_rewrite_files(commands, quiet) {
            return true;
        }
        // An auxiliary read that emits no bytes leaves a quiet input intact
        // when there is no other command that can select or edit file content.
        commands_can_modify_files(commands, true)
            && !commands_can_modify_files(commands, false)
            && !contains_explicit_print(commands)
    }

    pub fn reports_selection(self, preview_selection: bool) -> bool {
        // Metadata alone has no selection. Reads can suppress
        // physical input records even when the script also prints metadata.
        preview_selection && (!(self.metadata || self.listed) || self.input_read)
    }
}

/// A record in LF mode. A carriage return is ordinary payload.
#[derive(Clone, Copy)]
pub(super) struct Record<T> {
    pub text: T,
    pub terminated: bool,
}

impl<'a> Record<&'a str> {
    pub fn from_source(raw: &'a str) -> Self {
        Self {
            text: raw.strip_suffix('\n').unwrap_or(raw),
            terminated: raw.ends_with('\n'),
        }
    }

    pub fn first(self) -> Self {
        self.text.split_once('\n').map_or(self, |(text, _)| Self {
            text,
            terminated: true,
        })
    }
}

/// Each output channel defers a missing LF until the next emission.
pub(super) fn write_record(
    writer: &mut impl std::io::Write,
    pending_lf: &mut bool,
    record: Record<&[u8]>,
) -> std::io::Result<()> {
    if *pending_lf {
        writer.write_all(b"\n")?;
    }
    writer.write_all(record.text)?;
    if record.terminated {
        writer.write_all(b"\n")?;
    }
    *pending_lf = !record.terminated;
    Ok(())
}

pub(super) fn original_line_text(line: &[u8]) -> String {
    output_line_text(line)
}

pub(super) fn output_line_text(line: &[u8]) -> String {
    String::from_utf8_lossy(line.strip_suffix(b"\n").unwrap_or(line)).into_owned()
}

pub(super) fn source_line_content(line: &str) -> &str {
    Record::from_source(line).text
}

pub(super) fn diff_line_changes(
    old_text: &str,
    new_text: &str,
    include_unchanged: bool,
) -> Vec<LineChange> {
    use similar::{DiffTag, TextDiff};

    // The fallback diff also splits on bare CR. Keep its tokenization
    // for those inputs so context rows and line numbers stay identical.
    if old_text == new_text && !new_text.contains('\r') {
        return if include_unchanged {
            new_text
                .split_terminator('\n')
                .enumerate()
                .map(|(index, content)| LineChange {
                    line_number: index + 1,
                    change_type: ChangeType::Unchanged,
                    content: content.to_owned(),
                    old_content: None,
                })
                .collect()
        } else {
            Vec::new()
        };
    }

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
    /// Process status requested by an executed quit command.
    pub quit_status: Option<u8>,
    pub is_streaming: bool, // True if processed in streaming mode (all_lines may be empty)
}

/// A file diff with the provenance needed to format explicit prints for a terminal.
///
/// Obtain it with [`FileProcessor::process_file_report`](crate::file_processor::FileProcessor::process_file_report)
/// or [`StreamProcessor::process_streaming_report`](crate::file_processor::StreamProcessor::process_streaming_report).
/// Render it with [`DiffFormatter::format_file_report`](crate::diff_formatter::DiffFormatter::format_file_report).
#[derive(Debug)]
pub struct FileReport {
    pub(crate) diff: FileDiff,
    pub(crate) listing_wraps: Vec<usize>,
}

impl FileReport {
    /// Access the original diff and explicit print values.
    pub fn diff(&self) -> &FileDiff {
        &self.diff
    }
}

pub(super) fn flatten_commands<'a>(
    commands: &'a [Command],
    entries: &mut Vec<(&'a Command, usize)>,
) {
    for command in commands {
        let index = entries.len();
        entries.push((command, 0));
        if let Command::Group { commands, .. } = command {
            flatten_commands(commands, entries);
        }
        entries[index].1 = entries.len();
    }
}

#[derive(Clone, Copy, Default)]
pub(super) enum RangeState {
    #[default]
    Initial,
    Open {
        target: Option<usize>,
    },
    Closed,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum RangeMatch {
    Outside,
    /// The command is selected and its range is still open.
    Inside,
    /// The command is selected with a closed range or no range at all.
    End,
}

impl RangeMatch {
    fn single(selected: bool) -> Self {
        if selected { Self::End } else { Self::Outside }
    }
}

impl RangeState {
    pub(super) fn visit(
        &mut self,
        address: CommandAddress<'_>,
        line: usize,
        mut matches: impl FnMut(&Address) -> Result<bool>,
    ) -> Result<RangeMatch> {
        let (start, mut end) = match address {
            CommandAddress::Any => return Ok(RangeMatch::End),
            CommandAddress::Single(address) => {
                return Ok(RangeMatch::single(matches(address)?));
            }
            CommandAddress::Range(start, end) => (start, end),
        };
        let mut negated = false;
        while let Address::Negated(inner) = end {
            end = inner;
            negated = !negated;
        }
        let selected = self.visit_range(start, end, line, &mut matches)?;
        Ok(if selected == negated {
            RangeMatch::Outside
        } else if matches!(self, Self::Open { .. }) {
            RangeMatch::Inside
        } else {
            RangeMatch::End
        })
    }

    fn visit_range(
        &mut self,
        start: &Address,
        end: &Address,
        line: usize,
        matches: &mut impl FnMut(&Address) -> Result<bool>,
    ) -> Result<bool> {
        if let (Address::LineNumber(first), Address::Relative { offset, .. }) = (start, end)
            && *offset < 0
        {
            if line < first.saturating_add_signed(*offset) || line > *first {
                *self = Self::Closed;
                return Ok(false);
            }
            *self = if line == *first {
                Self::Closed
            } else {
                Self::Open { target: None }
            };
            return Ok(true);
        }

        let mut opened_now = false;
        if !matches!(self, Self::Open { .. }) {
            let opens = match start {
                Address::LineNumber(first) => matches!(self, Self::Initial) && line >= *first,
                // The special 0,/regex/ range starts open before the first visit.
                Address::FirstLine => matches!(self, Self::Initial),
                _ => matches(start)?,
            };
            if !opens {
                return Ok(false);
            }
            let target = match end {
                Address::Relative { offset, .. } => Some(line.saturating_add_signed(*offset)),
                Address::Offset(offset) => Some(line.saturating_add(*offset)),
                Address::NextMultiple(step) if *step != 0 => {
                    Some(line.saturating_add(step - line % step))
                }
                _ => None,
            };
            *self = Self::Open { target };
            opened_now = !matches!(start, Address::FirstLine);
        }

        if let Address::LineNumber(last) = end {
            if line >= *last {
                *self = Self::Closed;
            }
            // On a fresh opening past the end, include this visit only if
            // the start itself matches (as opposed to a skipped numeric start).
            return Ok(line <= *last
                || opened_now && !matches!(start, Address::LineNumber(first) if line != *first));
        }

        let Self::Open { target } = *self else {
            unreachable!("range is open");
        };
        let closes = match end {
            Address::Relative { offset, .. } => {
                (!opened_now || *offset <= 0) && target.is_some_and(|target| line >= target)
            }
            Address::Offset(_) => !opened_now && target.is_some_and(|target| line >= target),
            Address::NextMultiple(_) => target.is_none_or(|target| !opened_now && line >= target),
            _ if end.pattern().is_some() && opened_now => false,
            _ => matches(end)?,
        };
        if closes {
            *self = Self::Closed;
        }
        Ok(true)
    }
}

// Most scripts have only one or two expressions. Scan a few contiguous
// entries directly, then index larger scripts by position so lookups take one hash probe.
struct ScriptCache<T> {
    entries: Vec<(Arc<str>, T)>,
    index: HashMap<Arc<str>, usize>,
}

impl<T> Default for ScriptCache<T> {
    fn default() -> Self {
        Self {
            entries: Vec::new(),
            index: HashMap::new(),
        }
    }
}

impl<T> ScriptCache<T> {
    fn get_or_prepare(
        &mut self,
        text: &str,
        prepare: impl FnOnce(&Arc<str>) -> Result<T>,
    ) -> Result<&T> {
        const DIRECT_LIMIT: usize = 4;
        let found = if self.index.is_empty() {
            self.entries
                .iter()
                .position(|(key, _)| key.as_ref() == text)
        } else {
            self.index.get(text).copied()
        };
        if let Some(i) = found {
            return Ok(&self.entries[i].1);
        }

        let key = Arc::from(text);
        let value = prepare(&key)?;
        let i = self.entries.len();
        if i == DIRECT_LIMIT {
            self.index.extend(
                self.entries
                    .iter()
                    .enumerate()
                    .map(|(i, (key, _))| (Arc::clone(key), i)),
            );
        }
        if i >= DIRECT_LIMIT {
            self.index.insert(Arc::clone(&key), i);
        }
        self.entries.push((key, value));
        Ok(&self.entries[i].1)
    }
}

struct TextCache<T>(Mutex<ScriptCache<T>>);

impl<T> Default for TextCache<T> {
    fn default() -> Self {
        Self(Mutex::default())
    }
}

impl<T> TextCache<T> {
    fn with_cached<R>(
        &self,
        text: &str,
        prepare: impl FnOnce() -> Result<T>,
        use_value: impl FnOnce(&T) -> R,
    ) -> Result<R> {
        let mut cache = self
            .0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        cache.get_or_prepare(text, |_| prepare()).map(use_value)
    }
}

/// Regex compilation and substitution shared by both processors.
pub struct SubstitutionEngine {
    regex_flavor: RegexFlavor,
    sed: sed_regex::Engine,
    modern_regexes: [TextCache<Arc<Regex>>; 2],
    replacements: TextCache<String>,
    #[cfg(all(target_os = "linux", target_env = "gnu"))]
    translation_locale: std::cell::OnceCell<locale_regex::Locale>,
}

impl SubstitutionEngine {
    pub fn new(regex_flavor: RegexFlavor) -> Self {
        Self {
            regex_flavor,
            sed: sed_regex::Engine::default(),
            modern_regexes: Default::default(),
            replacements: TextCache::default(),
            #[cfg(all(target_os = "linux", target_env = "gnu"))]
            translation_locale: std::cell::OnceCell::new(),
        }
    }

    pub(super) fn set_previous_regex(&mut self, previous: PreviousRegex) {
        self.sed = sed_regex::Engine::with_previous(previous);
    }

    pub(super) fn byte_mode(&self) -> bool {
        self.regex_flavor != RegexFlavor::PCRE
    }
    fn extended(&self) -> bool {
        self.regex_flavor == RegexFlavor::ERE
    }
    pub(super) fn reset_search(&self) {
        self.sed.reset();
    }
    pub(super) fn check_search(&self) -> Result<()> {
        self.sed.check()
    }

    fn compile_modern_pattern(&self, pattern: &str, insensitive: bool) -> Result<Arc<Regex>> {
        self.modern_regexes[usize::from(insensitive)].with_cached(
            pattern,
            || compile_regex_with_context(pattern, self.regex_flavor, insensitive).map(Arc::new),
            Arc::clone,
        )
    }

    fn validate_modern_pattern(
        &self,
        pattern: &str,
        insensitive: bool,
        multiline: bool,
    ) -> Result<()> {
        if pattern.is_empty() {
            ensure!(
                !insensitive && !multiline,
                "cannot specify modifiers on empty regexp"
            );
        } else {
            self.compile_modern_pattern(pattern, insensitive)?;
        }
        Ok(())
    }

    fn select_modern_pattern(
        &self,
        pattern: &str,
        insensitive: bool,
        multiline: bool,
    ) -> Result<Arc<Regex>> {
        if pattern.is_empty() {
            self.validate_modern_pattern(pattern, insensitive, multiline)?;
            return self.sed.previous_modern_pattern();
        }
        let regex = self.compile_modern_pattern(pattern, insensitive)?;
        self.sed.remember_modern_pattern(&regex);
        Ok(regex)
    }

    /// Test a regex address against the current pattern space.
    pub(super) fn matches_pattern(&self, pattern: AddressPattern<'_>, line: &str) -> Result<bool> {
        if self.byte_mode() {
            return self.sed.matches(pattern, line, self.extended());
        }
        let regex = self.select_modern_pattern(
            pattern.source,
            pattern.case_insensitive,
            pattern.multiline,
        )?;
        Ok(regex.is_match(line))
    }

    pub(super) fn matches_address(&self, address: &Address, context: &AddressContext<'_>) -> bool {
        matches_address_with(address, context, &|pattern, line| {
            self.matches_pattern(pattern, line).unwrap_or_else(|error| {
                self.sed.record_error(error);
                false
            })
        })
    }

    /// Validate address and substitution patterns before processing any file lines.
    pub fn validate_patterns(&self, commands: &[Command]) -> Result<()> {
        for command in commands {
            validate_command_address_patterns(self, command)?;
            match command {
                Command::Substitution {
                    pattern,
                    flags,
                    replacement,
                    ..
                } if self.byte_mode() => {
                    if let Err(error) = self.sed.validate(
                        pattern,
                        self.extended(),
                        flags.case_insensitive,
                        flags.multiline,
                        Some(replacement),
                    ) {
                        #[cfg(all(target_os = "linux", target_env = "gnu"))]
                        if error.is::<locale_regex::CompileMemoryExhausted>() {
                            return Err(error);
                        }
                        // The generic Rust parser can mistake a literal BRE
                        // '[' for an unclosed nested class and hide the BRE error.
                        let bre_class_error = self.regex_flavor == RegexFlavor::BRE
                            && matches!(
                                error.to_string().as_str(),
                                "Invalid range end"
                                    | "Invalid character class name"
                                    | "Invalid collation character"
                                    | "Locale-dependent BRE bracket element is unsupported by the Rust regex backend"
                            );
                        if !(pattern.is_empty() || bre_class_error)
                            && let Err(diagnostic) = compile_regex_with_context(
                                pattern,
                                self.regex_flavor,
                                flags.case_insensitive,
                            )
                        {
                            return Err(diagnostic);
                        }
                        anyhow::bail!(
                            "Regex Error in {:?} pattern {pattern:?}: {error}",
                            self.regex_flavor
                        );
                    }
                }
                Command::Substitution { pattern, flags, .. } => {
                    self.validate_modern_pattern(pattern, flags.case_insensitive, flags.multiline)?;
                }
                Command::Append { text, .. }
                | Command::Change { text, .. }
                | Command::Insert { text, .. } => {
                    text.as_str()
                        .context("Command text contains non-UTF-8 bytes; use -B or -E")?;
                }
                Command::Group { commands, .. } => self.validate_patterns(commands)?,
                _ => {}
            }
        }
        Ok(())
    }

    /// Apply substitution to a single line
    #[allow(dead_code, reason = "public library API also compiled into the CLI")]
    pub fn apply(
        &self,
        line: &str,
        pattern: &str,
        replacement: &str,
        flags: &SubstitutionFlags,
    ) -> Result<String> {
        if self.byte_mode() {
            let stored = sed_regex::store(line.as_bytes());
            let result = self.apply_with_origins(
                &stored,
                pattern,
                replacement,
                flags,
                &mut Origins::default(),
            )?;
            return Ok(String::from_utf8(sed_regex::bytes(
                result.as_deref().unwrap_or(&stored),
            ))?);
        }
        self.apply_with_origins(line, pattern, replacement, flags, &mut Origins::default())
            .map(|text| text.unwrap_or_else(|| line.to_owned()))
    }

    pub(super) fn apply_with_origins(
        &self,
        line: &str,
        pattern: &str,
        replacement: &str,
        flags: &SubstitutionFlags,
        origins: &mut Origins,
    ) -> Result<Option<String>> {
        if self.byte_mode() {
            return self.sed.substitute(
                line,
                pattern,
                replacement,
                flags,
                self.extended(),
                origins,
            );
        }
        let regex = self.select_modern_pattern(pattern, flags.case_insensitive, flags.multiline)?;
        let mut apply = |prepared: &str| {
            if prepared.contains('$') {
                replace_matches(
                    line,
                    flags,
                    origins,
                    regex.captures_iter(line).map(|captures| {
                        (
                            captures
                                .get(0)
                                .expect("a capture set includes the whole match"),
                            captures,
                        )
                    }),
                    |captures, output| captures.expand(prepared, output),
                )
            } else {
                replace_matches(
                    line,
                    flags,
                    origins,
                    regex.find_iter(line).map(|matched| (matched, ())),
                    |(), output| output.push_str(prepared),
                )
            }
        };
        // Plain text needs neither escape decoding nor a cache lookup.
        if !replacement.contains(['\\', '$']) {
            return Ok(apply(replacement));
        }
        self.replacements.with_cached(
            replacement,
            || Ok(prepare_replacement(replacement)),
            |prepared| apply(prepared),
        )
    }

    pub(super) fn transliterate(
        &self,
        text: &mut String,
        table: &crate::transliteration::TranslationTable,
        origins: &mut Origins,
    ) -> Result<()> {
        if table.is_empty() {
            return Ok(());
        }
        // Each mapped byte stays ASCII, so all source offsets stay valid.
        if let Some(map) = table.ascii_map()
            && text.is_ascii()
        {
            let mut bytes = std::mem::take(text).into_bytes();
            for byte in &mut bytes {
                *byte = map[*byte as usize];
            }
            *text = String::from_utf8(bytes).expect("ASCII mapping preserves UTF-8");
            return Ok(());
        }
        let stored;
        let input = if self.byte_mode() {
            stored = sed_regex::bytes(text);
            stored.as_slice()
        } else {
            text.as_bytes()
        };
        let mut edits = Vec::new();
        let mut output = Vec::with_capacity(input.len());
        let mut offset = 0;
        let mut translate = || {
            for character in table.characters(input) {
                let replacement = table.translate(character);
                let old_len = if self.byte_mode() {
                    sed_regex::stored_len(character)
                } else {
                    character.len()
                };
                let new_len = if self.byte_mode() {
                    sed_regex::stored_len(replacement)
                } else {
                    replacement.len()
                };
                if old_len != new_len && origins.needs_edit(offset, offset + old_len) {
                    edits.push((offset..offset + old_len, new_len));
                }
                output.extend_from_slice(replacement);
                offset += old_len;
            }
        };
        #[cfg(all(target_os = "linux", target_env = "gnu"))]
        if table.is_multibyte() {
            let locale = match self.translation_locale.get() {
                Some(locale) => locale,
                None => {
                    let locale = locale_regex::Locale::from_environment()?;
                    self.translation_locale.get_or_init(|| locale)
                }
            };
            locale.with_active(translate)?;
        } else {
            translate();
        }
        #[cfg(not(all(target_os = "linux", target_env = "gnu")))]
        translate();
        *text = if self.byte_mode() {
            sed_regex::store(&output)
        } else {
            String::from_utf8(output).context("'y' produced non-UTF-8 output (use -B or -E)")?
        };
        origins.substitute(&edits);
        Ok(())
    }

    /// Process escape sequences in replacement string
    /// Supports: \n, \t, \r, \\, \xHH, \uHHHH
    #[allow(dead_code, reason = "public library API also compiled into the CLI")]
    pub fn process_replacement_escapes(&self, replacement: &str) -> String {
        decode_replacement_escapes(replacement, false)
    }
}

fn replace_matches<'a, T>(
    line: &'a str,
    flags: &SubstitutionFlags,
    origins: &mut Origins,
    matches: impl Iterator<Item = (regex::Match<'a>, T)>,
    expand: impl Fn(T, &mut String),
) -> Option<String> {
    let mut matches = matches
        .skip(flags.nth.unwrap_or(1).saturating_sub(1))
        .peekable();
    matches.peek()?;
    let mut result = String::with_capacity(line.len());
    let mut last_end = 0;
    let mut edits = Vec::new();
    for (matched, data) in matches {
        result.push_str(&line[last_end..matched.start()]);
        let start = result.len();
        expand(data, &mut result);
        if origins.needs_edit(matched.start(), matched.end())
            && matched.as_str() != &result[start..]
        {
            edits.push((matched.range(), result.len() - start));
        }
        last_end = matched.end();
        if !flags.global && flags.nth != Some(0) {
            break;
        }
    }
    result.push_str(&line[last_end..]);
    origins.substitute(&edits);
    Some(result)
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
