use crate::command::{Address, Command, SubstitutionFlags};
use crate::file_processor::common::{
    AddressContext, ChangeType, FileDiff, LineChange, SubstitutionEngine, matches_address,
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

    /// Output from print commands (p, P) and automatic output
    pub output_lines: Vec<String>,

    /// Output from commands that print to stdout but not to the output stream (=, F)
    pub side_effects: Vec<String>,

    /// Text to be inserted BEFORE the pattern space (i command)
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
    Print,
    PrintFirstLine,
}

#[derive(Default)]
struct CommandRanges {
    path: Vec<usize>,
    states: HashMap<Vec<usize>, RangeState>,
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
        self.sub_engine.validate_patterns(&self.commands)?;

        let original_lines: Vec<String> = content.lines().map(|s| s.to_string()).collect();
        let filename = file_path.to_string_lossy();
        let modified_lines = self.apply_cycles(original_lines.clone(), Some(&filename))?;

        let changes = self.generate_line_changes(&original_lines, &modified_lines);
        let all_lines = self.generate_diff_lines(&original_lines, &modified_lines);

        Ok(FileDiff {
            file_path: filename.into_owned(),
            changes,
            all_lines,
            printed_lines: self.printed_lines.clone(),
            is_streaming: false,
        })
    }

    fn generate_line_changes(&self, original: &[String], modified: &[String]) -> Vec<LineChange> {
        use similar::{ChangeTag, TextDiff};

        let mut old_text = original.join("\n");
        if !old_text.is_empty() {
            old_text.push('\n');
        }
        let mut new_text = modified.join("\n");
        if !new_text.is_empty() {
            new_text.push('\n');
        }
        let diff = TextDiff::from_lines(&old_text, &new_text);

        let mut deletions = HashMap::new();
        let mut insertions = HashMap::new();
        let mut all_changes = Vec::new();

        for change in diff.iter_all_changes() {
            match change.tag() {
                ChangeTag::Delete => {
                    let line_num = change.old_index().unwrap_or(0) + 1;
                    deletions.insert(line_num, change.value().trim_end_matches('\n').to_string());
                    all_changes.push((line_num, ChangeType::Deleted));
                }
                ChangeTag::Insert => {
                    let line_num = change.new_index().unwrap_or(0) + 1;
                    insertions.insert(line_num, change.value().trim_end_matches('\n').to_string());
                    all_changes.push((line_num, ChangeType::Added));
                }
                ChangeTag::Equal => {}
            }
        }

        let mut changes = Vec::new();
        let mut handled_inserts = std::collections::HashSet::new();
        let mut handled_deletes = std::collections::HashSet::new();

        for &(line_num, ref ct) in &all_changes {
            if *ct == ChangeType::Deleted && !handled_deletes.contains(&line_num) {
                if let Some(new_content) = insertions.get(&line_num) {
                    changes.push(LineChange {
                        line_number: line_num,
                        change_type: ChangeType::Modified,
                        content: new_content.clone(),
                        old_content: Some(deletions.get(&line_num).unwrap().clone()),
                    });
                    handled_deletes.insert(line_num);
                    handled_inserts.insert(line_num);
                } else {
                    changes.push(LineChange {
                        line_number: line_num,
                        change_type: ChangeType::Deleted,
                        content: deletions.get(&line_num).unwrap().clone(),
                        old_content: None,
                    });
                    handled_deletes.insert(line_num);
                }
            } else if *ct == ChangeType::Added && !handled_inserts.contains(&line_num) {
                changes.push(LineChange {
                    line_number: line_num,
                    change_type: ChangeType::Added,
                    content: insertions.get(&line_num).unwrap().clone(),
                    old_content: None,
                });
                handled_inserts.insert(line_num);
            }
        }

        changes
    }

    fn generate_diff_lines(
        &self,
        original: &[String],
        modified: &[String],
    ) -> Vec<(usize, String, ChangeType)> {
        use similar::{ChangeTag, TextDiff};

        let mut old_text = original.join("\n");
        if !old_text.is_empty() {
            old_text.push('\n');
        }
        let mut new_text = modified.join("\n");
        if !new_text.is_empty() {
            new_text.push('\n');
        }
        let diff = TextDiff::from_lines(&old_text, &new_text);

        let mut deletions = HashMap::new();
        let mut insertions = HashMap::new();
        let mut diff_items = Vec::new();

        for change in diff.iter_all_changes() {
            match change.tag() {
                ChangeTag::Equal => {
                    diff_items.push((
                        change.old_index().unwrap_or(0) + 1,
                        change.value().trim_end_matches('\n').to_string(),
                        ChangeType::Unchanged,
                    ));
                }
                ChangeTag::Delete => {
                    let line_num = change.old_index().unwrap_or(0) + 1;
                    deletions.insert(line_num, change.value().trim_end_matches('\n').to_string());
                    diff_items.push((line_num, String::new(), ChangeType::Deleted));
                }
                ChangeTag::Insert => {
                    let line_num = change.new_index().unwrap_or(0) + 1;
                    insertions.insert(line_num, change.value().trim_end_matches('\n').to_string());
                    diff_items.push((line_num, String::new(), ChangeType::Added));
                }
            }
        }

        let mut result = Vec::new();
        let mut handled_inserts = std::collections::HashSet::new();
        let mut handled_deletes = std::collections::HashSet::new();

        for (line_num, _, ct) in diff_items {
            match ct {
                ChangeType::Unchanged => {
                    if let Some(content) = original.get(line_num - 1) {
                        result.push((line_num, content.clone(), ChangeType::Unchanged));
                    }
                }
                ChangeType::Deleted if !handled_deletes.contains(&line_num) => {
                    if let Some(new_content) = insertions.get(&line_num) {
                        result.push((line_num, new_content.clone(), ChangeType::Modified));
                        handled_deletes.insert(line_num);
                        handled_inserts.insert(line_num);
                    } else {
                        result.push((
                            line_num,
                            deletions.get(&line_num).unwrap().clone(),
                            ChangeType::Deleted,
                        ));
                        handled_deletes.insert(line_num);
                    }
                }
                ChangeType::Added if !handled_inserts.contains(&line_num) => {
                    result.push((
                        line_num,
                        insertions.get(&line_num).unwrap().clone(),
                        ChangeType::Added,
                    ));
                    handled_inserts.insert(line_num);
                }
                _ => {}
            }
        }
        result
    }

    pub fn apply_to_file(&mut self, file_path: &Path) -> Result<usize> {
        let content = std::io::read_to_string(path_policy::open_input(file_path)?)
            .with_context(|| format!("Failed to read file: {}", file_path.display()))?;
        self.sub_engine.validate_patterns(&self.commands)?;

        let lines: Vec<String> = content.lines().map(|s| s.to_string()).collect();
        let result_lines = self.apply_cycles(lines, Some(&file_path.to_string_lossy()))?;

        if self.dry_run {
            return Ok(result_lines.len());
        }
        let new_content = result_lines.join("\n") + "\n";
        path_policy::open_output(file_path, false)?
            .write_all(new_content.as_bytes())
            .with_context(|| format!("Failed to write file: {}", file_path.display()))?;

        Ok(result_lines.len())
    }

    pub fn apply_cycle_based(&mut self, lines: Vec<String>) -> Result<Vec<String>> {
        self.apply_cycles(lines, None)
    }

    fn apply_cycles(&mut self, lines: Vec<String>, filename: Option<&str>) -> Result<Vec<String>> {
        path_policy::validate_script(&self.commands)?;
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
        let mut filename_indices = Vec::new();
        let mut reported_filename = false;

        'cycles: while let Some(line) = state.line_iter.current_line() {
            state.pattern_space = line;
            state.line_num += 1;
            state.substitution_made = false;
            state.deleted = false;
            state.inserted_before.clear();
            state.appended_after.clear();
            state.output_lines.clear();
            state.side_effects.clear();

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
                    &mut filename_indices,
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
                        for text in state.inserted_before.drain(..) {
                            full_output.push(text);
                        }
                        if !state.deleted {
                            if !self.no_default_output {
                                full_output.push(std::mem::take(&mut state.pattern_space));
                            } else if filename.is_some() {
                                suppressed_lines.push(std::mem::take(&mut state.pattern_space));
                            }
                        }
                        for text in state.appended_after.drain(..) {
                            full_output.push(text);
                        }
                        self.collect_cycle_output(
                            &mut state,
                            &mut output_kinds,
                            &mut full_output,
                            include_prints_in_output,
                        );
                        reported_filename |= self.collect_side_effects(
                            &mut state,
                            &mut full_output,
                            &mut filename_indices,
                            filename.is_some(),
                        );
                        break 'cycles;
                    }
                }
            }

            for text in state.inserted_before.drain(..) {
                full_output.push(text);
            }

            reported_filename |= self.collect_side_effects(
                &mut state,
                &mut full_output,
                &mut filename_indices,
                filename.is_some(),
            );

            self.collect_cycle_output(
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

            for text in state.appended_after.drain(..) {
                full_output.push(text);
            }
        }

        self.hold_space = state.hold_space.clone();
        // A filename report must not turn a no-op into a rewrite under -n.
        if reported_filename && full_output.is_empty() && suppressed_lines == state.line_iter.lines
        {
            return Ok(suppressed_lines);
        }
        Ok(full_output)
    }

    fn collect_side_effects(
        &mut self,
        state: &mut CycleState,
        full_output: &mut Vec<String>,
        filename_indices: &mut Vec<usize>,
        file_input: bool,
    ) -> bool {
        let reported_filename = file_input && !filename_indices.is_empty();
        let mut indices = filename_indices.drain(..).peekable();
        for (index, text) in state.side_effects.drain(..).enumerate() {
            if indices.next_if_eq(&index).is_some() && file_input {
                self.printed_lines.push(text);
            } else {
                self.printed_lines.push(text.clone());
                full_output.push(text);
            }
        }
        reported_filename
    }

    fn collect_cycle_output(
        &mut self,
        state: &mut CycleState,
        output_kinds: &mut Vec<CycleOutput>,
        full_output: &mut Vec<String>,
        include_prints_in_output: bool,
    ) {
        for (text, kind) in state.output_lines.drain(..).zip(output_kinds.drain(..)) {
            if matches!(kind, CycleOutput::Default) {
                full_output.push(text);
            } else if matches!(kind, CycleOutput::Print)
                && !include_prints_in_output
                && !self.no_default_output
            {
                self.printed_lines.push(text);
            } else {
                self.printed_lines.push(text.clone());
                full_output.push(text);
            }
        }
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
        filename_indices: &mut Vec<usize>,
    ) -> Result<CycleResult> {
        match cmd {
            Command::Next { .. } => self.apply_next_cycle(state, output_kinds),
            Command::NextAppend { .. } => self.apply_next_append_cycle(state, output_kinds),
            Command::PrintFirstLine { .. } => {
                self.apply_print_first_line_cycle(state, output_kinds)
            }
            Command::DeleteFirstLine { .. } => self.apply_delete_first_line_cycle(state),
            Command::Delete { .. } => Ok(CycleResult::DeleteLine),
            Command::Print { .. } => {
                output_kinds.push(CycleOutput::Print);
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
                state.inserted_before.push(text.clone());
                Ok(CycleResult::Continue)
            }
            Command::Append { text, .. } => {
                state.appended_after.push(text.clone());
                Ok(CycleResult::Continue)
            }
            Command::Change { text, .. } => {
                if selection == RangeMatch::End {
                    state.inserted_before.push(text.clone());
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
                if !state.pattern_space.is_empty() {
                    state.pattern_space.push('\n');
                }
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
                        self.apply_command_to_cycle(
                            inner,
                            state,
                            ranges,
                            selection,
                            output_kinds,
                            filename_indices,
                        )?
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
                state.side_effects.push(state.line_num.to_string());
                Ok(CycleResult::Continue)
            }
            Command::PrintFilename { .. } => {
                filename_indices.push(state.side_effects.len());
                state.side_effects.push(state.current_filename.clone());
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
        output_kinds: &mut Vec<CycleOutput>,
    ) -> Result<CycleResult> {
        if !self.no_default_output {
            output_kinds.push(CycleOutput::Default);
            state.output_lines.push(state.pattern_space.clone());
        }
        if let Some(next) = state.line_iter.read_next() {
            state.pattern_space = next;
            state.line_num += 1;
            Ok(CycleResult::Continue)
        } else {
            Ok(CycleResult::DeleteLine)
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
            Ok(CycleResult::DeleteLine)
        }
    }

    fn apply_print_first_line_cycle(
        &mut self,
        state: &mut CycleState,
        output_kinds: &mut Vec<CycleOutput>,
    ) -> Result<CycleResult> {
        if let Some(line) = state.pattern_space.lines().next() {
            output_kinds.push(CycleOutput::PrintFirstLine);
            state.output_lines.push(line.to_string());
        }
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
                output_kinds.push(CycleOutput::Print);
                state.output_lines.push(state.pattern_space.clone());
            }
        }
        Ok(CycleResult::Continue)
    }
}
