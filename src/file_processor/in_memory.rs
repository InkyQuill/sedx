use crate::command::{Address, Command, SubstitutionFlags};
use crate::file_processor::common::{
    AddressContext, ChangeType, FileDiff, LineChange, PatternEdit, SelectedPrefix,
    SubstitutionEngine, contains_input_read, diff_line_changes, matches_address, negated_step_end,
    original_line_text, output_line_text, rewrite_diff_input, source_line_content,
    tracks_quiet_selection,
};
use crate::path_policy;
use anyhow::{Context, Result};
use std::collections::HashMap;
use std::io::{BufWriter, Write};
use std::path::Path;

/// Iterator for input lines with lookahead support
/// Required for n and N commands that need to read ahead
#[derive(Clone)]
pub struct LineIterator {
    lines: Vec<String>,
    current: usize,
}

impl LineIterator {
    pub fn new(lines: Vec<String>) -> Self {
        Self { lines, current: 0 }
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
    Default,
    Insert,
    Change { report_source: bool },
    Print(usize),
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
    completed_patterns: Vec<(usize, usize)>,
}

// A successful n can finish more than one pattern within a single cycle.
fn record_selected_patterns(
    edits: &mut Vec<PatternEdit>,
    ranges: &CommandRanges,
    input: std::ops::Range<usize>,
    mut output: usize,
    lines: &[String],
    kinds: &[CycleOutput],
) -> bool {
    let mut input_start = input.start;
    let mut event_start = 0;
    let completed = ranges.completed_patterns.iter().copied();
    let discarded_with_selection = ranges.discards_pattern
        && kinds[ranges.output_start..]
            .iter()
            .any(|kind| matches!(kind, CycleOutput::Print(_)));
    let last =
        (!ranges.discards_pattern || discarded_with_selection).then_some((input.end, lines.len()));
    for (input_end, event_end) in completed.chain(last) {
        let output_start = output;
        let mut prefixes = Vec::new();
        let mut replacement = None;
        let mut report_replacement_source = false;
        for (line, kind) in lines[event_start..event_end]
            .iter()
            .zip(&kinds[event_start..event_end])
        {
            if matches!(kind, CycleOutput::Filename | CycleOutput::LineNumber) {
                continue;
            }
            let count = line.split('\n').count();
            if let CycleOutput::Print(read_end) = *kind {
                prefixes.push(SelectedPrefix {
                    output_start: output,
                    input_count: count.min(read_end - input_start),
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
        event_start = event_end;
        input_start = input_end;
    }
    discarded_with_selection
}

fn diff_around_pattern_edits(
    content: &str,
    original: &[String],
    rewritten: &[String],
    edits: &[PatternEdit],
) -> Vec<LineChange> {
    let selected_bytes = edits.iter().any(|edit| edit.selection.is_some()).then(|| {
        (
            content.split_inclusive('\n').collect::<Vec<_>>(),
            lines_as_diff_text(rewritten),
        )
    });
    let selected_lines = selected_bytes
        .as_ref()
        .map(|(input, output)| (input, output.split_inclusive('\n').collect::<Vec<_>>()));
    let rewritten: Vec<_> = rewritten.iter().flat_map(|line| line.split('\n')).collect();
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
        let old_text = lines_as_diff_text(&original[input_end..edit.input.start]);
        let mut new_text = rewritten[output_end..edit.output.start].join("\n");
        if output_end < edit.output.start {
            new_text.push('\n');
        }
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
        let new = &rewritten[edit.output.clone()];
        if edit.selection.is_some()
            && let Some((input, output)) = &selected_lines
        {
            changes.extend(edit.selected_changes(
                &input[edit.input.clone()],
                &output[edit.output.clone()],
                true,
                |line| original_line_text(line.as_bytes()),
                |line| output_line_text(line.as_bytes()),
            ));
        } else if old.iter().map(String::as_str).ne(new.iter().copied())
            || edit.report_replacement_source
                && edit.input.end == original.len()
                && !content.ends_with('\n')
        {
            changes.extend(edit.changes(
                old.iter().cloned(),
                new.iter().map(|line| (*line).to_owned()),
            ));
        }
        input_end = edit.input.end;
        output_end = edit.output.end;
    }
    changes
}

pub struct FileProcessor {
    commands: Vec<Command>,
    printed_lines: Vec<String>,
    hold_space: String,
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

fn lines_as_diff_text(lines: &[String]) -> String {
    let mut text = lines.join("\n");
    if !lines.is_empty() {
        text.push('\n');
    }
    text
}

fn preserves_substitution_cycles(commands: &[Command]) -> bool {
    commands.iter().all(|command| match command {
        Command::Substitution { .. } | Command::Print { .. } => true,
        Command::Group { commands, .. } => preserves_substitution_cycles(commands),
        _ => false,
    })
}

fn diff_substitution_cycles(input: &str, rewritten: &[String]) -> Vec<LineChange> {
    let mut changes = Vec::new();
    let mut output_line = 1;
    for (input_line, new) in input.split_inclusive('\n').zip(rewritten) {
        let old = source_line_content(input_line);
        if new.contains('\n') {
            let new_text = lines_as_diff_text(std::slice::from_ref(new));
            let old_text = rewrite_diff_input(input_line, &new_text);
            changes.extend(
                diff_line_changes(&old_text, &new_text, true)
                    .into_iter()
                    .map(|mut change| {
                        change.line_number += output_line - 1;
                        change
                    }),
            );
            output_line += new.split('\n').count();
        } else {
            let (change_type, old_content) =
                if old == new || input_line.strip_suffix('\n') == Some(new) {
                    (ChangeType::Unchanged, None)
                } else {
                    (ChangeType::Modified, Some(old.to_owned()))
                };
            changes.push(LineChange {
                line_number: output_line,
                change_type,
                content: new.clone(),
                old_content,
            });
            output_line += 1;
        }
    }
    changes
}

impl FileProcessor {
    pub fn with_regex_flavor(
        commands: Vec<Command>,
        regex_flavor: crate::cli::RegexFlavor,
    ) -> Self {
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
            no_default_output: false,
            label_registry,
            dry_run: false,
            write_handles: HashMap::new(),
            read_positions: HashMap::new(),
            sub_engine: SubstitutionEngine::new(regex_flavor),
        }
    }

    pub fn set_dry_run(&mut self, dry_run: bool) {
        self.dry_run = dry_run;
    }

    pub fn set_no_default_output(&mut self, no_output: bool) {
        self.no_default_output = no_output;
    }

    pub fn process_file_with_context(&mut self, file_path: &Path) -> Result<FileDiff> {
        let content = std::io::read_to_string(path_policy::open_input(file_path)?)
            .with_context(|| format!("Failed to read file: {}", file_path.display()))?;

        let original_lines: Vec<String> = content.lines().map(|s| s.to_string()).collect();
        let filename = file_path.to_string_lossy();
        let mut edits = Vec::new();
        let modified_lines =
            self.apply_cycles(original_lines.clone(), Some(&filename), Some(&mut edits))?;

        let mut diff = if !edits.is_empty() {
            diff_around_pattern_edits(&content, &original_lines, &modified_lines, &edits)
        } else if !self.no_default_output && preserves_substitution_cycles(&self.commands) {
            // These scripts emit exactly one pattern space for each input line.
            diff_substitution_cycles(&content, &modified_lines)
        } else {
            let new_text = lines_as_diff_text(&modified_lines);
            let old_text = rewrite_diff_input(&content, &new_text);
            diff_line_changes(&old_text, &new_text, true)
        };
        // A quiet rewrite can select every line while still changing its
        // endings. Report those bytes so apply can commit the preview.
        if self.no_default_output
            && !edits.is_empty()
            && diff
                .iter()
                .all(|line| line.change_type == ChangeType::Unchanged)
            && content != lines_as_diff_text(&modified_lines)
        {
            diff = content
                .split_inclusive('\n')
                .zip(&original_lines)
                .enumerate()
                .map(|(index, (raw, original))| {
                    let changed = !raw.ends_with('\n') || raw.ends_with("\r\n");
                    LineChange {
                        line_number: index + 1,
                        change_type: if changed {
                            ChangeType::Modified
                        } else {
                            ChangeType::Unchanged
                        },
                        content: original.clone(),
                        old_content: changed.then(|| original.clone()),
                    }
                })
                .collect();
        }
        let changes = diff
            .iter()
            .filter(|line| line.change_type != ChangeType::Unchanged)
            .cloned()
            .collect();
        let all_lines = diff
            .into_iter()
            .map(|line| (line.line_number, line.content, line.change_type))
            .collect();

        Ok(FileDiff {
            file_path: filename.into_owned(),
            changes,
            all_lines,
            printed_lines: self.printed_lines.clone(),
            is_streaming: false,
        })
    }

    pub fn apply_to_file(&mut self, file_path: &Path) -> Result<usize> {
        let content = std::io::read_to_string(path_policy::open_input(file_path)?)
            .with_context(|| format!("Failed to read file: {}", file_path.display()))?;

        let lines: Vec<String> = content.lines().map(|s| s.to_string()).collect();
        let result_lines = self.apply_cycles(lines, Some(&file_path.to_string_lossy()), None)?;

        if self.dry_run {
            return Ok(result_lines.len());
        }
        let new_content = lines_as_diff_text(&result_lines);
        path_policy::open_output(file_path, false)?
            .write_all(new_content.as_bytes())
            .with_context(|| format!("Failed to write file: {}", file_path.display()))?;

        Ok(result_lines.len())
    }

    pub fn apply_cycle_based(&mut self, lines: Vec<String>) -> Result<Vec<String>> {
        self.apply_cycles(lines, None, None)
    }

    fn apply_cycles(
        &mut self,
        lines: Vec<String>,
        filename: Option<&str>,
        mut edits: Option<&mut Vec<PatternEdit>>,
    ) -> Result<Vec<String>> {
        path_policy::validate_script(&self.commands)?;
        self.sub_engine.validate_patterns(&self.commands)?;
        let commands = self.commands.clone();
        let mut state = CycleState::new(
            self.hold_space.clone(),
            lines,
            filename.unwrap_or("(stdin)").to_owned(),
        );
        let mut ranges = CommandRanges::default();
        let mut full_output = Vec::new();
        let include_prints_in_output = filename.is_none();
        // Keep the origin of each output line in command order.
        let mut output_kinds = Vec::new();
        let mut suppressed_lines = Vec::new();
        let mut reported_filename = false;
        let mut output_count = 0;
        let track_selection =
            edits.is_some() && self.no_default_output && tracks_quiet_selection(&commands);

        while let Some(line) = state.line_iter.current_line() {
            let cycle_output_start = full_output.len();
            let cycle_input_start = state.line_num;
            ranges.pattern_start = state.line_num;
            ranges.output_start = 0;
            ranges.discards_pattern = false;
            ranges.completed_patterns.clear();
            let mut quit = false;
            state.pattern_space = line;
            state.line_num += 1;
            state.substitution_made = false;
            state.deleted = false;
            state.appended_after.clear();
            state.output_lines.clear();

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
            reported_filename |= self.collect_cycle_output(
                &mut state,
                &mut output_kinds,
                &mut full_output,
                include_prints_in_output,
            );

            if !state.deleted {
                if !self.no_default_output {
                    full_output.push(std::mem::take(&mut state.pattern_space));
                } else if filename.is_some() {
                    suppressed_lines.push(std::mem::take(&mut state.pattern_space));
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
                        .map(|line| line.split('\n').count())
                        .sum::<usize>();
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

            full_output.append(&mut state.appended_after);
            if quit {
                break;
            }
        }

        self.hold_space = state.hold_space.clone();
        // A filename report must not turn a no-op into a rewrite under -n.
        if reported_filename
            && !contains_input_read(&commands)
            && full_output.is_empty()
            && suppressed_lines == state.line_iter.lines
        {
            if let Some(edits) = edits {
                edits.clear();
            }
            return Ok(suppressed_lines);
        }
        Ok(full_output)
    }

    fn writes_cycle_output(&self, kind: CycleOutput, stdin: bool) -> bool {
        matches!(
            kind,
            CycleOutput::Default | CycleOutput::Insert | CycleOutput::Change { .. }
        ) || stdin
            || matches!(kind, CycleOutput::Print(_)) && self.no_default_output
    }

    fn collect_cycle_output(
        &mut self,
        state: &mut CycleState,
        output_kinds: &mut Vec<CycleOutput>,
        full_output: &mut Vec<String>,
        stdin: bool,
    ) -> bool {
        let mut reported_filename = false;
        for (text, kind) in state.output_lines.drain(..).zip(output_kinds.drain(..)) {
            match kind {
                CycleOutput::Default | CycleOutput::Insert | CycleOutput::Change { .. } => {
                    full_output.push(text)
                }
                _ => {
                    if self.writes_cycle_output(kind, stdin) {
                        full_output.push(text.clone());
                    }
                    reported_filename |= !stdin && matches!(kind, CycleOutput::Filename);
                    self.printed_lines.push(text);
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
        matches_address(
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
            Address::Pattern(_) | Address::RangeEndPattern(_) => {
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
            Command::NextAppend { .. } => self.apply_next_append_cycle(state, output_kinds),
            Command::PrintFirstLine { .. } => {
                self.apply_print_first_line_cycle(state, output_kinds)
            }
            Command::DeleteFirstLine { .. } => self.apply_delete_first_line_cycle(state),
            Command::Delete { .. } => {
                ranges.discards_pattern = true;
                Ok(CycleResult::DeleteLine)
            }
            Command::Print { .. } => {
                output_kinds.push(CycleOutput::Print(state.line_num));
                state.output_lines.push(state.pattern_space.clone());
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
                state.hold_space = state.pattern_space.clone();
                Ok(CycleResult::Continue)
            }
            Command::HoldAppend { .. } => {
                if !state.hold_space.is_empty() {
                    state.hold_space.push('\n');
                }
                state.hold_space.push_str(&state.pattern_space);
                Ok(CycleResult::Continue)
            }
            Command::Get { .. } => {
                state.pattern_space = state.hold_space.clone();
                Ok(CycleResult::Continue)
            }
            Command::GetAppend { .. } => {
                state.pattern_space.push('\n');
                state.pattern_space.push_str(&state.hold_space);
                Ok(CycleResult::Continue)
            }
            Command::Exchange { .. } => {
                std::mem::swap(&mut state.pattern_space, &mut state.hold_space);
                Ok(CycleResult::Continue)
            }
            Command::Quit { .. } => Ok(CycleResult::Quit(0)),
            Command::QuitWithoutPrint { .. } => {
                state.deleted = true;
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
                writeln!(writer, "{text}")?;
                writer.flush()?;
                Ok(CycleResult::Continue)
            }
            Command::ReadFile { filename, .. } => {
                let content =
                    std::io::read_to_string(path_policy::open_input(Path::new(filename))?)?;
                for line in content.lines() {
                    state.appended_after.push(line.to_string());
                }
                Ok(CycleResult::Continue)
            }
            Command::ReadLine { filename, .. } => {
                let content =
                    std::io::read_to_string(path_policy::open_input(Path::new(filename))?)?;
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
        if !self.no_default_output {
            output_kinds.push(CycleOutput::Default);
            state.output_lines.push(state.pattern_space.clone());
        }
        output_kinds.extend(state.appended_after.iter().map(|_| CycleOutput::Insert));
        state.output_lines.append(&mut state.appended_after);
        if let Some(next) = state.line_iter.read_next() {
            if self.no_default_output {
                ranges
                    .completed_patterns
                    .push((state.line_num, state.output_lines.len()));
            }
            ranges.pattern_start = state.line_num;
            ranges.output_start = state.output_lines.len();
            state.pattern_space = next;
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
        output_kinds: &mut Vec<CycleOutput>,
    ) -> Result<CycleResult> {
        if let Some(next) = state.line_iter.read_next() {
            state.pattern_space.push('\n');
            state.pattern_space.push_str(&next);
            state.line_num += 1;
            Ok(CycleResult::Continue)
        } else {
            if !self.no_default_output {
                output_kinds.push(CycleOutput::Default);
                state.output_lines.push(state.pattern_space.clone());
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
        let line = state.pattern_space.lines().next().unwrap_or("");
        output_kinds.push(CycleOutput::Print(state.line_num));
        state.output_lines.push(line.to_owned());
        Ok(CycleResult::Continue)
    }

    fn apply_delete_first_line_cycle(&mut self, state: &mut CycleState) -> Result<CycleResult> {
        if let Some(idx) = state.pattern_space.find('\n') {
            state.pattern_space = state.pattern_space[idx + 1..].to_string();
            Ok(CycleResult::RestartCycle)
        } else {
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
        let original = state.pattern_space.clone();
        let result = self
            .sub_engine
            .apply(&state.pattern_space, pattern, replacement, flags)?;

        if result != original {
            state.pattern_space = result;
            state.substitution_made = true;
            if flags.print {
                output_kinds.push(CycleOutput::Print(state.line_num));
                state.output_lines.push(state.pattern_space.clone());
            }
        }
        Ok(CycleResult::Continue)
    }
}
