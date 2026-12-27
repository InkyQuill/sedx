use super::common::{
    PreparedScript, PreviousRegex, display_changes, display_text, list_pattern, sed_regex,
};
use crate::batch_resources::ScratchBudget;
use crate::command::{Address, Command, SubstitutionFlags};
use crate::file_processor::common::{
    AddressContext, ChangeType, FileDiff, FileEffects, FileReport, LineChange, Origins,
    PatternEdit, RangeMatch, RangeState, Record, SelectedPrefix, SubstitutionEngine,
    contains_input_read, diff_line_changes, flatten_commands, original_line_text, output_line_text,
    source_line_content, write_record,
};
use crate::path_policy::{self, ScriptOutputContext};
use crate::terminal_text::{visible, visible_path};
use anyhow::{Context, Result};
use std::collections::{HashMap, HashSet, hash_map::Entry};
use std::fs::File;
use std::io::{BufRead, BufReader, Read, Seek, Write};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

mod staged_outputs;
use staged_outputs::StagedOutputs;

#[cfg(unix)]
mod side_writer;
#[cfg(unix)]
use side_writer::SideWriter;
#[cfg(not(unix))]
use std::io::BufWriter as SideWriter;

/// Iterator for input lines with lookahead support
/// Required for n and N commands that need to read ahead
#[derive(Clone)]
pub struct LineIterator {
    lines: InputLines,
    current: usize,
}

#[derive(Clone)]
enum InputLines {
    Owned(Vec<String>),
    Source {
        text: Arc<String>,
        offsets: Vec<usize>,
    },
}

impl LineIterator {
    pub fn new(lines: Vec<String>) -> Self {
        Self {
            lines: InputLines::Owned(lines),
            current: 0,
        }
    }

    fn from_source(text: &Arc<String>) -> Self {
        let offsets = std::iter::once(0)
            .chain(text.split_inclusive('\n').scan(0, |end, line| {
                *end += line.len();
                Some(*end)
            }))
            .collect();
        Self {
            lines: InputLines::Source {
                text: Arc::clone(text),
                offsets,
            },
            current: 0,
        }
    }

    fn record(&self, index: usize) -> Record<&str> {
        match &self.lines {
            InputLines::Owned(lines) => Record {
                text: &lines[index],
                terminated: true,
            },
            InputLines::Source { text, offsets } => {
                Record::from_source(&text[offsets[index]..offsets[index + 1]])
            }
        }
    }

    /// Get current line for cycle (advances iterator)
    pub fn current_line(&mut self) -> Option<String> {
        self.read_next()
    }

    /// Read next line for n/N commands
    pub fn read_next(&mut self) -> Option<String> {
        if self.current == self.total_lines() {
            return None;
        }
        let line = self.record(self.current).text.to_owned();
        self.current += 1;
        Some(line)
    }

    fn terminated(&self) -> bool {
        self.record(self.current - 1).terminated
    }

    pub fn total_lines(&self) -> usize {
        match &self.lines {
            InputLines::Owned(lines) => lines.len(),
            InputLines::Source { offsets, .. } => offsets.len() - 1,
        }
    }
}

/// Result of applying a command within a cycle
/// Matches GNU sed's control flow from execute.c
#[derive(Debug, Clone, PartialEq)]
pub enum CycleResult {
    /// Continue to next command in the cycle
    Continue,

    /// Delete pattern space and end cycle (d command)
    /// Pattern space is NOT printed
    DeleteLine,

    /// Restart command cycle from first command (D command)
    /// Pattern space has been modified (first line removed)
    RestartCycle,

    /// Branch to specific command (Phase 5: b/t/T commands)
    /// Contains the target program counter (command index)
    Branch(usize),

    /// Stop the input loop, with a process status only for q or Q.
    Quit(Option<u8>),
}

/// State for a single sed cycle
pub struct CycleState {
    /// Current pattern space (can be multi-line with '\n' separators)
    pub pattern_space: String,

    /// Hold space (persistent across cycles)
    pub hold_space: String,

    pattern_terminated: bool,
    hold_terminated: bool,
    pattern_origins: Origins,
    hold_origins: Origins,
    output_sources: HashMap<usize, super::common::Sources>,

    /// Current line number (1-indexed)
    pub line_num: usize,

    /// Pattern space marked for deletion (d command)
    pub deleted: bool,

    /// Ordered prints, inserted text, and automatic output
    pub output_lines: Vec<String>,

    /// Legacy reporting buffer retained for callers of the public CycleState API.
    #[allow(
        dead_code,
        reason = "retained for callers of the public CycleState API"
    )]
    pub side_effects: Vec<String>,

    /// Legacy insertion buffer retained for callers of the public CycleState API.
    #[allow(
        dead_code,
        reason = "retained for callers of the public CycleState API"
    )]
    pub inserted_before: Vec<String>,

    /// Items to emit after the pattern space (a, r, R).
    appended_after: Vec<Append>,

    /// Current filename (for F command)
    pub current_filename: String,

    /// Input line iterator for n/N commands
    pub line_iter: LineIterator,

    /// Legacy endpoint-keyed state. Command execution tracks ranges by position.
    #[allow(
        dead_code,
        reason = "retained for callers of the public CycleState API"
    )]
    pub line_range_states: HashMap<(usize, usize), (bool, bool)>,

    /// Substitution flag for t/T commands
    pub substitution_made: bool,
}

impl CycleState {
    pub fn new(hold_space: String, lines: Vec<String>, filename: String) -> Self {
        Self {
            pattern_space: String::new(),
            hold_space,
            pattern_terminated: true,
            hold_terminated: true,
            pattern_origins: Origins::default(),
            hold_origins: Origins::default(),
            output_sources: HashMap::new(),
            line_num: 0,
            deleted: false,
            output_lines: Vec::new(),
            side_effects: Vec::new(),
            inserted_before: Vec::new(),
            appended_after: Vec::new(),
            current_filename: filename,
            line_iter: LineIterator::new(lines),
            line_range_states: HashMap::new(),
            substitution_made: false,
        }
    }
    fn emit_pattern(&mut self, first_only: bool) {
        let record = Record {
            text: self.pattern_space.as_str(),
            terminated: self.pattern_terminated,
        };
        let record = if first_only { record.first() } else { record };
        self.output_sources.insert(
            self.output_lines.len(),
            self.pattern_origins.sources(record.text),
        );
        self.output_lines.push(record.text.to_owned());
    }
}

#[derive(Clone, Copy)]
enum CycleOutput {
    Default(bool, usize, usize),
    Insert,
    RawInsert,
    Change,
    Print(bool),
    List,
    LineNumber,
    Filename,
}

impl CycleOutput {
    fn is_metadata(self) -> bool {
        matches!(self, Self::List | Self::Filename | Self::LineNumber)
    }
}

#[derive(Default)]
struct CommandRanges {
    pattern_start: usize,
    output_start: usize,
    discards_pattern: bool,
    flush_on_quit: bool,
    effects: FileEffects,
    completed_patterns: Vec<(usize, usize, usize)>,
}

// A successful n can finish more than one pattern within a single cycle.
fn record_selected_patterns(
    edits: &mut Vec<PatternEdit>,
    ranges: &CommandRanges,
    input: std::ops::Range<usize>,
    mut output: usize,
    lines: &[String],
    kinds: &[CycleOutput],
    sources: &HashMap<usize, super::common::Sources>,
) -> bool {
    let mut input_start = input.start;
    let mut event_start = 0;
    let completed = ranges.completed_patterns.iter().copied();
    let discarded_with_selection = ranges.discards_pattern
        && kinds[ranges.output_start..]
            .iter()
            .any(|kind| matches!(kind, CycleOutput::Print(..)));
    let last = (!ranges.discards_pattern || discarded_with_selection).then_some((
        input.end,
        lines.len(),
        lines.len(),
    ));
    for (input_end, event_end, next_event) in completed.chain(last) {
        let output_start = output;
        let mut prefixes = Vec::new();
        let mut replacement = None;
        for (index, (line, kind)) in lines[event_start..event_end]
            .iter()
            .zip(&kinds[event_start..event_end])
            .enumerate()
        {
            if kind.is_metadata() {
                continue;
            }
            let count = output_line_count(line, *kind);
            if let CycleOutput::Print(_) = *kind {
                prefixes.push(SelectedPrefix {
                    output_start: output,
                    sources: sources
                        .get(&(event_start + index))
                        .cloned()
                        .unwrap_or_default(),
                });
            } else if let CycleOutput::Change = *kind {
                replacement = Some(output);
            }
            output += count;
        }
        edits.push(PatternEdit {
            input: input_start..input_end,
            output: output_start..output,
            replacement,
            selection: Some(prefixes),
        });
        // A successful n finishes the pattern before releasing its queue.
        let append_start = output;
        output += lines[event_end..next_event]
            .iter()
            .zip(&kinds[event_end..next_event])
            .map(|(line, kind)| output_line_count(line, *kind))
            .sum::<usize>();
        if output != append_start {
            edits.push(PatternEdit::insertion(input_end, append_start..output));
        }
        event_start = next_event;
        input_start = input_end;
    }
    discarded_with_selection
}

// The split slices point into text, including when a gap ends at EOF.
fn gap_text<'a>(text: &'a str, lines: &[&str], start: usize, end: usize) -> &'a str {
    let offset = |index: usize| {
        lines.get(index).map_or(text.len(), |line| {
            line.as_ptr().addr() - text.as_ptr().addr()
        })
    };
    &text[offset(start)..offset(end)]
}

fn diff_around_pattern_edits(
    content: &str,
    rewritten: &str,
    edits: &[PatternEdit],
    quiet: bool,
) -> Vec<LineChange> {
    let original: Vec<_> = content.split_inclusive('\n').collect();
    let output: Vec<_> = rewritten.split_inclusive('\n').collect();
    let mut changes = Vec::new();
    let mut input_end = 0;
    let mut output_end = 0;

    // Compare the remaining suffix in the same way as gaps between edits.
    let end = PatternEdit {
        input: original.len()..original.len(),
        output: output.len()..output.len(),
        replacement: None,
        selection: None,
    };
    for edit in edits.iter().chain(std::iter::once(&end)) {
        let old_text = gap_text(content, &original, input_end, edit.input.start);
        // An empty unterminated emission occupies a line only if another
        // emission follows it and writes the deferred LF.
        let output_start = edit.output.start.min(output.len());
        let next_output = edit.output.end.min(output.len());
        let new_text = gap_text(rewritten, &output, output_end, output_start);
        changes.extend(diff_line_changes(old_text, new_text, true).into_iter().map(
            |mut change| {
                change.line_number += if change.change_type == ChangeType::Deleted {
                    input_end
                } else {
                    output_end
                };
                change
            },
        ));
        let old = &original[edit.input.clone()];
        let new = &output[output_start..next_output];
        if let ([previous], [current]) = (old, new)
            && edit.replacement == Some(output_start)
            && old != new
        {
            changes.push(LineChange {
                line_number: output_start + 1,
                change_type: ChangeType::Modified,
                content: source_line_content(current).to_owned(),
                old_content: Some(source_line_content(previous).to_owned()),
            });
        } else if edit.selection.is_some() && (quiet || old != new) {
            changes.extend(edit.selected_changes(
                old,
                new,
                true,
                |line| original_line_text(line.as_bytes()),
                |line| output_line_text(line.as_bytes()),
            ));
        } else if old == new && (edit.replacement.is_some() || edit.selection.is_some()) {
            changes.extend(new.iter().enumerate().map(|(index, line)| LineChange {
                line_number: output_start + index + 1,
                change_type: ChangeType::Unchanged,
                content: source_line_content(line).to_owned(),
                old_content: None,
            }));
        } else {
            changes.extend(edit.changes(
                old.iter().map(|line| source_line_content(line).to_owned()),
                new.iter().map(|line| source_line_content(line).to_owned()),
            ));
        }
        input_end = edit.input.end;
        output_end = next_output;
    }
    changes
}

pub struct FileProcessor {
    input_display_name: Option<String>,
    input_binding: Option<path_policy::OperandBinding>,
    script: PreparedScript,
    printed_lines: Vec<String>,
    listing_wraps: Vec<usize>,
    escape_preview_prints: bool,
    hold_space: String,
    hold_terminated: bool,
    // Cycle-based architecture
    no_default_output: bool, // -n flag: suppress automatic output
    // Phase 5: Flow control support
    // Phase 5: File I/O support
    dry_run: bool,
    input_limit: Option<u64>,
    write_outputs: WriteOutputs,
    // Substitution engine for centralized escape processing
    sub_engine: SubstitutionEngine,
}

fn pattern_changed(state: &CycleState, start: usize) -> bool {
    state.pattern_terminated != state.line_iter.terminated()
        || state
            .pattern_space
            .split('\n')
            .ne((start..state.line_num).map(|index| state.line_iter.record(index).text))
}

fn render_records(records: Vec<Emission>) -> Result<String> {
    let mut bytes = Vec::new();
    let mut pending_lf = false;
    for record in records {
        match record {
            Emission::Line(record) => write_record(
                &mut bytes,
                &mut pending_lf,
                Record {
                    text: record.text.as_bytes(),
                    terminated: record.terminated,
                },
            )?,
            Emission::Raw(text) => {
                if std::mem::take(&mut pending_lf) {
                    bytes.push(b'\n');
                }
                bytes.extend_from_slice(text.as_bytes());
            }
        }
    }
    Ok(String::from_utf8(bytes)?)
}

#[derive(Clone, Default)]
pub(crate) struct WriteOutputs {
    parents: Option<Arc<path_policy::ScriptParents>>,
    outputs: Arc<Mutex<HashMap<String, WriteOutput>>>,
    read_sources: Arc<Mutex<HashMap<String, Option<File>>>>,
    inputs: Arc<HashSet<path_policy::FileIdentity>>,
    input_locations: Arc<HashSet<PathBuf>>,
    staged: Option<Arc<Mutex<StagedOutputs>>>,
}

impl WriteOutputs {
    pub(crate) fn set_script_parents(&mut self, parents: path_policy::ScriptParents) {
        self.parents = Some(Arc::new(parents));
    }

    pub(super) fn bind_script_if_needed(&mut self, commands: &[Command]) -> Result<()> {
        if self.parents.is_none() {
            self.set_script_parents(path_policy::validate_script(commands)?);
        }
        Ok(())
    }

    fn script_parents(&self) -> &path_policy::ScriptParents {
        self.parents
            .as_deref()
            .expect("script parents verified before processing")
    }

    #[allow(dead_code, reason = "used by CLI after preview")]
    pub(crate) fn verify_script_parents(&self, commands: &[Command]) -> Result<()> {
        self.script_parents().verify(commands)
    }

    #[allow(dead_code, reason = "used by the CLI build of this module")]
    pub(crate) fn for_files<'a>(
        commands: &[Command],
        paths: &'a [PathBuf],
        later_operands: impl Iterator<Item = PathBuf>,
        has_quit: bool,
    ) -> Result<Self, (&'a Path, anyhow::Error)> {
        let mut outputs = Self::default();
        if super::common::contains_external_write(commands) {
            let mut inputs = HashSet::new();
            let mut input_locations = HashSet::new();
            for path in paths {
                let with_path = |error| (path.as_path(), error);
                if let Some(location) = path_policy::file_location(path).map_err(with_path)? {
                    input_locations.insert(location);
                }
                let identity = if has_quit {
                    path_policy::inspect_operand_identity(path).map_err(with_path)?
                } else if path_policy::validate_operand(path)
                    .map_err(with_path)?
                    .is_some()
                {
                    let input = path_policy::open_input(path).map_err(with_path)?;
                    Some(path_policy::FileIdentity::of(&input).map_err(with_path)?)
                } else {
                    None
                };
                inputs.extend(identity);
            }
            // An earlier invalid operand can stop the batch, but must not
            // remove later inputs from auxiliary-output protection.
            for operand in later_operands {
                match path_policy::resolve_operand(&operand, false) {
                    Ok(Some((path, binding, _))) => {
                        input_locations.insert(path);
                        inputs.insert(binding.file);
                    }
                    Ok(None) => {
                        if let Ok(Some(location)) = path_policy::file_location(&operand) {
                            input_locations.insert(location);
                        }
                    }
                    Err(_) => {} // This operand also failed the input path policy.
                }
            }
            outputs.inputs = Arc::new(inputs);
            outputs.input_locations = Arc::new(input_locations);
        }
        Ok(outputs)
    }

    #[allow(dead_code, reason = "used by the CLI build of this module")]
    pub(crate) fn defer(&mut self, budget: ScratchBudget) {
        self.staged = Some(Arc::new(Mutex::new(StagedOutputs::new(budget))));
    }

    #[allow(dead_code, reason = "used by the CLI build of this module")]
    pub(crate) fn has_staged_outputs(&self) -> bool {
        self.staged
            .as_ref()
            .is_some_and(|staged| !staged.lock().expect("staged outputs lock").is_empty())
    }

    #[allow(dead_code, reason = "used by the CLI build of this module")]
    pub(crate) fn verify_staged(&self) -> Result<()> {
        if let Some(staged) = &self.staged {
            staged.lock().expect("staged outputs lock").verify()?;
        }
        Ok(())
    }

    #[allow(dead_code, reason = "used by the CLI build of this module")]
    pub(crate) fn publish(&mut self) -> Result<()> {
        if let Some(staged) = &self.staged {
            staged.lock().expect("staged outputs lock").publish()?;
        }
        self.outputs = Arc::default();
        self.staged = None;
        Ok(())
    }

    #[allow(dead_code, reason = "used by the CLI build of this module")]
    pub(crate) fn staged_output_paths(&self) -> Option<String> {
        let staged = self.staged.as_ref()?.lock().expect("staged outputs lock");
        (!staged.is_empty()).then(|| {
            staged
                .names()
                .map(visible_path)
                .collect::<Vec<_>>()
                .join(", ")
        })
    }

    #[allow(dead_code, reason = "used by the CLI build of this module")]
    pub(crate) fn finish(&mut self) -> Result<()> {
        self.flush()?;
        if let Some(staged) = &self.staged {
            staged.lock().expect("staged outputs lock").finish();
        }
        // Staged writers keep the scratch inodes open until publication.
        if self.staged.is_none() {
            self.outputs = Arc::default();
        }
        self.read_sources = Arc::default();
        Ok(())
    }

    /// Returns true for an output that aliases an input and must stay untouched.
    pub(super) fn prepare(
        &self,
        filename: &str,
        current_input: Option<path_policy::FileIdentity>,
    ) -> Result<bool> {
        let path = Path::new(filename);
        let output_context = || ScriptOutputContext::new("prepare", path);
        if !self.input_locations.is_empty()
            && path_policy::file_location(path)
                .with_context(output_context)?
                .is_some_and(|location| self.input_locations.contains(&location))
        {
            return Ok(true);
        }
        let is_input =
            |identity| current_input == Some(identity) || self.inputs.contains(&identity);
        let mut outputs = self.outputs.lock().expect("script outputs lock");
        let open_order = outputs.len();
        match outputs.entry(filename.to_owned()) {
            Entry::Occupied(entry) => {
                return Ok(entry.get().identity.is_some_and(is_input));
            }
            Entry::Vacant(entry) => {
                let deferred = self.staged.as_ref();
                let directory = self
                    .script_parents()
                    .directory(filename)
                    .with_context(output_context)?;
                let file = if deferred.is_some() {
                    path_policy::open_existing_output_in(&directory, path)
                        .with_context(output_context)?
                } else {
                    Some(
                        path_policy::open_untruncated_output_in(&directory, path)
                            .with_context(output_context)?,
                    )
                };
                let identity = file
                    .as_ref()
                    .map(path_policy::FileIdentity::of)
                    .transpose()
                    .with_context(output_context)?;
                if identity.is_some_and(is_input) {
                    return Ok(true);
                }
                let (file, staged_position) = if let Some(staged) = deferred {
                    let (file, index) = staged
                        .lock()
                        .expect("staged outputs lock")
                        .open(path, &directory, file.as_ref().zip(identity))
                        .with_context(output_context)?;
                    (file, Some((index, 0)))
                } else {
                    let file = file.expect("opened script output");
                    path_policy::truncate_output(&file, path).with_context(output_context)?;
                    (file, None)
                };
                entry.insert(WriteOutput {
                    identity,
                    open_order,
                    staged_position,
                    #[cfg(unix)]
                    writer: SideWriter::new(file).with_context(output_context)?,
                    #[cfg(not(unix))]
                    writer: SideWriter::with_capacity(4096, file),
                    pending_lf: false,
                });
            }
        }
        Ok(false)
    }

    pub(super) fn write(
        &self,
        filename: &str,
        record: Record<&str>,
        byte_mode: bool,
    ) -> Result<()> {
        let bytes;
        let text = if byte_mode {
            bytes = sed_regex::bytes(record.text);
            &bytes
        } else {
            record.text.as_bytes()
        };
        let mut outputs = self.outputs.lock().expect("script outputs lock");
        let output = outputs.get_mut(filename).expect("prepared script output");
        if let Some((index, position)) = &mut output.staged_position {
            *position +=
                text.len() as u64 + u64::from(output.pending_lf) + u64::from(record.terminated);
            self.staged
                .as_ref()
                .expect("staged output")
                .lock()
                .expect("staged outputs lock")
                .reserve_through(*index, *position)?;
        }
        write_record(
            &mut output.writer,
            &mut output.pending_lf,
            Record {
                text,
                terminated: record.terminated,
            },
        )
        .with_context(|| ScriptOutputContext::new("write to", Path::new(filename)))
    }

    fn staged_reader(&self, path: &Path) -> Result<Option<File>> {
        match &self.staged {
            Some(staged) => staged.lock().expect("staged outputs lock").reader(path),
            None => Ok(None),
        }
    }

    pub(crate) fn flush(&self) -> Result<()> {
        let mut outputs = self.outputs.lock().expect("script outputs lock");
        // GNU sed closes the latest opened output first. Aliases can share an inode.
        let mut ordered: Vec<_> = outputs.iter_mut().collect();
        ordered.sort_unstable_by_key(|(_, output)| std::cmp::Reverse(output.open_order));
        for (name, output) in ordered {
            output
                .writer
                .flush()
                .with_context(|| ScriptOutputContext::new("finish", Path::new(name)))?;
        }
        Ok(())
    }
}

struct WriteOutput {
    identity: Option<path_policy::FileIdentity>,
    open_order: usize,
    staged_position: Option<(usize, u64)>,
    #[cfg(unix)]
    writer: SideWriter,
    #[cfg(not(unix))]
    writer: SideWriter<File>,
    pending_lf: bool,
}

enum Emission {
    Line(Record<String>),
    Raw(String),
}

impl Emission {
    fn is_empty_raw(&self) -> bool {
        matches!(self, Self::Raw(text) if text.is_empty())
    }

    fn line_count(&self) -> usize {
        match self {
            Self::Line(record) => output_line_count(&record.text, CycleOutput::Insert),
            Self::Raw(text) => output_line_count(text, CycleOutput::RawInsert),
        }
    }

    fn text(self) -> String {
        match self {
            Self::Line(record) => record.text,
            Self::Raw(text) => text,
        }
    }
}

fn align_joined_output(edits: &mut Vec<PatternEdit>, output: &[Emission], input_len: usize) {
    let mut partial_rows = Vec::new();
    let mut logical_end = 0;
    for emission in output {
        let count = emission.line_count();
        logical_end += count;
        if matches!(emission, Emission::Raw(text) if count != 0 && !text.ends_with('\n')) {
            partial_rows.push(logical_end - 1);
        }
    }
    if partial_rows.is_empty() {
        return;
    }

    // A raw fragment shares the next emission's first row and its origin.
    // Collapse its logical slot even when intervening cycles emit nothing.
    let physical = |index| index - partial_rows.partition_point(|&row| row < index);
    for edit in edits.iter_mut() {
        edit.output = physical(edit.output.start)..physical(edit.output.end);
        edit.replacement = edit.replacement.map(physical);
        for prefix in edit.selection.iter_mut().flatten() {
            prefix.output_start = physical(prefix.output_start);
        }
    }
    if partial_rows.last() == Some(&(logical_end - 1)) {
        // At EOF the remaining fragment is an added row, after any deletions.
        let end = physical(logical_end);
        edits.push(PatternEdit::insertion(input_len, end..end + 1));
    }
}

enum Append {
    Text(String, CycleOutput),
    File(String),
}

fn output_line_count(text: &str, kind: CycleOutput) -> usize {
    if matches!(kind, CycleOutput::RawInsert) {
        text.split_inclusive('\n').count()
    } else {
        text.split('\n').count()
    }
}

pub(crate) type RewriteBytes = (Vec<u8>, Vec<u8>, path_policy::OperandBinding);

impl FileProcessor {
    pub fn with_regex_flavor(
        commands: Vec<Command>,
        regex_flavor: crate::cli::RegexFlavor,
    ) -> Self {
        Self::with_script(PreparedScript::new(commands, regex_flavor))
    }

    pub(crate) fn with_script(script: PreparedScript) -> Self {
        let sub_engine = SubstitutionEngine::new(script.flavor);
        Self {
            input_display_name: None,
            input_binding: None,
            script,
            printed_lines: Vec::new(),
            listing_wraps: Vec::new(),
            escape_preview_prints: false,
            hold_space: String::new(),
            hold_terminated: true,
            no_default_output: false,
            dry_run: false,
            input_limit: None,
            write_outputs: WriteOutputs::default(),
            sub_engine,
        }
    }

    /// Share regex history with the other inputs in this script execution.
    pub fn set_previous_regex(&mut self, previous: PreviousRegex) {
        self.sub_engine.set_previous_regex(previous);
    }

    #[allow(dead_code, reason = "shares CLI write outputs across file operands")]
    pub(crate) fn set_write_outputs(&mut self, outputs: WriteOutputs) {
        self.write_outputs = outputs;
    }

    fn read_input(&self, mut reader: impl Read) -> Result<String> {
        if let Some(limit) = self.input_limit {
            let mut reader = reader.take(limit.saturating_add(1));
            if !self.sub_engine.byte_mode() {
                let text = std::io::read_to_string(reader)?;
                self.check_input_size(text.len(), limit)?;
                return Ok(text);
            }
            let mut data = Vec::new();
            reader.read_to_end(&mut data)?;
            self.check_input_size(data.len(), limit)?;
            return Ok(sed_regex::store(&data));
        }
        if !self.sub_engine.byte_mode() {
            return Ok(std::io::read_to_string(reader)?);
        }
        let mut data = Vec::new();
        reader.read_to_end(&mut data)?;
        Ok(sed_regex::store(&data))
    }

    fn check_input_size(&self, bytes: usize, limit: u64) -> Result<()> {
        anyhow::ensure!(
            bytes as u64 <= limit,
            "Buffered stdin exceeds the {limit}-byte processing.max_memory_mb limit. Use a streaming-compatible script, omit --no-streaming, or raise the configured limit."
        );
        Ok(())
    }

    fn output_bytes(&self, text: String) -> Vec<u8> {
        if self.sub_engine.byte_mode() {
            sed_regex::bytes(&text)
        } else {
            text.into_bytes()
        }
    }

    #[allow(dead_code, reason = "used by CLI file previews")]
    pub(crate) fn set_escape_preview_prints(&mut self, enabled: bool) {
        self.escape_preview_prints = enabled;
    }

    pub fn set_dry_run(&mut self, dry_run: bool) {
        self.dry_run = dry_run;
    }

    pub fn set_input_limit(&mut self, bytes: u64) {
        self.input_limit = Some(bytes);
    }

    pub fn set_no_default_output(&mut self, no_output: bool) {
        self.no_default_output = no_output;
    }

    #[allow(dead_code, reason = "public library API also compiled into the CLI")]
    pub fn process_file_with_context(&mut self, file_path: &Path) -> Result<FileDiff> {
        let (diff, _) = self.preview_file_rewrite(file_path, None, false)?;
        // Public callers can reuse the processor, including its accumulated prints.
        self.printed_lines.clone_from(&diff.printed_lines);
        self.write_outputs.flush()?;
        Ok(diff)
    }

    /// Process a file and retain generated listing wraps for human-readable formatting.
    #[allow(dead_code, reason = "public library API also compiled into the CLI")]
    pub fn process_file_report(&mut self, file_path: &Path) -> Result<FileReport> {
        let diff = self.process_file_with_context(file_path)?;
        Ok(FileReport {
            diff,
            listing_wraps: self.listing_wraps.clone(),
        })
    }

    #[allow(dead_code, reason = "used by the CLI build of this module")]
    pub(crate) fn set_input_display_name(&mut self, name: &str) {
        self.input_display_name = Some(name.to_owned());
    }

    #[allow(dead_code, reason = "used by CLI file previews")]
    pub(crate) fn set_input_binding(&mut self, binding: Option<path_policy::OperandBinding>) {
        self.input_binding = binding;
    }

    pub(crate) fn preview_file_rewrite(
        &mut self,
        file_path: &Path,
        read_only_output: Option<&mut dyn Write>,
        preview_selection: bool,
    ) -> Result<(FileDiff, Option<RewriteBytes>)> {
        let (input, binding) = path_policy::open_input_snapshot(file_path, self.input_binding)?;
        let content = Arc::new(
            self.read_input(&input)
                .with_context(|| format!("Failed to read file: {}", visible_path(file_path)))?,
        );

        let filename = file_path.to_string_lossy();
        let mut edits = Vec::new();
        let (output, effects) = self.apply_source(
            &content,
            Some((file_path, &input)),
            read_only_output.is_none().then_some(&mut edits),
        )?;
        let mut report = FileDiff {
            file_path: filename.into_owned(),
            changes: Vec::new(),
            all_lines: Vec::new(),
            printed_lines: std::mem::take(&mut self.printed_lines),
            is_streaming: false,
            quit_status: effects.quit_status,
        };
        let new_text = render_records(output)?;
        if let Some(writer) = read_only_output {
            writer.write_all(&self.output_bytes(new_text))?;
            return Ok((report, None));
        }
        let preserve_input =
            effects.preserves_input(self.no_default_output, self.script.commands());
        if preserve_input && !effects.reports_selection(preview_selection) {
            return Ok((report, None));
        }
        let mut diff = if *content != new_text && !edits.is_empty() {
            diff_around_pattern_edits(&content, &new_text, &edits, self.no_default_output)
        } else {
            diff_line_changes(&content, &new_text, true)
        };
        if self.sub_engine.byte_mode() {
            display_changes(&mut diff);
        }
        drop(edits);
        report.all_lines.reserve_exact(diff.len());
        for line in diff {
            let (number, kind) = (line.line_number, line.change_type.clone());
            let text = if kind == ChangeType::Unchanged {
                line.content
            } else {
                let text = line.content.clone();
                report.changes.push(line);
                text
            };
            report.all_lines.push((number, text, kind));
        }

        let rewrite = if !preserve_input && !preview_selection && *content != new_text {
            Some((
                self.output_bytes(Arc::unwrap_or_clone(content)),
                self.output_bytes(new_text),
                binding,
            ))
        } else {
            None
        };
        Ok((report, rewrite))
    }

    #[allow(dead_code, reason = "public library API also compiled into the CLI")]
    pub fn apply_to_file(&mut self, file_path: &Path) -> Result<usize> {
        let (input, binding) = path_policy::open_input_snapshot(file_path, None)?;
        let content = Arc::new(
            self.read_input(&input)
                .with_context(|| format!("Failed to read file: {}", visible_path(file_path)))?,
        );

        let (result, effects) = self.apply_source(&content, Some((file_path, &input)), None)?;
        self.write_outputs.flush()?;
        let record_count = result
            .iter()
            .filter(|record| !record.is_empty_raw())
            .count();
        let new_content = render_records(result)?;
        if !self.dry_run
            && !effects.preserves_input(self.no_default_output, self.script.commands())
            && *content != new_content
        {
            super::streaming::PreparedRewrite::from_snapshot(
                file_path,
                &self.output_bytes(Arc::unwrap_or_clone(content)),
                &self.output_bytes(new_content),
                binding,
                &crate::batch_resources::ScratchBudget::default(),
            )?
            .apply(file_path)?;
        }
        Ok(record_count)
    }

    #[allow(dead_code, reason = "public library API also compiled into the CLI")]
    pub fn apply_cycle_based(&mut self, lines: Vec<String>) -> Result<Vec<String>> {
        let lines = if self.sub_engine.byte_mode() {
            lines
                .iter()
                .map(|line| sed_regex::store(line.as_bytes()))
                .collect()
        } else {
            lines
        };
        let (output, _) = self.apply_cycles(LineIterator::new(lines), None, None, None)?;
        self.write_outputs.flush()?;
        output
            .into_iter()
            .filter(|record| !record.is_empty_raw())
            .map(|record| Ok(String::from_utf8(self.output_bytes(record.text()))?))
            .collect()
    }

    #[allow(dead_code, reason = "public library API also compiled into the CLI")]
    pub fn apply_stdin(&mut self, content: &str) -> Result<String> {
        Ok(String::from_utf8(
            self.apply_stdin_bytes(content.as_bytes())?,
        )?)
    }

    pub fn apply_stdin_bytes(&mut self, input: &[u8]) -> Result<Vec<u8>> {
        self.apply_stdin_with_status(input)
            .map(|(output, _)| output)
    }

    /// Validate the script before consuming stdin, then apply the buffered filter.
    #[allow(dead_code, reason = "public library API also compiled into the CLI")]
    pub fn apply_stdin_reader_with_status(
        &mut self,
        reader: impl Read,
    ) -> Result<(Vec<u8>, Option<u8>)> {
        let mut output = Vec::new();
        let status = self.apply_stdin_reader_with_output(reader, &mut output)?;
        Ok((output, status))
    }

    /// Apply the buffered filter, retaining stdout before a missing-regex error.
    pub fn apply_stdin_reader_with_output(
        &mut self,
        reader: impl Read,
        output: &mut Vec<u8>,
    ) -> Result<Option<u8>> {
        output.clear();
        self.sub_engine.validate_patterns(self.script.commands())?;
        let mut entries = Vec::new();
        flatten_commands(self.script.commands(), &mut entries);
        Self::branch_targets(&entries)?;
        let content = Arc::new(self.read_input(reader)?);
        let mut partial = Vec::new();
        match self.apply_cycles(
            LineIterator::from_source(&content),
            None,
            None,
            Some(&mut partial),
        ) {
            Ok((records, effects)) => {
                let result = render_records(records)?;
                self.write_outputs.flush()?;
                *output = self.output_bytes(result);
                Ok(effects.quit_status)
            }
            Err(error) => {
                if !partial.is_empty() {
                    *output = self.output_bytes(render_records(partial)?);
                }
                Err(error)
            }
        }
    }

    fn branch_targets(entries: &[(&Command, usize)]) -> Result<Vec<usize>> {
        let labels: HashMap<_, _> = entries
            .iter()
            .enumerate()
            .filter_map(|(pc, (cmd, _))| match cmd {
                Command::Label { name } => Some((name.as_str(), pc)),
                _ => None,
            })
            .collect();
        // Resolve every jump before processing, even if its address is never selected.
        entries
            .iter()
            .map(|(cmd, _)| match cmd {
                Command::Branch { label, .. }
                | Command::Test { label, .. }
                | Command::TestFalse { label, .. } => match label {
                    Some(name) => labels
                        .get(name.as_str())
                        .copied()
                        .with_context(|| format!("Undefined label: {name}")),
                    None => Ok(entries.len()),
                },
                _ => Ok(entries.len()),
            })
            .collect()
    }

    /// Apply a script to stdin bytes and return any requested process status.
    pub fn apply_stdin_with_status(&mut self, input: &[u8]) -> Result<(Vec<u8>, Option<u8>)> {
        let content = Arc::new(self.read_input(input)?);
        self.apply_stdin_content(&content)
    }

    fn apply_stdin_content(&mut self, content: &Arc<String>) -> Result<(Vec<u8>, Option<u8>)> {
        let (output, effects) = self.apply_source(content, None, None)?;
        let result = render_records(output)?;
        self.write_outputs.flush()?;
        Ok((self.output_bytes(result), effects.quit_status))
    }

    fn apply_source(
        &mut self,
        content: &Arc<String>,
        input: Option<(&Path, &File)>,
        edits: Option<&mut Vec<PatternEdit>>,
    ) -> Result<(Vec<Emission>, FileEffects)> {
        self.apply_cycles(LineIterator::from_source(content), input, edits, None)
    }

    fn apply_cycles(
        &mut self,
        lines: LineIterator,
        input: Option<(&Path, &File)>,
        mut edits: Option<&mut Vec<PatternEdit>>,
        mut partial_output: Option<&mut Vec<Emission>>,
    ) -> Result<(Vec<Emission>, FileEffects)> {
        self.write_outputs
            .bind_script_if_needed(self.script.commands())?;
        self.sub_engine.reset_search();
        self.sub_engine.validate_patterns(self.script.commands())?;
        let commands = Arc::clone(&self.script.commands);
        let mut entries = Vec::new();
        flatten_commands(&commands, &mut entries);
        let branch_targets = Self::branch_targets(&entries)?;
        let mut input_outputs = HashSet::new();
        let mut readers = HashMap::new();
        {
            let mut read_sources = self
                .write_outputs
                .read_sources
                .lock()
                .expect("script read sources lock");
            let mut current_input = None;
            for (cmd, _) in &entries {
                if let Command::ReadLine { filename, .. } = cmd
                    && let Entry::Vacant(entry) = readers.entry(filename.as_str())
                {
                    let source = match read_sources.entry(filename.clone()) {
                        Entry::Occupied(source) => source.into_mut(),
                        Entry::Vacant(source) => {
                            let path = Path::new(filename);
                            let mut file =
                                self.write_outputs.script_parents().read(filename, true)?;
                            if file.is_none()
                                && self.write_outputs.staged.is_some()
                                && matches!(path_policy::validate_operand(path), Ok(None))
                            {
                                file = self.write_outputs.staged_reader(path)?;
                            }
                            source.insert(file)
                        }
                    };
                    let reader = if let Some(file) = source {
                        // File operands have separate cycles, so R starts over.
                        file.rewind()?;
                        Some(BufReader::new(file.try_clone()?))
                    } else {
                        None
                    };
                    entry.insert(reader);
                }
                if self.dry_run {
                    continue;
                }
                if let Some(filename) = cmd.output_filename() {
                    if current_input.is_none()
                        && let Some((_, file)) = input
                    {
                        current_input = Some(path_policy::FileIdentity::of(file)?);
                    }
                    if self.write_outputs.prepare(filename, current_input)? {
                        input_outputs.insert(filename);
                    }
                }
            }
        }
        // A source opened before its matching writer sees that writer's truncation.
        for (name, reader) in &mut readers {
            if reader.is_some()
                && let Some(file) = self.write_outputs.staged_reader(Path::new(name))?
            {
                *reader = Some(BufReader::new(file));
            }
        }
        let mut states = vec![RangeState::default(); entries.len()];
        let filename = input.map(|(path, _)| path.to_string_lossy());
        let display_name = self
            .input_display_name
            .as_deref()
            .or(filename.as_deref())
            .unwrap_or("(stdin)");
        let mut state = CycleState::new(
            self.hold_space.clone(),
            Vec::new(),
            if self.sub_engine.byte_mode() {
                sed_regex::store(display_name.as_bytes())
            } else {
                display_name.to_owned()
            },
        );
        state.line_iter = lines;
        state.hold_terminated = self.hold_terminated;
        let mut ranges = CommandRanges::default();
        let mut full_output = Vec::new();
        let include_prints_in_output = filename.is_none();
        // Keep the origin of each output line in command order.
        let mut output_kinds = Vec::new();
        let mut suppressed_lines = Vec::new();
        let mut reported_filename = false;
        let mut output_count = 0;
        let track_selection = edits.is_some() && self.no_default_output;

        while let Some(line) = state.line_iter.current_line() {
            let cycle_output_start = full_output.len();
            let cycle_input_start = state.line_num;
            ranges.pattern_start = state.line_num;
            ranges.output_start = 0;
            ranges.discards_pattern = false;
            ranges.completed_patterns.clear();
            let mut quit = false;
            ranges.flush_on_quit = false;
            state.pattern_space = line;
            state.pattern_terminated = state.line_iter.terminated();
            state.pattern_origins = Origins::input(state.line_num);
            state.line_num += 1;
            state.substitution_made = false;
            state.deleted = false;
            state.appended_after.clear();
            state.output_lines.clear();
            state.output_sources.clear();

            let mut pc = 0;
            while let Some(&(cmd, end_index)) = entries.get(pc) {
                let context = AddressContext {
                    line: &state.pattern_space,
                    line_number: state.line_num,
                    total_lines: Some(state.line_iter.total_lines()),
                    is_last_line: false,
                };
                let selection =
                    states[pc].visit(cmd.address(), context.line_number, |address| {
                        Ok(self.sub_engine.matches_address(address, &context))
                    })?;
                let result = self.sub_engine.check_search().and_then(|()| {
                    if selection == RangeMatch::Outside {
                        return Ok(CycleResult::Continue);
                    }
                    Ok(match cmd {
                        Command::Branch { .. } => CycleResult::Branch(branch_targets[pc]),
                        Command::Test { .. } if std::mem::take(&mut state.substitution_made) => {
                            CycleResult::Branch(branch_targets[pc])
                        }
                        Command::TestFalse { .. }
                            if !std::mem::take(&mut state.substitution_made) =>
                        {
                            CycleResult::Branch(branch_targets[pc])
                        }
                        Command::ReadLine { filename, .. } => {
                            let reader = readers
                                .get_mut(filename.as_str())
                                .expect("prepared script reader");
                            if let Some(source) = reader {
                                let mut bytes = Vec::new();
                                source.read_until(b'\n', &mut bytes)?;
                                if !bytes.ends_with(b"\n") {
                                    // Like stdio EOF, this remains set through this input.
                                    *reader = None;
                                }
                                if !bytes.is_empty() {
                                    let text = self.read_input(bytes.as_slice())?;
                                    state
                                        .appended_after
                                        .push(Append::Text(text, CycleOutput::RawInsert));
                                }
                            }
                            CycleResult::Continue
                        }
                        _ => self.apply_command_to_cycle(
                            cmd,
                            &mut state,
                            &mut ranges,
                            selection,
                            &mut output_kinds,
                            &input_outputs,
                        )?,
                    })
                });
                let result = match result {
                    Ok(result) => result,
                    Err(error) => {
                        if error.is::<sed_regex::MissingPreviousRegex>()
                            && let Some(partial_output) = partial_output.take()
                        {
                            // The current pattern and pending appends have not been emitted.
                            self.collect_cycle_output(
                                &mut state,
                                &mut output_kinds,
                                &mut full_output,
                                true,
                            );
                            *partial_output = full_output;
                        }
                        return Err(error);
                    }
                };
                if selection == RangeMatch::Outside {
                    pc = end_index;
                    continue;
                }

                match result {
                    CycleResult::Continue => {
                        pc += 1;
                    }
                    CycleResult::Branch(target_pc) => {
                        pc = target_pc;
                    }
                    CycleResult::DeleteLine => {
                        state.deleted = true;
                        break;
                    }
                    CycleResult::RestartCycle => {
                        pc = 0;
                    }
                    CycleResult::Quit(status) => {
                        ranges.effects.quit_status = status;
                        quit = true;
                        break;
                    }
                }
            }

            let discarded_with_selection = if track_selection && let Some(edits) = &mut edits {
                record_selected_patterns(
                    edits,
                    &ranges,
                    cycle_input_start..state.line_num,
                    output_count,
                    &state.output_lines,
                    &output_kinds,
                    &state.output_sources,
                )
            } else {
                false
            };

            let replaces_pattern = matches!(output_kinds.last(), Some(CycleOutput::Change));
            let prefix_lines = state.output_lines[..ranges.output_start]
                .iter()
                .zip(&output_kinds)
                .filter(|(_, kind)| self.writes_cycle_output(**kind, include_prints_in_output))
                .map(|(line, kind)| output_line_count(line, *kind))
                .sum::<usize>();
            let replacement_lines = if replaces_pattern {
                state
                    .output_lines
                    .last()
                    .map_or(0, |line| line.split('\n').count())
            } else {
                0
            };
            if !self.no_default_output
                && let Some(edits) = &mut edits
            {
                let mut output = output_count;
                let mut input = cycle_input_start;
                for (index, (line, kind)) in
                    state.output_lines.iter().zip(&output_kinds).enumerate()
                {
                    let count = output_line_count(line, *kind);
                    if let CycleOutput::Default(_, start, end) = *kind {
                        edits.push(PatternEdit {
                            input: start..end,
                            output: output..output + count,
                            replacement: None,
                            selection: Some(vec![SelectedPrefix {
                                output_start: output,
                                sources: state.output_sources.remove(&index).unwrap_or_default(),
                            }]),
                        });
                        input = end;
                    } else if count != 0
                        && matches!(kind, CycleOutput::Insert | CycleOutput::RawInsert)
                        && (!ranges.discards_pattern || index < ranges.output_start)
                    {
                        // The discard edit already includes insertions emitted
                        // while processing the discarded pattern.
                        edits.push(PatternEdit::insertion(input, output..output + count));
                    }
                    if self.writes_cycle_output(*kind, include_prints_in_output) {
                        output += count;
                    }
                }
            }
            let appends = self.resolve_appends(&mut state)?;
            ranges.effects.edited |= appends
                .iter()
                .any(|(text, kind)| !matches!(kind, CycleOutput::RawInsert) || !text.is_empty())
                || state
                    .output_lines
                    .iter()
                    .zip(&output_kinds)
                    .any(|(text, kind)| {
                        matches!(kind, CycleOutput::Insert)
                            || matches!(kind, CycleOutput::RawInsert) && !text.is_empty()
                    })
                || (state.deleted && !quit)
                || (!state.deleted && pattern_changed(&state, ranges.pattern_start));
            ranges.effects.selected |= output_kinds
                .iter()
                .any(|kind| matches!(kind, CycleOutput::Print(_)));
            ranges.effects.metadata |= output_kinds
                .iter()
                .any(|kind| matches!(kind, CycleOutput::Filename | CycleOutput::LineNumber));

            reported_filename |= self.collect_cycle_output(
                &mut state,
                &mut output_kinds,
                &mut full_output,
                include_prints_in_output,
            );

            let mut default_edit = None;
            if !state.deleted {
                if !self.no_default_output {
                    if edits.is_some() {
                        let single_origin = ranges.pattern_start + 1 == state.line_num
                            && !state.pattern_space.contains('\n')
                            && (state.pattern_terminated || !state.pattern_space.is_empty())
                            && state
                                .pattern_origins
                                .is_single_source(ranges.pattern_start, state.pattern_space.len());
                        default_edit = Some(if single_origin {
                            None
                        } else {
                            Some(state.pattern_origins.sources(&state.pattern_space))
                        });
                    }
                    full_output.push(Emission::Line(Record {
                        text: std::mem::take(&mut state.pattern_space),
                        terminated: state.pattern_terminated,
                    }));
                } else if filename.is_some() {
                    suppressed_lines.push(Emission::Line(Record {
                        text: std::mem::take(&mut state.pattern_space),
                        terminated: state.pattern_terminated,
                    }));
                }
            }

            if let Some(edits) = &mut edits {
                if quit && self.no_default_output && !state.deleted && !track_selection {
                    // Output selected in earlier cycles cannot replace the
                    // unprinted input at the point where q stops.
                    let start = ranges.pattern_start;
                    let output = output_count + prefix_lines;
                    edits.push(PatternEdit {
                        input: start..start,
                        output: output..output,
                        replacement: None,
                        selection: None,
                    });
                }
                let pattern_output_end = output_count
                    + full_output[cycle_output_start..]
                        .iter()
                        .map(Emission::line_count)
                        .sum::<usize>();
                if let Some(sources) = default_edit {
                    let end = pattern_output_end;
                    let count = full_output.last().map_or(0, Emission::line_count);
                    edits.push(PatternEdit {
                        input: ranges.pattern_start..state.line_num,
                        output: end - count..end,
                        replacement: sources.is_none().then_some(end - count),
                        selection: sources.map(|sources| {
                            vec![SelectedPrefix {
                                output_start: end - count,
                                sources,
                            }]
                        }),
                    });
                }
                if ranges.discards_pattern && !discarded_with_selection {
                    edits.push(PatternEdit {
                        input: ranges.pattern_start..state.line_num,
                        output: output_count + prefix_lines..pattern_output_end,
                        replacement: replaces_pattern
                            .then(|| pattern_output_end - replacement_lines),
                        selection: None,
                    });
                }
                output_count = pattern_output_end
                    + appends
                        .iter()
                        .map(|(text, kind)| output_line_count(text, *kind))
                        .sum::<usize>();
                if output_count != pattern_output_end {
                    edits.push(PatternEdit::insertion(
                        state.line_num,
                        pattern_output_end..output_count,
                    ));
                }
                if quit {
                    edits.push(PatternEdit {
                        input: state.line_num..state.line_num,
                        output: output_count..output_count,
                        replacement: None,
                        selection: None,
                    });
                }
            }

            full_output.extend(appends.into_iter().map(|(text, kind)| {
                if matches!(kind, CycleOutput::RawInsert) {
                    Emission::Raw(text)
                } else {
                    Emission::Line(Record {
                        text,
                        terminated: true,
                    })
                }
            }));
            if quit {
                if ranges.flush_on_quit
                    && let Some(Emission::Line(last)) = full_output.last_mut()
                {
                    last.terminated = true;
                }
                break;
            }
        }

        self.hold_space = state.hold_space;
        self.hold_terminated = state.hold_terminated;
        // A filename report must not turn a no-op into a rewrite under -n.
        if reported_filename
            && !super::common::contains_quit(&commands)
            && !contains_input_read(&commands)
            && full_output.is_empty()
            && suppressed_lines
                .iter()
                .filter_map(|record| match record {
                    Emission::Line(line) => Some(&line.text),
                    Emission::Raw(_) => None,
                })
                .map(String::as_str)
                .eq((0..state.line_iter.total_lines())
                    .map(|index| state.line_iter.record(index).text))
        {
            if let Some(edits) = edits {
                edits.clear();
            }
            return Ok((suppressed_lines, ranges.effects));
        }
        if let Some(edits) = edits
            && full_output.iter().any(
                |event| matches!(event, Emission::Raw(text) if !text.is_empty() && !text.ends_with('\n')),
            )
        {
            align_joined_output(edits, &full_output, state.line_iter.total_lines());
        }
        Ok((full_output, ranges.effects))
    }

    fn writes_cycle_output(&self, kind: CycleOutput, stdin: bool) -> bool {
        matches!(
            kind,
            CycleOutput::Default(..)
                | CycleOutput::Insert
                | CycleOutput::RawInsert
                | CycleOutput::Change
        ) || stdin
            || matches!(kind, CycleOutput::Print(..)) && self.no_default_output
    }

    fn collect_cycle_output(
        &mut self,
        state: &mut CycleState,
        output_kinds: &mut Vec<CycleOutput>,
        full_output: &mut Vec<Emission>,
        stdin: bool,
    ) -> bool {
        let mut reported_filename = false;
        for (text, kind) in state.output_lines.drain(..).zip(output_kinds.drain(..)) {
            let terminated = match kind {
                CycleOutput::Default(terminated, ..) | CycleOutput::Print(terminated) => terminated,
                _ => true,
            };
            match kind {
                CycleOutput::RawInsert => full_output.push(Emission::Raw(text)),
                CycleOutput::Default(..) | CycleOutput::Insert | CycleOutput::Change => {
                    full_output.push(Emission::Line(Record { text, terminated }))
                }
                _ => {
                    if self.writes_cycle_output(kind, stdin) {
                        full_output.push(Emission::Line(Record {
                            text: text.clone(),
                            terminated,
                        }));
                    }
                    reported_filename |= !stdin && matches!(kind, CycleOutput::Filename);
                    let text = if self.sub_engine.byte_mode() && !text.is_ascii() {
                        display_text(&text, true)
                    } else {
                        text
                    };
                    let is_listing = matches!(kind, CycleOutput::List);
                    if is_listing && text.contains('\n') {
                        self.listing_wraps.push(self.printed_lines.len());
                    }
                    let text = if self.escape_preview_prints && !is_listing {
                        visible(&text).into_owned()
                    } else {
                        text
                    };
                    self.printed_lines.push(text);
                }
            }
        }
        reported_filename
    }

    fn apply_command_to_cycle(
        &mut self,
        cmd: &Command,
        state: &mut CycleState,
        ranges: &mut CommandRanges,
        selection: RangeMatch,
        output_kinds: &mut Vec<CycleOutput>,
        input_outputs: &HashSet<&str>,
    ) -> Result<CycleResult> {
        match cmd {
            Command::Next { .. } => self.apply_next_cycle(state, ranges, output_kinds),
            Command::NextAppend { .. } => self.apply_next_append_cycle(state, ranges, output_kinds),
            Command::PrintFirstLine { .. } => {
                self.apply_print_first_line_cycle(state, output_kinds)
            }
            Command::DeleteFirstLine { .. } => self.apply_delete_first_line_cycle(state, ranges),
            Command::Delete { .. } => {
                ranges.discards_pattern = true;
                Ok(CycleResult::DeleteLine)
            }
            Command::Print { .. } => {
                output_kinds.push(CycleOutput::Print(state.pattern_terminated));
                state.emit_pattern(false);
                Ok(CycleResult::Continue)
            }
            Command::Substitution {
                pattern,
                replacement,
                flags,
                ..
            } => {
                let blocked_output = flags
                    .write_filename
                    .as_deref()
                    .filter(|name| input_outputs.contains(name));
                self.apply_substitution_cycle(
                    state,
                    pattern,
                    replacement,
                    flags,
                    output_kinds,
                    blocked_output,
                )
            }
            Command::Transliterate { table, .. } => {
                self.sub_engine.transliterate(
                    &mut state.pattern_space,
                    table,
                    &mut state.pattern_origins,
                )?;
                Ok(CycleResult::Continue)
            }
            Command::Insert { text, .. } => {
                output_kinds.push(CycleOutput::Insert);
                state.output_lines.push(text.as_str()?.to_owned());
                Ok(CycleResult::Continue)
            }
            Command::Append {
                text, joins_next, ..
            } => {
                let kind = if *joins_next {
                    CycleOutput::RawInsert
                } else {
                    CycleOutput::Insert
                };
                state
                    .appended_after
                    .push(Append::Text(text.as_str()?.to_owned(), kind));
                Ok(CycleResult::Continue)
            }
            Command::Change { text, .. } => {
                ranges.discards_pattern = true;
                if selection == RangeMatch::End {
                    output_kinds.push(CycleOutput::Change);
                    state.output_lines.push(text.as_str()?.to_owned());
                }
                Ok(CycleResult::DeleteLine)
            }
            Command::Hold { .. } => {
                state.hold_space.clone_from(&state.pattern_space);
                state.hold_terminated = state.pattern_terminated;
                state.hold_origins.clone_from(&state.pattern_origins);
                Ok(CycleResult::Continue)
            }
            Command::HoldAppend { .. } => {
                state.hold_space.push('\n');
                state
                    .hold_origins
                    .append(state.hold_space.len(), &state.pattern_origins);
                state.hold_space.push_str(&state.pattern_space);
                state.hold_terminated = state.pattern_terminated;
                Ok(CycleResult::Continue)
            }
            Command::Get { .. } => {
                state.pattern_space.clone_from(&state.hold_space);
                state.pattern_terminated = state.hold_terminated;
                state.pattern_origins.clone_from(&state.hold_origins);
                Ok(CycleResult::Continue)
            }
            Command::GetAppend { .. } => {
                state.pattern_space.push('\n');
                state
                    .pattern_origins
                    .append(state.pattern_space.len(), &state.hold_origins);
                state.pattern_space.push_str(&state.hold_space);
                state.pattern_terminated = state.hold_terminated;
                Ok(CycleResult::Continue)
            }
            Command::Exchange { .. } => {
                std::mem::swap(&mut state.pattern_space, &mut state.hold_space);
                std::mem::swap(&mut state.pattern_origins, &mut state.hold_origins);
                std::mem::swap(&mut state.pattern_terminated, &mut state.hold_terminated);
                Ok(CycleResult::Continue)
            }
            Command::Quit { status, .. } => {
                ranges.flush_on_quit = true;
                Ok(CycleResult::Quit(Some(*status)))
            }
            Command::QuitWithoutPrint { status, .. } => {
                ranges.effects.edited |= pattern_changed(state, ranges.pattern_start);
                state.deleted = true;
                ranges.discards_pattern = true;
                state.appended_after.clear();
                Ok(CycleResult::Quit(Some(*status)))
            }
            Command::EmptyInsertion { .. }
            | Command::Label { .. }
            | Command::Group { .. }
            | Command::Branch { .. }
            | Command::Test { .. }
            | Command::TestFalse { .. } => Ok(CycleResult::Continue),
            Command::WriteFile { filename, .. } | Command::WriteFirstLine { filename, .. } => {
                if self.dry_run {
                    return Ok(CycleResult::Continue);
                }
                if input_outputs.contains(filename.as_str()) {
                    anyhow::bail!("Script output refers to an input file: {filename}");
                }
                let pattern = Record {
                    text: state.pattern_space.as_str(),
                    terminated: state.pattern_terminated,
                };
                let record = if matches!(cmd, Command::WriteFirstLine { .. }) {
                    pattern.first()
                } else {
                    pattern
                };
                self.write_outputs
                    .write(filename, record, self.sub_engine.byte_mode())?;
                Ok(CycleResult::Continue)
            }
            Command::ReadFile { filename, range } => {
                if matches!(range, Some(Address::FirstLine)) {
                    if let Some(content) = self.read_side_file(filename)? {
                        output_kinds.push(CycleOutput::RawInsert);
                        state.output_lines.push(content);
                    }
                } else {
                    state.appended_after.push(Append::File(filename.clone()));
                }
                Ok(CycleResult::Continue)
            }
            Command::ReadLine { .. } => unreachable!("read cursor belongs to the command visit"),
            Command::List { width, .. } => {
                ranges.effects.listed = true;
                output_kinds.push(CycleOutput::List);
                state.output_lines.push(list_pattern(
                    &state.pattern_space,
                    self.sub_engine.byte_mode(),
                    *width,
                ));
                Ok(CycleResult::Continue)
            }
            Command::PrintLineNumber { .. } => {
                output_kinds.push(CycleOutput::LineNumber);
                state.output_lines.push(state.line_num.to_string());
                Ok(CycleResult::Continue)
            }
            Command::PrintFilename { .. } => {
                output_kinds.push(CycleOutput::Filename);
                state.output_lines.push(state.current_filename.clone());
                Ok(CycleResult::Continue)
            }
            Command::ClearPatternSpace { .. } => {
                state.pattern_space.clear();
                Ok(CycleResult::Continue)
            }
        }
    }

    fn read_side_file(&self, filename: &str) -> Result<Option<String>> {
        let path = Path::new(filename);
        let original = match self.write_outputs.script_parents().read(filename, false) {
            // A staged write must not make an unreadable destination readable to r.
            Err(error)
                if error
                    .downcast_ref::<std::io::Error>()
                    .is_some_and(|error| error.kind() == std::io::ErrorKind::PermissionDenied) =>
            {
                return Ok(None);
            }
            result => result?,
        };
        let Some(file) = self.write_outputs.staged_reader(path)?.or(original) else {
            return Ok(None);
        };
        let text = self.read_input(file)?;
        Ok((!text.is_empty()).then_some(text))
    }

    fn resolve_appends(&self, state: &mut CycleState) -> Result<Vec<(String, CycleOutput)>> {
        let mut appends = Vec::new();
        for append in state.appended_after.drain(..) {
            match append {
                Append::Text(text, kind) => appends.push((text, kind)),
                Append::File(filename) => {
                    // GNU sed flushes a pending LF before attempting a deferred
                    // read. Keep the emission even if the read yields no bytes.
                    let text = self.read_side_file(&filename)?.unwrap_or_default();
                    appends.push((text, CycleOutput::RawInsert));
                }
            }
        }
        Ok(appends)
    }

    fn flush_appends(&self, state: &mut CycleState, kinds: &mut Vec<CycleOutput>) -> Result<()> {
        for (text, kind) in self.resolve_appends(state)? {
            state.output_lines.push(text);
            kinds.push(kind);
        }
        Ok(())
    }

    fn apply_next_cycle(
        &mut self,
        state: &mut CycleState,
        ranges: &mut CommandRanges,
        output_kinds: &mut Vec<CycleOutput>,
    ) -> Result<CycleResult> {
        ranges.effects.input_read = true;
        ranges.effects.edited |= pattern_changed(state, ranges.pattern_start);
        if !self.no_default_output {
            output_kinds.push(CycleOutput::Default(
                state.pattern_terminated,
                ranges.pattern_start,
                state.line_num,
            ));
            state.emit_pattern(false);
        }
        let pattern_end = state.output_lines.len();
        self.flush_appends(state, output_kinds)?;
        if let Some(next) = state.line_iter.read_next() {
            if self.no_default_output {
                ranges.completed_patterns.push((
                    state.line_num,
                    pattern_end,
                    state.output_lines.len(),
                ));
            }
            ranges.pattern_start = state.line_num;
            ranges.output_start = state.output_lines.len();
            state.pattern_space = next;
            state.pattern_origins = Origins::input(state.line_num);
            state.pattern_terminated = state.line_iter.terminated();
            state.line_num += 1;
            state.substitution_made = false;
            Ok(CycleResult::Continue)
        } else {
            state.deleted = true;
            Ok(CycleResult::Quit(None))
        }
    }

    fn apply_next_append_cycle(
        &mut self,
        state: &mut CycleState,
        ranges: &mut CommandRanges,
        output_kinds: &mut Vec<CycleOutput>,
    ) -> Result<CycleResult> {
        ranges.effects.input_read = true;
        if let Some(next) = state.line_iter.read_next() {
            self.flush_appends(state, output_kinds)?;
            state.pattern_space.push('\n');
            state
                .pattern_origins
                .append(state.pattern_space.len(), &Origins::input(state.line_num));
            state.pattern_space.push_str(&next);
            state.pattern_terminated = state.line_iter.terminated();
            state.line_num += 1;
            state.substitution_made = false;
            Ok(CycleResult::Continue)
        } else {
            ranges.effects.edited |= pattern_changed(state, ranges.pattern_start);
            if !self.no_default_output {
                output_kinds.push(CycleOutput::Default(
                    state.pattern_terminated,
                    ranges.pattern_start,
                    state.line_num,
                ));
                state.emit_pattern(false);
            }
            state.deleted = true;
            Ok(CycleResult::Quit(None))
        }
    }

    fn apply_print_first_line_cycle(
        &mut self,
        state: &mut CycleState,
        output_kinds: &mut Vec<CycleOutput>,
    ) -> Result<CycleResult> {
        let first = Record {
            text: &*state.pattern_space,
            terminated: state.pattern_terminated,
        }
        .first();
        output_kinds.push(CycleOutput::Print(first.terminated));
        state.emit_pattern(true);
        Ok(CycleResult::Continue)
    }

    fn apply_delete_first_line_cycle(
        &mut self,
        state: &mut CycleState,
        ranges: &mut CommandRanges,
    ) -> Result<CycleResult> {
        if let Some(idx) = state.pattern_space.find('\n') {
            state.pattern_space = state.pattern_space[idx + 1..].to_string();
            state.pattern_origins.discard_prefix(idx + 1);
            Ok(CycleResult::RestartCycle)
        } else {
            ranges.discards_pattern = true;
            Ok(CycleResult::DeleteLine)
        }
    }

    fn apply_substitution_cycle(
        &self,
        state: &mut CycleState,
        pattern: &str,
        replacement: &str,
        flags: &SubstitutionFlags,
        output_kinds: &mut Vec<CycleOutput>,
        blocked_output: Option<&str>,
    ) -> Result<CycleResult> {
        let result = self.sub_engine.apply_with_origins(
            &state.pattern_space,
            pattern,
            replacement,
            flags,
            &mut state.pattern_origins,
        )?;

        if let Some(result) = result {
            state.pattern_space = result;
            state.substitution_made = true;
            if flags.print {
                output_kinds.push(CycleOutput::Print(state.pattern_terminated));
                state.emit_pattern(false);
            }
            if !self.dry_run
                && let Some(filename) = &flags.write_filename
            {
                if let Some(filename) = blocked_output {
                    anyhow::bail!("Script output refers to an input file: {filename}");
                }
                self.write_outputs.write(
                    filename,
                    Record {
                        text: &state.pattern_space,
                        terminated: state.pattern_terminated,
                    },
                    self.sub_engine.byte_mode(),
                )?;
            }
        }
        Ok(CycleResult::Continue)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn buffered_input_limit_is_inclusive_and_checked_before_storage_conversion() {
        for flavor in [crate::cli::RegexFlavor::PCRE, crate::cli::RegexFlavor::BRE] {
            let mut processor = FileProcessor::with_regex_flavor(Vec::new(), flavor);
            processor.set_input_limit(4);
            assert_eq!(processor.read_input(&b"1234"[..]).unwrap(), "1234");
            let error = processor.read_input(&b"12345"[..]).unwrap_err();
            assert!(error.to_string().contains("4-byte"));
        }
    }
}
