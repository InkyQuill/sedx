use super::common::{PreviousRegex, display_changes, display_text, sed_regex, store_literals};
use crate::command::{Address, Command, SubstitutionFlags};
use crate::file_processor::common::{
    AddressContext, ChangeType, FileDiff, FileEffects, LineChange, Origins, PatternEdit, Record,
    SelectedPrefix, SubstitutionEngine, contains_input_read, diff_line_changes, negated_step_end,
    original_line_text, output_line_text, source_line_content, write_record,
};
use crate::path_policy;
use anyhow::{Context, Result};
use std::collections::HashMap;
use std::io::{BufWriter, Read, Write};
use std::path::Path;

/// Iterator for input lines with lookahead support
/// Required for n and N commands that need to read ahead
#[derive(Clone)]
pub struct LineIterator {
    lines: Vec<String>,
    current: usize,
    endings: Vec<bool>,
}

impl LineIterator {
    pub fn new(lines: Vec<String>) -> Self {
        Self {
            lines,
            current: 0,
            endings: Vec::new(),
        }
    }

    /// Get current line for cycle (advances iterator)
    pub fn current_line(&mut self) -> Option<String> {
        if self.current < self.lines.len() {
            let line = self.lines[self.current].clone();
            self.current += 1;
            Some(line)
        } else {
            None
        }
    }

    /// Read next line (for n/N commands) without advancing outer loop
    pub fn read_next(&mut self) -> Option<String> {
        if self.current < self.lines.len() {
            let line = self.lines[self.current].clone();
            self.current += 1;
            Some(line)
        } else {
            None // EOF
        }
    }

    fn terminated(&self) -> bool {
        self.endings.get(self.current - 1).copied().unwrap_or(true)
    }

    pub fn total_lines(&self) -> usize {
        self.lines.len()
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

    /// Quit processing immediately (q/Q commands)
    /// Returns exit code (0 for q, N for Q)
    Quit(i32),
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
    output_sources: HashMap<usize, Vec<Option<usize>>>,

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

    /// Text to be appended AFTER the pattern space (a, r commands)
    pub appended_after: Vec<String>,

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
enum RangeState {
    Open(usize),
    Finished,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum RangeMatch {
    Outside,
    Inside,
    End,
}

impl RangeMatch {
    fn single(matches: bool) -> Self {
        if matches { Self::End } else { Self::Outside }
    }

    fn interval(line: usize, start: usize, end: usize) -> Self {
        if !(start..=end).contains(&line) {
            Self::Outside
        } else if line == end {
            Self::End
        } else {
            Self::Inside
        }
    }
}

#[derive(Clone, Copy)]
enum CycleOutput {
    Default(bool, usize, usize),
    Insert,
    Change { report_source: bool },
    Print(bool),
    LineNumber,
    Filename,
}

#[derive(Default)]
struct CommandRanges {
    path: Vec<usize>,
    states: HashMap<Vec<usize>, RangeState>,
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
    sources: &HashMap<usize, Vec<Option<usize>>>,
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
        let mut report_replacement_source = false;
        for (index, (line, kind)) in lines[event_start..event_end]
            .iter()
            .zip(&kinds[event_start..event_end])
            .enumerate()
        {
            if matches!(kind, CycleOutput::Filename | CycleOutput::LineNumber) {
                continue;
            }
            let count = line.split('\n').count();
            if let CycleOutput::Print(_) = *kind {
                prefixes.push(SelectedPrefix {
                    output_start: output,
                    sources: sources
                        .get(&(event_start + index))
                        .cloned()
                        .unwrap_or_default(),
                });
            } else if let CycleOutput::Change { report_source } = *kind {
                replacement = Some(output);
                report_replacement_source = report_source;
            }
            output += count;
        }
        edits.push(PatternEdit {
            input: input_start..input_end,
            output: output_start..output,
            replacement,
            report_replacement_source,
            selection: Some(prefixes),
        });
        // A successful n finishes the pattern before releasing its queue.
        let append_start = output;
        output += lines[event_end..next_event]
            .iter()
            .map(|line| line.split('\n').count())
            .sum::<usize>();
        if output != append_start {
            edits.push(PatternEdit::insertion(input_end, append_start..output));
        }
        event_start = next_event;
        input_start = input_end;
    }
    discarded_with_selection
}

fn diff_around_pattern_edits(
    content: &str,
    rewritten: &str,
    edits: &[PatternEdit],
    quiet: bool,
) -> Vec<LineChange> {
    let original: Vec<_> = content.split_inclusive('\n').collect();
    let rewritten: Vec<_> = rewritten.split_inclusive('\n').collect();
    let mut changes = Vec::new();
    let mut input_end = 0;
    let mut output_end = 0;

    // Compare the remaining suffix in the same way as gaps between edits.
    let end = PatternEdit {
        input: original.len()..original.len(),
        output: rewritten.len()..rewritten.len(),
        replacement: None,
        report_replacement_source: false,
        selection: None,
    };
    for edit in edits.iter().chain(std::iter::once(&end)) {
        let old_text = original[input_end..edit.input.start].concat();
        // An empty unterminated emission occupies a line only if another
        // emission follows it and writes the deferred LF.
        let output_start = edit.output.start.min(rewritten.len());
        let next_output = edit.output.end.min(rewritten.len());
        let new_text = rewritten[output_end..output_start].concat();
        changes.extend(
            diff_line_changes(&old_text, &new_text, true)
                .into_iter()
                .map(|mut change| {
                    change.line_number += if change.change_type == ChangeType::Deleted {
                        input_end
                    } else {
                        output_end
                    };
                    change
                }),
        );
        let old = &original[edit.input.clone()];
        let new = &rewritten[output_start..next_output];
        if edit.selection.is_some() && (quiet || old != new) {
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
    commands: Vec<Command>,
    printed_lines: Vec<String>,
    hold_space: String,
    hold_terminated: bool,
    // Cycle-based architecture
    no_default_output: bool, // -n flag: suppress automatic output
    // Phase 5: Flow control support
    label_registry: HashMap<String, usize>, // Maps label names to command indices
    // Phase 5: File I/O support
    dry_run: bool,
    write_handles: HashMap<String, BufWriter<std::fs::File>>, // File handles for w/W commands
    read_positions: HashMap<String, usize>, // Current line position for R command (filename -> line_index)
    // Substitution engine for centralized escape processing
    sub_engine: SubstitutionEngine,
}

fn pattern_changed(state: &CycleState, start: usize) -> bool {
    state.pattern_terminated != state.line_iter.terminated()
        || state
            .pattern_space
            .split('\n')
            .ne(state.line_iter.lines[start..state.line_num]
                .iter()
                .map(String::as_str))
}

// A quit-only flush is a stdout effect when the file bytes otherwise match.
fn preserve_file_ending(original: &str, output: &mut String, quit_added_lf: bool) {
    if quit_added_lf && output.strip_suffix('\n') == Some(original) {
        output.pop();
    }
}

fn render_records(records: &[Record<String>]) -> Result<String> {
    let mut bytes = Vec::new();
    let mut pending_lf = false;
    for record in records {
        write_record(
            &mut bytes,
            &mut pending_lf,
            Record {
                text: record.text.as_bytes(),
                terminated: record.terminated,
            },
        )?;
    }
    Ok(String::from_utf8(bytes)?)
}

type RewriteBytes = (Vec<u8>, Vec<u8>);

impl FileProcessor {
    pub fn with_regex_flavor(
        mut commands: Vec<Command>,
        regex_flavor: crate::cli::RegexFlavor,
    ) -> Self {
        store_literals(&mut commands, regex_flavor);
        let mut label_registry = HashMap::new();
        for (i, cmd) in commands.iter().enumerate() {
            if let Command::Label { name, .. } = cmd {
                label_registry.insert(name.clone(), i);
            }
        }

        Self {
            commands,
            printed_lines: Vec::new(),
            hold_space: String::new(),
            hold_terminated: true,
            no_default_output: false,
            label_registry,
            dry_run: false,
            write_handles: HashMap::new(),
            read_positions: HashMap::new(),
            sub_engine: SubstitutionEngine::new(regex_flavor),
        }
    }

    /// Share regex history with the other inputs in this script execution.
    pub fn set_previous_regex(&mut self, previous: PreviousRegex) {
        self.sub_engine.set_previous_regex(previous);
    }

    fn read_input(&self, mut reader: impl Read) -> Result<String> {
        if !self.sub_engine.byte_mode() {
            return Ok(std::io::read_to_string(reader)?);
        }
        let mut data = Vec::new();
        reader.read_to_end(&mut data)?;
        Ok(sed_regex::store(&data))
    }

    fn output_bytes(&self, text: String) -> Vec<u8> {
        if self.sub_engine.byte_mode() {
            sed_regex::bytes(&text)
        } else {
            text.into_bytes()
        }
    }

    pub fn set_dry_run(&mut self, dry_run: bool) {
        self.dry_run = dry_run;
    }

    pub fn set_no_default_output(&mut self, no_output: bool) {
        self.no_default_output = no_output;
    }

    #[allow(dead_code, reason = "public library API also compiled into the CLI")]
    pub fn process_file_with_context(&mut self, file_path: &Path) -> Result<FileDiff> {
        self.preview_file_rewrite(file_path, None, false)
            .map(|(diff, _)| diff)
    }

    pub(crate) fn preview_file_rewrite(
        &mut self,
        file_path: &Path,
        read_only_output: Option<&mut dyn Write>,
        preview_selection: bool,
    ) -> Result<(FileDiff, Option<RewriteBytes>)> {
        let content = self
            .read_input(path_policy::open_input(file_path)?)
            .with_context(|| format!("Failed to read file: {}", file_path.display()))?;

        let filename = file_path.to_string_lossy();
        let mut edits = Vec::new();
        let (output, effects) = self.apply_source(
            &content,
            Some(&filename),
            read_only_output.is_none().then_some(&mut edits),
        )?;
        let mut report = FileDiff {
            file_path: filename.into_owned(),
            changes: Vec::new(),
            all_lines: Vec::new(),
            printed_lines: self.printed_lines.clone(),
            is_streaming: false,
        };
        let mut new_text = render_records(&output)?;
        if let Some(writer) = read_only_output {
            writer.write_all(&self.output_bytes(new_text))?;
            return Ok((report, None));
        }
        let preserve_input = effects.preserves_input(self.no_default_output);
        if preserve_input && !effects.reports_selection(preview_selection) {
            return Ok((report, None));
        }
        preserve_file_ending(
            &content,
            &mut new_text,
            effects.quit_added_lf && !self.no_default_output,
        );
        let mut diff = if content != new_text && !edits.is_empty() {
            diff_around_pattern_edits(&content, &new_text, &edits, self.no_default_output)
        } else {
            diff_line_changes(&content, &new_text, true)
        };
        if self.sub_engine.byte_mode() {
            display_changes(&mut diff);
        }
        report.changes = diff
            .iter()
            .filter(|line| line.change_type != ChangeType::Unchanged)
            .cloned()
            .collect();
        report.all_lines = diff
            .into_iter()
            .map(|line| (line.line_number, line.content, line.change_type))
            .collect();

        let rewrite = (!preserve_input && !preview_selection && content != new_text)
            .then(|| (self.output_bytes(content), self.output_bytes(new_text)));
        Ok((report, rewrite))
    }

    #[allow(dead_code, reason = "public library API also compiled into the CLI")]
    pub fn apply_to_file(&mut self, file_path: &Path) -> Result<usize> {
        let content = self
            .read_input(path_policy::open_input(file_path)?)
            .with_context(|| format!("Failed to read file: {}", file_path.display()))?;

        let (result, effects) =
            self.apply_source(&content, Some(&file_path.to_string_lossy()), None)?;
        let mut new_content = render_records(&result)?;
        preserve_file_ending(
            &content,
            &mut new_content,
            effects.quit_added_lf && !self.no_default_output,
        );
        if !self.dry_run
            && !effects.preserves_input(self.no_default_output)
            && content != new_content
        {
            path_policy::open_output(file_path, false)?
                .write_all(&self.output_bytes(new_content))
                .with_context(|| format!("Failed to write file: {}", file_path.display()))?;
        }
        Ok(result.len())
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
        self.apply_cycles(LineIterator::new(lines), None, None)?
            .0
            .into_iter()
            .map(|record| Ok(String::from_utf8(self.output_bytes(record.text))?))
            .collect()
    }

    #[allow(dead_code, reason = "public library API also compiled into the CLI")]
    pub fn apply_stdin(&mut self, content: &str) -> Result<String> {
        Ok(String::from_utf8(
            self.apply_stdin_bytes(content.as_bytes())?,
        )?)
    }

    pub fn apply_stdin_bytes(&mut self, input: &[u8]) -> Result<Vec<u8>> {
        let content = self.read_input(input)?;
        let result = render_records(&self.apply_source(&content, None, None)?.0)?;
        Ok(self.output_bytes(result))
    }

    fn apply_source(
        &mut self,
        content: &str,
        filename: Option<&str>,
        edits: Option<&mut Vec<PatternEdit>>,
    ) -> Result<(Vec<Record<String>>, FileEffects)> {
        let (lines, endings) = content
            .split_inclusive('\n')
            .map(Record::from_source)
            .map(|record| (record.text.to_owned(), record.terminated))
            .unzip();
        self.apply_cycles(
            LineIterator {
                lines,
                endings,
                current: 0,
            },
            filename,
            edits,
        )
    }

    fn apply_cycles(
        &mut self,
        lines: LineIterator,
        filename: Option<&str>,
        mut edits: Option<&mut Vec<PatternEdit>>,
    ) -> Result<(Vec<Record<String>>, FileEffects)> {
        path_policy::validate_script(&self.commands)?;
        self.sub_engine.reset_search();
        self.sub_engine.validate_patterns(&self.commands)?;
        let commands = self.commands.clone();
        let mut state = CycleState::new(
            self.hold_space.clone(),
            Vec::new(),
            if self.sub_engine.byte_mode() {
                sed_regex::store(filename.unwrap_or("(stdin)").as_bytes())
            } else {
                filename.unwrap_or("(stdin)").to_owned()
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

            let num_commands = commands.len();
            let mut pc: usize = 0;
            while pc < num_commands {
                let cmd = &commands[pc];

                if let Command::Label { .. } = cmd {
                    pc += 1;
                    continue;
                }

                ranges.path.clear();
                ranges.path.push(pc);
                let selection = self.select_command(cmd, &state, &mut ranges);
                self.sub_engine.check_search()?;
                if selection == RangeMatch::Outside {
                    pc += 1;
                    continue;
                }

                let result = self.apply_command_to_cycle(
                    cmd,
                    &mut state,
                    &mut ranges,
                    selection,
                    &mut output_kinds,
                )?;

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
                    CycleResult::Quit(_code) => {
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

            let replaces_pattern = matches!(output_kinds.last(), Some(CycleOutput::Change { .. }));
            let report_replacement_source = matches!(
                output_kinds.last(),
                Some(CycleOutput::Change {
                    report_source: true
                })
            );
            let prefix_lines = state.output_lines[..ranges.output_start]
                .iter()
                .zip(&output_kinds)
                .filter(|(_, kind)| self.writes_cycle_output(**kind, include_prints_in_output))
                .map(|(line, _)| line.split('\n').count())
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
                    let count = line.split('\n').count();
                    if let CycleOutput::Default(_, start, end) = *kind {
                        edits.push(PatternEdit {
                            input: start..end,
                            output: output..output + count,
                            replacement: None,
                            report_replacement_source: false,
                            selection: Some(vec![SelectedPrefix {
                                output_start: output,
                                sources: state.output_sources.remove(&index).unwrap_or_default(),
                            }]),
                        });
                        input = end;
                    } else if matches!(kind, CycleOutput::Insert)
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
            ranges.effects.edited |= !state.appended_after.is_empty()
                || output_kinds
                    .iter()
                    .any(|kind| matches!(kind, CycleOutput::Insert))
                || (state.deleted && !quit)
                || (!state.deleted && pattern_changed(&state, ranges.pattern_start));
            ranges.effects.selected |= output_kinds
                .iter()
                .any(|kind| matches!(kind, CycleOutput::Print(_)));
            ranges.effects.metadata |= output_kinds
                .iter()
                .any(|kind| matches!(kind, CycleOutput::LineNumber | CycleOutput::Filename));

            reported_filename |= self.collect_cycle_output(
                &mut state,
                &mut output_kinds,
                &mut full_output,
                include_prints_in_output,
            );

            let mut default_origins = None;
            if !state.deleted {
                if !self.no_default_output {
                    if edits.is_some() {
                        default_origins = Some(state.pattern_origins.sources(&state.pattern_space));
                    }
                    full_output.push(Record {
                        text: std::mem::take(&mut state.pattern_space),
                        terminated: state.pattern_terminated,
                    });
                } else if filename.is_some() {
                    suppressed_lines.push(Record {
                        text: std::mem::take(&mut state.pattern_space),
                        terminated: state.pattern_terminated,
                    });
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
                        report_replacement_source: false,
                        selection: None,
                    });
                }
                let pattern_output_end = output_count
                    + full_output[cycle_output_start..]
                        .iter()
                        .map(|line| line.text.split('\n').count())
                        .sum::<usize>();
                if let Some(sources) = default_origins {
                    let end = pattern_output_end;
                    let count = full_output
                        .last()
                        .map_or(0, |record| record.text.split('\n').count());
                    edits.push(PatternEdit {
                        input: ranges.pattern_start..state.line_num,
                        output: end - count..end,
                        replacement: None,
                        report_replacement_source: false,
                        selection: Some(vec![SelectedPrefix {
                            output_start: end - count,
                            sources,
                        }]),
                    });
                }
                if ranges.discards_pattern && !discarded_with_selection {
                    edits.push(PatternEdit {
                        input: ranges.pattern_start..state.line_num,
                        output: output_count + prefix_lines..pattern_output_end,
                        replacement: replaces_pattern
                            .then(|| pattern_output_end - replacement_lines),
                        report_replacement_source,
                        selection: None,
                    });
                }
                output_count = pattern_output_end
                    + state
                        .appended_after
                        .iter()
                        .map(|line| line.split('\n').count())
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
                        report_replacement_source: false,
                        selection: None,
                    });
                }
            }

            full_output.extend(state.appended_after.drain(..).map(|text| Record {
                text,
                terminated: true,
            }));
            if quit {
                if ranges.flush_on_quit
                    && let Some(last) = full_output.last_mut()
                {
                    ranges.effects.quit_added_lf = !last.terminated;
                    last.terminated = true;
                }
                break;
            }
        }

        self.hold_space = state.hold_space;
        self.hold_terminated = state.hold_terminated;
        // A filename report must not turn a no-op into a rewrite under -n.
        if reported_filename
            && !contains_input_read(&commands)
            && full_output.is_empty()
            && suppressed_lines
                .iter()
                .map(|record| &record.text)
                .eq(&state.line_iter.lines)
        {
            if let Some(edits) = edits {
                edits.clear();
            }
            return Ok((suppressed_lines, ranges.effects));
        }
        Ok((full_output, ranges.effects))
    }

    fn writes_cycle_output(&self, kind: CycleOutput, stdin: bool) -> bool {
        matches!(
            kind,
            CycleOutput::Default(..) | CycleOutput::Insert | CycleOutput::Change { .. }
        ) || stdin
            || matches!(kind, CycleOutput::Print(..)) && self.no_default_output
    }

    fn collect_cycle_output(
        &mut self,
        state: &mut CycleState,
        output_kinds: &mut Vec<CycleOutput>,
        full_output: &mut Vec<Record<String>>,
        stdin: bool,
    ) -> bool {
        let mut reported_filename = false;
        for (text, kind) in state.output_lines.drain(..).zip(output_kinds.drain(..)) {
            let terminated = match kind {
                CycleOutput::Default(terminated, ..) | CycleOutput::Print(terminated) => terminated,
                _ => true,
            };
            match kind {
                CycleOutput::Default(..) | CycleOutput::Insert | CycleOutput::Change { .. } => {
                    full_output.push(Record { text, terminated })
                }
                _ => {
                    if self.writes_cycle_output(kind, stdin) {
                        full_output.push(Record {
                            text: text.clone(),
                            terminated,
                        });
                    }
                    reported_filename |= !stdin && matches!(kind, CycleOutput::Filename);
                    self.printed_lines
                        .push(display_text(&text, self.sub_engine.byte_mode()));
                }
            }
        }
        reported_filename
    }

    fn select_command(
        &self,
        cmd: &Command,
        state: &CycleState,
        ranges: &mut CommandRanges,
    ) -> RangeMatch {
        let matches = match cmd {
            Command::Substitution { range, .. }
            | Command::Next { range }
            | Command::NextAppend { range }
            | Command::Hold { range }
            | Command::HoldAppend { range }
            | Command::Get { range }
            | Command::GetAppend { range }
            | Command::Exchange { range }
            | Command::Group { range, .. }
            | Command::PrintFirstLine { range }
            | Command::DeleteFirstLine { range }
            | Command::Branch { range, .. }
            | Command::Test { range, .. }
            | Command::TestFalse { range, .. } => {
                return range.as_ref().map_or(RangeMatch::End, |(start, end)| {
                    self.check_range_inclusive(state, ranges, start, end)
                });
            }
            Command::Delete { range }
            | Command::Print { range }
            | Command::Change { range, .. } => {
                return self.check_range_inclusive(state, ranges, &range.0, &range.1);
            }
            Command::Insert { address, .. } | Command::Append { address, .. } => {
                self.address_matches_cycle(address, state)
            }
            Command::Quit { address } | Command::QuitWithoutPrint { address } => match address {
                None => true,
                Some(addr) => self.address_matches_cycle(addr, state),
            },
            Command::Label { .. } => true,
            Command::ReadFile { range, .. }
            | Command::WriteFile { range, .. }
            | Command::ReadLine { range, .. }
            | Command::WriteFirstLine { range, .. } => match range {
                None => true,
                Some(addr) => self.address_matches_cycle(addr, state),
            },
            Command::PrintLineNumber { range, .. }
            | Command::PrintFilename { range, .. }
            | Command::ClearPatternSpace { range, .. } => match range {
                None => true,
                Some(addr) => self.address_matches_cycle(addr, state),
            },
        };
        RangeMatch::single(matches)
    }

    fn address_matches_cycle(&self, addr: &Address, state: &CycleState) -> bool {
        let total_lines = state.line_iter.total_lines();
        self.sub_engine.matches_address(
            addr,
            &AddressContext {
                line: &state.pattern_space,
                line_number: state.line_num,
                total_lines: Some(total_lines),
                is_last_line: state.line_num == total_lines,
            },
        )
    }

    fn check_range_inclusive(
        &self,
        state: &CycleState,
        ranges: &mut CommandRanges,
        start: &Address,
        end: &Address,
    ) -> RangeMatch {
        // A single address is stored twice. An explicit regex end has its own variant.
        if start == end {
            return RangeMatch::single(self.address_matches_cycle(start, state));
        }

        // A trailing bang negates the selection after both boundaries are evaluated.
        let mut end = end;
        let mut negated = false;
        while let Address::Negated(inner) = end {
            end = inner;
            negated = !negated;
        }
        let selection = self.select_range(state, ranges, start, end);
        if negated {
            RangeMatch::single(selection == RangeMatch::Outside)
        } else {
            selection
        }
    }

    fn select_range(
        &self,
        state: &CycleState,
        ranges: &mut CommandRanges,
        start: &Address,
        end: &Address,
    ) -> RangeMatch {
        let line = state.line_num;
        // Fixed intervals can be evaluated independently on each visit.
        if let Address::LineNumber(start) = *start {
            match end {
                Address::LineNumber(end) => {
                    return RangeMatch::interval(line, start, start.max(*end));
                }
                Address::LastLine => {
                    return RangeMatch::interval(line, start, state.line_iter.total_lines());
                }
                Address::Relative { offset, .. } => {
                    let end = start.saturating_add_signed(*offset);
                    return RangeMatch::interval(line, start.min(end), start.max(end));
                }
                _ => {}
            }
        }

        let single_opening = matches!(start, Address::LineNumber(_) | Address::FirstLine);
        let mut opened_at = match ranges.states.get(ranges.path.as_slice()).copied() {
            Some(RangeState::Finished) => return RangeMatch::Outside,
            Some(RangeState::Open(start_line)) => Some(start_line),
            None => None,
        };

        // A command can be skipped on the exact line where a numeric boundary falls.
        let fixed_end = |start_line: usize| match end {
            Address::LineNumber(end) => Some(*end),
            Address::Relative { offset, .. } => Some(start_line.saturating_add_signed(*offset)),
            _ => None,
        };
        if opened_at.and_then(fixed_end).is_some_and(|end| line > end) {
            if single_opening {
                ranges
                    .states
                    .insert(ranges.path.clone(), RangeState::Finished);
                return RangeMatch::Outside;
            }
            ranges.states.remove(ranges.path.as_slice());
            // GNU sed closes a stepped range on the first visit past a
            // skipped numeric endpoint without testing the start again.
            if matches!(start, Address::Step { .. }) && matches!(end, Address::LineNumber(_)) {
                return RangeMatch::Outside;
            }
            opened_at = None;
        }

        if opened_at.is_none() {
            let opens = match start {
                Address::LineNumber(start) => line >= *start,
                Address::FirstLine => true,
                _ => self.address_matches_cycle(start, state),
            };
            if !opens {
                return RangeMatch::Outside;
            }
        }

        let closes = match end {
            Address::Pattern(_) | Address::RangeEndPattern(_) | Address::Regex { .. } => {
                (opened_at.is_some_and(|start_line| line > start_line)
                    || matches!(start, Address::FirstLine))
                    && self.address_matches_cycle(end, state)
            }
            _ => fixed_end(opened_at.unwrap_or(line))
                .map_or_else(|| self.address_matches_cycle(end, state), |end| line >= end),
        };
        if closes {
            if single_opening {
                ranges
                    .states
                    .insert(ranges.path.clone(), RangeState::Finished);
            } else {
                ranges.states.remove(ranges.path.as_slice());
            }
            return RangeMatch::End;
        }
        if opened_at.is_none() {
            ranges
                .states
                .insert(ranges.path.clone(), RangeState::Open(line));
        }
        RangeMatch::Inside
    }

    fn apply_command_to_cycle(
        &mut self,
        cmd: &Command,
        state: &mut CycleState,
        ranges: &mut CommandRanges,
        selection: RangeMatch,
        output_kinds: &mut Vec<CycleOutput>,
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
            } => self.apply_substitution_cycle(state, pattern, replacement, flags, output_kinds),
            Command::Insert { text, .. } => {
                output_kinds.push(CycleOutput::Insert);
                state.output_lines.push(text.clone());
                Ok(CycleResult::Continue)
            }
            Command::Append { text, .. } => {
                state.appended_after.push(text.clone());
                Ok(CycleResult::Continue)
            }
            Command::Change { text, range } => {
                ranges.discards_pattern = true;
                if selection == RangeMatch::End {
                    output_kinds.push(CycleOutput::Change {
                        report_source: negated_step_end(range).is_some(),
                    });
                    state.output_lines.push(text.clone());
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
            Command::Quit { .. } => {
                ranges.effects.quit = true;
                ranges.flush_on_quit = true;
                Ok(CycleResult::Quit(0))
            }
            Command::QuitWithoutPrint { .. } => {
                ranges.effects.quit = true;
                ranges.effects.edited |= pattern_changed(state, ranges.pattern_start);
                state.deleted = true;
                ranges.discards_pattern = true;
                state.appended_after.clear();
                Ok(CycleResult::Quit(0))
            }
            Command::Label { .. } => Ok(CycleResult::Continue),
            Command::Branch { label, .. } => match label {
                Some(name) => {
                    if let Some(&pc) = self.label_registry.get(name) {
                        Ok(CycleResult::Branch(pc))
                    } else {
                        anyhow::bail!("Undefined label: {}", name)
                    }
                }
                None => Ok(CycleResult::Branch(self.commands.len())),
            },
            Command::Test { label, .. } => {
                if state.substitution_made {
                    match label {
                        Some(name) => {
                            if let Some(&pc) = self.label_registry.get(name) {
                                Ok(CycleResult::Branch(pc))
                            } else {
                                anyhow::bail!("Undefined label: {}", name)
                            }
                        }
                        None => Ok(CycleResult::Branch(self.commands.len())),
                    }
                } else {
                    Ok(CycleResult::Continue)
                }
            }
            Command::TestFalse { label, .. } => {
                if !state.substitution_made {
                    match label {
                        Some(name) => {
                            if let Some(&pc) = self.label_registry.get(name) {
                                Ok(CycleResult::Branch(pc))
                            } else {
                                anyhow::bail!("Undefined label: {}", name)
                            }
                        }
                        None => Ok(CycleResult::Branch(self.commands.len())),
                    }
                } else {
                    Ok(CycleResult::Continue)
                }
            }
            Command::Group { commands, .. } => {
                for (index, inner) in commands.iter().enumerate() {
                    ranges.path.push(index);
                    let selection = self.select_command(inner, state, ranges);
                    self.sub_engine.check_search()?;
                    let result = if selection == RangeMatch::Outside {
                        CycleResult::Continue
                    } else {
                        self.apply_command_to_cycle(inner, state, ranges, selection, output_kinds)?
                    };
                    ranges.path.pop();
                    if result != CycleResult::Continue {
                        return Ok(result);
                    }
                }
                Ok(CycleResult::Continue)
            }
            Command::WriteFile { filename, .. } | Command::WriteFirstLine { filename, .. } => {
                if self.dry_run {
                    return Ok(CycleResult::Continue);
                }
                let text = if matches!(cmd, Command::WriteFirstLine { .. }) {
                    state.pattern_space.lines().next().unwrap_or("")
                } else {
                    &state.pattern_space
                };
                let writer = match self.write_handles.entry(filename.clone()) {
                    std::collections::hash_map::Entry::Occupied(entry) => entry.into_mut(),
                    std::collections::hash_map::Entry::Vacant(entry) => entry.insert(
                        BufWriter::new(path_policy::open_output(Path::new(filename), true)?),
                    ),
                };
                if self.sub_engine.byte_mode() {
                    writer.write_all(&sed_regex::bytes(text))?;
                    writer.write_all(b"\n")?;
                } else {
                    writeln!(writer, "{text}")?;
                }
                writer.flush()?;
                Ok(CycleResult::Continue)
            }
            Command::ReadFile { filename, .. } => {
                let content = self.read_input(path_policy::open_input(Path::new(filename))?)?;
                for line in content.lines() {
                    state.appended_after.push(line.to_string());
                }
                Ok(CycleResult::Continue)
            }
            Command::ReadLine { filename, .. } => {
                let content = self.read_input(path_policy::open_input(Path::new(filename))?)?;
                let pos = self.read_positions.entry(filename.clone()).or_insert(0);
                let lines: Vec<&str> = content.lines().collect();
                if let Some(line) = lines.get(*pos) {
                    state.pattern_space.push('\n');
                    state.pattern_space.push_str(line);
                    *pos += 1;
                }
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
        output_kinds.extend(state.appended_after.iter().map(|_| CycleOutput::Insert));
        let pattern_end = state.output_lines.len();
        state.output_lines.append(&mut state.appended_after);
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
            Ok(CycleResult::Continue)
        } else {
            state.deleted = true;
            Ok(CycleResult::Quit(0))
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
            output_kinds.extend(state.appended_after.iter().map(|_| CycleOutput::Insert));
            state.output_lines.append(&mut state.appended_after);
            state.pattern_space.push('\n');
            state
                .pattern_origins
                .append(state.pattern_space.len(), &Origins::input(state.line_num));
            state.pattern_space.push_str(&next);
            state.pattern_terminated = state.line_iter.terminated();
            state.line_num += 1;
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
            Ok(CycleResult::Quit(0))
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
    ) -> Result<CycleResult> {
        let (result, matched) = self.sub_engine.apply_with_origins(
            &state.pattern_space,
            pattern,
            replacement,
            flags,
            &mut state.pattern_origins,
        )?;

        if matched {
            state.pattern_space = result;
            state.substitution_made = true;
            if flags.print {
                output_kinds.push(CycleOutput::Print(state.pattern_terminated));
                state.emit_pattern(false);
            }
        }
        Ok(CycleResult::Continue)
    }
}
