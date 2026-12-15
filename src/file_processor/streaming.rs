use crate::cli::RegexFlavor;
use crate::command::{Address, Command};
use crate::file_processor::common::{
    AddressContext, ChangeType, FileDiff, LineChange, MixedRangeKey, MixedRangeState,
    PatternRangeState, SubstitutionEngine, diff_line_changes, matches_address, rewrite_diff_input,
    source_line_content,
};
use crate::path_policy;
use anyhow::{Context, Result};
use regex::Regex;
use std::collections::{HashMap, VecDeque};
use std::fs::File;
use std::io::{self, BufRead, BufReader, BufWriter, Seek, Write};
use std::path::Path;
use tempfile::NamedTempFile;

/// An interactive preview's source snapshot and the exact rewrite it displayed.
pub struct PreparedRewrite {
    original: File,
    rewritten: NamedTempFile,
}

impl PreparedRewrite {
    pub fn verify(&mut self, path: &Path) -> Result<()> {
        self.original.rewind()?;
        let mut original = BufReader::new(&self.original);
        let mut current = BufReader::new(
            path_policy::open_input(path)
                .with_context(|| format!("Cannot recheck {} after preview", path.display()))?,
        );
        loop {
            let before = original.fill_buf()?;
            let now = current.fill_buf()?;
            let count = before.len().min(now.len());
            if before[..count] != now[..count] || count == 0 && before.len() != now.len() {
                anyhow::bail!("{} changed after preview. Run sedx again.", path.display());
            }
            if count == 0 {
                return Ok(());
            }
            original.consume(count);
            current.consume(count);
        }
    }

    pub fn apply(mut self, path: &Path) -> Result<()> {
        self.verify(path)?;
        persist_rewrite(self.rewritten, path)
    }
}

fn persist_rewrite(file: NamedTempFile, path: &Path) -> Result<()> {
    let metadata =
        path_policy::validate_operand(path)?.context("Rewrite destination disappeared")?;
    file.as_file().set_permissions(metadata.permissions())?;
    file.persist(path)
        .with_context(|| format!("Failed to persist temp file to {}", path.display()))?;
    Ok(())
}

// Keep output positions independent of the input addresses used by commands.
struct OutputWriter<W> {
    inner: W,
    next_line: Option<usize>,
}

struct PatternPosition<'a> {
    original_bytes: &'a str,
    input_end: usize,
    output_start: Option<usize>,
}

fn read_source_line(reader: &mut impl BufRead) -> Option<io::Result<String>> {
    let mut line = String::new();
    match reader.read_line(&mut line) {
        Ok(0) => None,
        Ok(_) => Some(Ok(line)),
        Err(error) => Some(Err(error)),
    }
}

fn change_report_line(range: &(Address, Address), input_line: usize, output_line: usize) -> usize {
    // Range changes report their closing input line alongside the deleted input lines.
    if range.0 == range.1 {
        output_line
    } else {
        input_line
    }
}

impl<W: Write> Write for OutputWriter<W> {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        let written = self.inner.write(buf)?;
        if let Some(next_line) = &mut self.next_line {
            *next_line += buf[..written].iter().filter(|&&byte| byte == b'\n').count();
        }
        Ok(written)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.inner.flush()
    }
}

fn write_appended_lines(
    writer: &mut OutputWriter<impl Write>,
    changes: &mut Vec<LineChange>,
    appended_after: &mut Vec<&str>,
) -> Result<()> {
    for text in appended_after.drain(..) {
        let append_line = writer.next_line;
        writeln!(writer, "{text}").context("Failed to write appended line")?;
        if let Some(line_number) = append_line {
            changes.push(LineChange {
                line_number,
                change_type: ChangeType::Added,
                content: text.to_owned(),
                old_content: None,
            });
        }
    }
    Ok(())
}

fn flatten_group<'a>(commands: &'a [Command], entries: &mut Vec<(&'a Command, usize)>) {
    for command in commands {
        let index = entries.len();
        entries.push((command, 0));
        if let Command::Group { commands, .. } = command {
            flatten_group(commands, entries);
        }
        entries[index].1 = entries.len();
    }
}

fn has_stepped_change(commands: &[Command]) -> bool {
    commands.iter().any(|command| match command {
        Command::Change { range, .. } => is_bounded_step(range),
        Command::Group { commands, .. } => has_stepped_change(commands),
        _ => false,
    })
}

fn is_bounded_step(range: &(Address, Address)) -> bool {
    matches!(
        range,
        (
            Address::Step { .. },
            Address::LineNumber(_) | Address::LastLine
        )
    )
}

#[derive(Default)]
struct SteppedChanges {
    last_selected: HashMap<MixedRangeKey, usize>,
    finding_endpoints: bool,
}

impl SteppedChanges {
    fn ends_here(&mut self, key: MixedRangeKey, line: usize) -> bool {
        if self.finding_endpoints {
            self.last_selected.insert(key, line);
            false
        } else {
            self.last_selected.get(&key) == Some(&line)
        }
    }
}

/// Processor for streaming large files with constant memory usage
pub struct StreamProcessor {
    commands: Vec<Command>,
    hold_space: String,
    current_line: usize,
    current_is_last_line: bool,
    // Sliding window for diff context
    context_buffer: VecDeque<(usize, String, ChangeType)>,
    context_size: usize,
    // State for reading context after a change
    context_lines_to_read: usize,
    // Each command owns its range state, even when its addresses repeat.
    pattern_range_states: HashMap<MixedRangeKey, PatternRangeState>,
    // Mixed range states for tracking complex ranges
    mixed_range_states: HashMap<MixedRangeKey, MixedRangeState>,
    // Dry run mode: if true, don't persist changes to disk
    dry_run: bool,
    // Substitution engine for centralized escape processing
    sub_engine: SubstitutionEngine,
    // Suppress automatic output (-n flag)
    no_default_output: bool,
    print_line_to_stdout: bool,
    collect_changes: bool,
    preserve_filename_only_input: bool,
}

impl StreamProcessor {
    pub fn new(commands: Vec<Command>) -> Self {
        Self {
            commands,
            hold_space: String::new(),
            current_line: 0,
            current_is_last_line: false,
            context_buffer: VecDeque::new(),
            context_size: 2,
            context_lines_to_read: 0,
            pattern_range_states: HashMap::new(),
            mixed_range_states: HashMap::new(),
            dry_run: false,
            sub_engine: SubstitutionEngine::new(RegexFlavor::PCRE),
            no_default_output: false,
            print_line_to_stdout: true,
            collect_changes: true,
            preserve_filename_only_input: false,
        }
    }

    pub fn with_regex_flavor(commands: Vec<Command>, regex_flavor: RegexFlavor) -> Self {
        let mut processor = Self::new(commands);
        processor.sub_engine = SubstitutionEngine::new(regex_flavor);
        processor
    }

    pub fn with_context_size(mut self, size: usize) -> Self {
        self.context_size = size;
        self
    }

    pub fn with_no_default_output(mut self, no_output: bool) -> Self {
        self.no_default_output = no_output;
        self
    }

    pub fn with_dry_run(mut self, dry_run: bool) -> Self {
        self.dry_run = dry_run;
        self
    }

    pub fn with_print_line_to_stdout(mut self, enabled: bool) -> Self {
        self.print_line_to_stdout = enabled;
        self
    }

    fn flush_buffer_to_changes(&mut self, changes: &mut Vec<LineChange>) {
        for (line_num, content, change_type) in self.context_buffer.drain(..) {
            changes.push(LineChange {
                line_number: line_num,
                change_type,
                content,
                old_content: None,
            });
        }
    }

    pub fn without_changes(mut self) -> Self {
        self.collect_changes = false;
        self
    }

    pub fn process_streaming_forced(&mut self, file_path: &Path) -> Result<FileDiff> {
        self.process_streaming_internal(file_path, None)
            .map(|(diff, _)| diff)
    }

    /// Preview the script and report whether its output differs from the original file.
    pub fn preview_file_rewrite(&mut self, file_path: &Path) -> Result<(FileDiff, bool)> {
        let mut changes = Vec::new();
        let (mut diff, changed) = self.visit_file_rewrite(file_path, |change| {
            changes.push(change);
            Ok(())
        })?;
        diff.changes.extend(changes);
        Ok((diff, changed))
    }

    /// Preview the script and pass each change to the caller as it is found.
    pub fn visit_file_rewrite(
        &mut self,
        file_path: &Path,
        mut on_change: impl FnMut(LineChange) -> Result<()>,
    ) -> Result<(FileDiff, bool)> {
        self.process_streaming_internal(file_path, Some(&mut on_change))
    }

    pub fn prepare_file_rewrite(
        &mut self,
        path: &Path,
        mut on_change: impl FnMut(LineChange) -> Result<()>,
    ) -> Result<(FileDiff, Option<PreparedRewrite>)> {
        let mut input = path_policy::open_input(path)?;
        let parent = path.parent().unwrap_or(Path::new("."));
        let mut original = tempfile::tempfile_in(parent)?;
        io::copy(&mut input, &mut original)?;
        original.rewind()?;
        let rewritten = NamedTempFile::new_in(parent)?;
        let (diff, changed) =
            self.compare_file_rewrite(path, &original, &rewritten, &mut on_change)?;
        Ok((
            diff,
            changed.then_some(PreparedRewrite {
                original,
                rewritten,
            }),
        ))
    }

    fn compare_file_rewrite(
        &mut self,
        path: &Path,
        input: impl io::Read + Seek,
        rewritten: &NamedTempFile,
        on_change: &mut dyn FnMut(LineChange) -> Result<()>,
    ) -> Result<(FileDiff, bool)> {
        let mut reader = BufReader::new(input);
        let writer = BufWriter::new(rewritten.as_file());
        let mut diff = self.process_seekable_stream(
            &mut reader,
            writer,
            &path.to_string_lossy(),
            !self.no_default_output,
        )?;
        if self.preserve_filename_only_input && rewritten.as_file().metadata()?.len() == 0 {
            return Ok((diff, false));
        }
        // Keep the normal processor's line locations and context when it has a diff.
        // Quiet mode needs a comparison of the selected output with the original.
        let has_cycle_changes = diff
            .changes
            .iter()
            .any(|change| change.change_type != ChangeType::Unchanged);
        reader.rewind()?;
        let changed = compare_rewrite_lines(
            reader,
            BufReader::new(rewritten.reopen()?),
            (!has_cycle_changes).then_some(on_change),
        )?;
        if !changed || !has_cycle_changes {
            diff.changes.clear();
        }
        Ok((diff, changed))
    }

    fn process_streaming_internal(
        &mut self,
        file_path: &Path,
        on_change: Option<&mut dyn FnMut(LineChange) -> Result<()>>,
    ) -> Result<(FileDiff, bool)> {
        let input_file = path_policy::open_input(file_path)?;
        let parent_dir = file_path.parent().unwrap_or(Path::new("."));
        let temp_file = NamedTempFile::new_in(parent_dir)
            .with_context(|| format!("Failed to create temp file in {}", parent_dir.display()))?;

        if let Some(on_change) = on_change {
            return self.compare_file_rewrite(file_path, input_file, &temp_file, on_change);
        }

        let reader = BufReader::new(input_file);
        let writer = BufWriter::new(temp_file.as_file());
        let source_name = file_path.to_string_lossy();
        let diff = if has_stepped_change(&self.commands) {
            self.process_seekable_stream(reader, writer, &source_name, self.collect_changes)
        } else {
            self.process_reader_to_writer(reader, writer, &source_name)
        }?;

        if !self.dry_run
            && !(self.preserve_filename_only_input && temp_file.as_file().metadata()?.len() == 0)
        {
            persist_rewrite(temp_file, file_path)?;
        }

        Ok((diff, false))
    }

    pub fn process_reader_to_writer<R: BufRead, W: Write>(
        &mut self,
        mut reader: R,
        writer: W,
        source_name: &str,
    ) -> Result<FileDiff> {
        self.sub_engine.validate_patterns(&self.commands)?;
        if has_stepped_change(&self.commands) {
            // A non-seekable reader needs a disk copy for the lookahead pass.
            let mut input = tempfile::tempfile()?;
            io::copy(&mut reader, &mut input)?;
            input.rewind()?;
            return self.process_seekable_stream(
                BufReader::new(input),
                writer,
                source_name,
                self.collect_changes,
            );
        }
        self.process_stream(
            reader,
            writer,
            source_name,
            self.collect_changes,
            &mut SteppedChanges::default(),
        )
    }

    fn process_seekable_stream(
        &mut self,
        mut reader: impl BufRead + Seek,
        writer: impl Write,
        source_name: &str,
        collect_changes: bool,
    ) -> Result<FileDiff> {
        self.sub_engine.validate_patterns(&self.commands)?;
        let mut stepped_changes = SteppedChanges::default();
        if has_stepped_change(&self.commands) {
            // Group addresses can depend on the pattern space and prior cycles.
            // Find the last visit to each stepped change using the same execution
            // path, while discarding output and retaining only one line per command.
            let initial_hold_space = self.hold_space.clone();
            stepped_changes.finding_endpoints = true;
            let scan = self.process_stream(
                &mut reader,
                io::sink(),
                source_name,
                false,
                &mut stepped_changes,
            );
            self.hold_space = initial_hold_space;
            scan?;
            reader.rewind()?;
            stepped_changes.finding_endpoints = false;
        }
        self.process_stream(
            reader,
            writer,
            source_name,
            collect_changes,
            &mut stepped_changes,
        )
    }

    fn process_stream<R: BufRead, W: Write>(
        &mut self,
        mut reader: R,
        writer: W,
        source_name: &str,
        collect_changes: bool,
        stepped_changes: &mut SteppedChanges,
    ) -> Result<FileDiff> {
        path_policy::validate_script(&self.commands)?;
        self.pattern_range_states.clear();
        self.mixed_range_states.clear();
        let mut writer = OutputWriter {
            inner: writer,
            next_line: collect_changes.then_some(1),
        };
        let mut line_num = 0;
        let mut changes: Vec<LineChange> = Vec::new();
        let mut printed_lines = (!stepped_changes.finding_endpoints).then(Vec::new);
        let commands = self.commands.clone(); // Clone once per stream
        let groups: Vec<_> = commands
            .iter()
            .map(|command| {
                let mut entries = Vec::new();
                if let Command::Group { commands, .. } = command {
                    flatten_group(commands, &mut entries);
                }
                entries
            })
            .collect();

        let mut lines = std::iter::from_fn(|| read_source_line(&mut reader)).peekable();
        let mut reported_filename = false;
        let mut unchanged_cycles = true;

        'outer: while let Some(line_result) = lines.next() {
            let mut original_bytes =
                line_result.with_context(|| format!("Failed to read line from {}", source_name))?;

            line_num += 1;
            self.current_line = line_num;
            self.current_is_last_line = lines.peek().is_none();

            let mut processed_line = source_line_content(&original_bytes).to_owned();
            let mut current_original_line = processed_line.clone();
            let mut line_changed = false;
            let mut skip_line = false;
            let mut appended_after = Vec::new();
            let mut should_quit_after_line = false;
            let mut terminate_after_line = false;
            let mut suppress_default_output = false;
            let mut change_replacement_emitted = false;
            let mut pattern_output_line = None;

            'commands: for (command_index, cmd) in commands.iter().enumerate() {
                let range_key = MixedRangeKey {
                    command_index,
                    group_command_index: None,
                };
                match cmd {
                    Command::Substitution {
                        pattern,
                        replacement,
                        flags,
                        range,
                    } => {
                        let should_apply = match range {
                            Some(range) => self.should_apply_command_with_range(
                                &processed_line,
                                range,
                                range_key,
                            )?,
                            None => true,
                        };

                        if should_apply {
                            let original_line = processed_line.clone();
                            processed_line = self.sub_engine.apply(
                                &processed_line,
                                pattern,
                                replacement,
                                flags,
                            )?;
                            let was_changed = processed_line != original_line;
                            line_changed = line_changed || was_changed;

                            if was_changed && flags.print {
                                self.emit_explicit_print(
                                    &mut writer,
                                    &mut printed_lines,
                                    &processed_line,
                                )?;
                            }
                        }
                    }
                    Command::Delete {
                        range: (start, end),
                    } => {
                        let range = (start.clone(), end.clone());
                        let should_delete = self.should_apply_command_with_range(
                            &processed_line,
                            &range,
                            range_key,
                        )?;

                        if should_delete {
                            skip_line = true;
                            if self.no_default_output {
                                break 'commands;
                            }
                        }
                    }
                    Command::Print {
                        range: (start, end),
                    } => {
                        let range = (start.clone(), end.clone());
                        let should_print = self.should_apply_command_with_range(
                            &processed_line,
                            &range,
                            range_key,
                        )?;

                        if should_print {
                            self.emit_explicit_print(
                                &mut writer,
                                &mut printed_lines,
                                &processed_line,
                            )?;
                        }
                    }
                    Command::Insert { text, address }
                        if self.address_matches_current(address, &processed_line) =>
                    {
                        let insertion_line = writer.next_line;
                        writeln!(writer, "{}", text)
                            .with_context(|| "Failed to write inserted line")?;
                        if let Some(line_number) = insertion_line {
                            changes.push(LineChange {
                                line_number,
                                change_type: ChangeType::Added,
                                content: text.clone(),
                                old_content: None,
                            });
                        }
                    }
                    Command::Append { text, address }
                        if self.address_matches_current(address, &processed_line) =>
                    {
                        appended_after.push(text.as_str());
                    }
                    Command::Change { text, range } => {
                        let should_apply = self.should_apply_command_with_range(
                            &processed_line,
                            range,
                            range_key,
                        )?;
                        if should_apply {
                            if self.range_ends_here(
                                range,
                                range_key,
                                &processed_line,
                                stepped_changes,
                            ) {
                                let replacement_line = writer.next_line;
                                writeln!(writer, "{}", text)
                                    .with_context(|| "Failed to write changed line")?;
                                change_replacement_emitted = true;
                                if let Some(output_line) = replacement_line {
                                    changes.push(LineChange {
                                        line_number: change_report_line(
                                            range,
                                            line_num,
                                            output_line,
                                        ),
                                        change_type: ChangeType::Modified,
                                        content: text.clone(),
                                        old_content: Some(current_original_line.clone()),
                                    });
                                }
                            }
                            skip_line = true;
                            if self.no_default_output {
                                break 'commands;
                            }
                        }
                    }
                    Command::Quit { address }
                        if address.as_ref().is_none_or(|address| {
                            self.address_matches_current(address, &processed_line)
                        }) =>
                    {
                        should_quit_after_line = true;
                        if self.no_default_output {
                            break 'commands;
                        }
                    }
                    Command::Next { range } => {
                        let should_apply = match &range {
                            None => true,
                            Some((start, end)) => self.should_apply_command_with_range(
                                &processed_line,
                                &(start.clone(), end.clone()),
                                range_key,
                            )?,
                        };
                        if should_apply {
                            if !self.no_default_output {
                                pattern_output_line = writer.next_line;
                                writeln!(writer, "{}", processed_line)
                                    .with_context(|| "Failed to write next output line")?;
                            }
                            match lines.next() {
                                Some(next_result) => {
                                    let next_line = next_result.with_context(|| {
                                        format!("Failed to read line from {}", source_name)
                                    })?;
                                    if collect_changes && !self.no_default_output {
                                        self.record_line_change(
                                            &mut changes,
                                            PatternPosition {
                                                original_bytes: &original_bytes,
                                                input_end: line_num,
                                                output_start: pattern_output_line,
                                            },
                                            current_original_line,
                                            processed_line,
                                            line_changed,
                                            false,
                                        );
                                    }
                                    line_num += 1;
                                    self.current_line = line_num;
                                    self.current_is_last_line = lines.peek().is_none();
                                    original_bytes = next_line;
                                    processed_line =
                                        source_line_content(&original_bytes).to_owned();
                                    current_original_line = processed_line.clone();
                                    line_changed = false;
                                    unchanged_cycles = false;
                                    write_appended_lines(
                                        &mut writer,
                                        &mut changes,
                                        &mut appended_after,
                                    )?;
                                    pattern_output_line = None;
                                }
                                None => {
                                    suppress_default_output = true;
                                    terminate_after_line = true;
                                    break;
                                }
                            }
                        }
                    }
                    Command::NextAppend { range } => {
                        let should_apply = match &range {
                            None => true,
                            Some((start, end)) => self.should_apply_command_with_range(
                                &processed_line,
                                &(start.clone(), end.clone()),
                                range_key,
                            )?,
                        };
                        if should_apply {
                            match lines.next() {
                                Some(next_result) => {
                                    let next_line = next_result.with_context(|| {
                                        format!("Failed to read line from {}", source_name)
                                    })?;
                                    let next_content = source_line_content(&next_line);
                                    line_num += 1;
                                    self.current_line = line_num;
                                    self.current_is_last_line = lines.peek().is_none();
                                    current_original_line.push('\n');
                                    current_original_line.push_str(next_content);
                                    processed_line.push('\n');
                                    processed_line.push_str(next_content);
                                    original_bytes.push_str(&next_line);
                                }
                                None => {
                                    terminate_after_line = true;
                                    break;
                                }
                            }
                        }
                    }
                    Command::PrintFirstLine { range } => {
                        let should_apply = match &range {
                            None => true,
                            Some((start, end)) => self.should_apply_command_with_range(
                                &processed_line,
                                &(start.clone(), end.clone()),
                                range_key,
                            )?,
                        };
                        if should_apply {
                            let first_line = processed_line.lines().next().unwrap_or("");
                            self.emit_explicit_print(&mut writer, &mut printed_lines, first_line)?;
                        }
                    }
                    Command::PrintLineNumber { range } => {
                        let should_apply = range.as_ref().is_none_or(|address| {
                            self.address_matches_current(address, &processed_line)
                        });
                        if should_apply {
                            let line_number = self.current_line.to_string();
                            self.record_print(&mut printed_lines, &line_number);
                        }
                    }
                    Command::PrintFilename { range } => {
                        let should_apply = range.as_ref().is_none_or(|address| {
                            self.address_matches_current(address, &processed_line)
                        });
                        if should_apply {
                            reported_filename = true;
                            self.record_print(&mut printed_lines, source_name);
                        }
                    }
                    Command::Hold { range } => {
                        let should_apply = match &range {
                            None => true,
                            Some((start, end)) => self.should_apply_command_with_range(
                                &processed_line,
                                &(start.clone(), end.clone()),
                                range_key,
                            )?,
                        };
                        if should_apply {
                            self.hold_space = processed_line.clone();
                        }
                    }
                    Command::HoldAppend { range } => {
                        let should_apply = match &range {
                            None => true,
                            Some((start, end)) => self.should_apply_command_with_range(
                                &processed_line,
                                &(start.clone(), end.clone()),
                                range_key,
                            )?,
                        };
                        if should_apply {
                            if !self.hold_space.is_empty() {
                                self.hold_space.push('\n');
                            }
                            self.hold_space.push_str(&processed_line);
                        }
                    }
                    Command::Get { range } => {
                        let should_apply = match &range {
                            None => true,
                            Some((start, end)) => self.should_apply_command_with_range(
                                &processed_line,
                                &(start.clone(), end.clone()),
                                range_key,
                            )?,
                        };
                        if should_apply && !self.hold_space.is_empty() {
                            processed_line = self.hold_space.clone();
                            line_changed = true;
                        }
                    }
                    Command::GetAppend { range } => {
                        let should_apply = match &range {
                            None => true,
                            Some((start, end)) => self.should_apply_command_with_range(
                                &processed_line,
                                &(start.clone(), end.clone()),
                                range_key,
                            )?,
                        };
                        if should_apply && !self.hold_space.is_empty() {
                            processed_line.push('\n');
                            processed_line.push_str(&self.hold_space);
                            line_changed = true;
                        }
                    }
                    Command::Exchange { range } => {
                        let should_apply = match &range {
                            None => true,
                            Some((start, end)) => self.should_apply_command_with_range(
                                &processed_line,
                                &(start.clone(), end.clone()),
                                range_key,
                            )?,
                        };
                        if should_apply {
                            std::mem::swap(&mut processed_line, &mut self.hold_space);
                            line_changed = true;
                        }
                    }
                    Command::ClearPatternSpace { range } => {
                        line_changed |=
                            self.clear_pattern_space(range.as_ref(), &mut processed_line);
                    }
                    Command::Group { range, .. } => {
                        let should_apply = match &range {
                            None => true,
                            Some((start, end)) => self.should_apply_command_with_range(
                                &processed_line,
                                &(start.clone(), end.clone()),
                                range_key,
                            )?,
                        };

                        if should_apply {
                            let group_commands = &groups[command_index];
                            let mut next_index = 0;
                            while let Some(&(group_cmd, end_index)) = group_commands.get(next_index)
                            {
                                let range_key = MixedRangeKey {
                                    command_index,
                                    group_command_index: Some(next_index),
                                };
                                next_index += 1;
                                match group_cmd {
                                    Command::Group { range, .. } => {
                                        if let Some(range) = range
                                            && !self.should_apply_command_with_range(
                                                &processed_line,
                                                range,
                                                range_key,
                                            )?
                                        {
                                            // Descendants occupy consecutive slots.
                                            next_index = end_index;
                                        }
                                    }
                                    Command::Substitution {
                                        pattern,
                                        replacement,
                                        flags,
                                        range,
                                    } => {
                                        let should_apply_sub = match range {
                                            None => true,
                                            Some(r) => self.should_apply_command_with_range(
                                                &processed_line,
                                                r,
                                                range_key,
                                            )?,
                                        };
                                        if should_apply_sub {
                                            let original = processed_line.clone();
                                            processed_line = self.sub_engine.apply(
                                                &processed_line,
                                                pattern,
                                                replacement,
                                                flags,
                                            )?;
                                            let was_changed = processed_line != original;
                                            line_changed = line_changed || was_changed;

                                            if was_changed && flags.print {
                                                self.emit_explicit_print(
                                                    &mut writer,
                                                    &mut printed_lines,
                                                    &processed_line,
                                                )?;
                                            }
                                        }
                                    }
                                    Command::Delete {
                                        range: (start, end),
                                    } => {
                                        let range = (start.clone(), end.clone());
                                        let should_delete = self.should_apply_command_with_range(
                                            &processed_line,
                                            &range,
                                            range_key,
                                        )?;
                                        if should_delete {
                                            skip_line = true;
                                            if self.no_default_output {
                                                break 'commands;
                                            }
                                            break;
                                        }
                                    }
                                    Command::Quit { address }
                                        if self.no_default_output
                                            && address.as_ref().is_none_or(|address| {
                                                self.address_matches_current(
                                                    address,
                                                    &processed_line,
                                                )
                                            }) =>
                                    {
                                        should_quit_after_line = true;
                                        break 'commands;
                                    }
                                    Command::Print {
                                        range: (start, end),
                                    } => {
                                        let range = (start.clone(), end.clone());
                                        let should_print = self.should_apply_command_with_range(
                                            &processed_line,
                                            &range,
                                            range_key,
                                        )?;
                                        if should_print {
                                            self.emit_explicit_print(
                                                &mut writer,
                                                &mut printed_lines,
                                                &processed_line,
                                            )?;
                                        }
                                    }
                                    Command::Next { range } => {
                                        let should_apply = match &range {
                                            None => true,
                                            Some((start, end)) => self
                                                .should_apply_command_with_range(
                                                    &processed_line,
                                                    &(start.clone(), end.clone()),
                                                    range_key,
                                                )?,
                                        };
                                        if should_apply {
                                            if !self.no_default_output {
                                                pattern_output_line = writer.next_line;
                                                writeln!(writer, "{}", processed_line)
                                                    .with_context(
                                                        || "Failed to write next output line",
                                                    )?;
                                            }
                                            match lines.next() {
                                                Some(next_result) => {
                                                    let next_line =
                                                        next_result.with_context(|| {
                                                            format!(
                                                                "Failed to read line from {}",
                                                                source_name
                                                            )
                                                        })?;
                                                    if collect_changes && !self.no_default_output {
                                                        self.record_line_change(
                                                            &mut changes,
                                                            PatternPosition {
                                                                original_bytes: &original_bytes,
                                                                input_end: line_num,
                                                                output_start: pattern_output_line,
                                                            },
                                                            current_original_line,
                                                            processed_line,
                                                            line_changed,
                                                            false,
                                                        );
                                                    }
                                                    line_num += 1;
                                                    self.current_line = line_num;
                                                    self.current_is_last_line =
                                                        lines.peek().is_none();
                                                    original_bytes = next_line;
                                                    processed_line =
                                                        source_line_content(&original_bytes)
                                                            .to_owned();
                                                    current_original_line = processed_line.clone();
                                                    line_changed = false;
                                                    unchanged_cycles = false;
                                                    write_appended_lines(
                                                        &mut writer,
                                                        &mut changes,
                                                        &mut appended_after,
                                                    )?;
                                                    pattern_output_line = None;
                                                }
                                                None => {
                                                    suppress_default_output = true;
                                                    terminate_after_line = true;
                                                    if self.no_default_output {
                                                        break 'commands;
                                                    }
                                                    break;
                                                }
                                            }
                                        }
                                    }
                                    Command::NextAppend { range } => {
                                        let should_apply = match &range {
                                            None => true,
                                            Some((start, end)) => self
                                                .should_apply_command_with_range(
                                                    &processed_line,
                                                    &(start.clone(), end.clone()),
                                                    range_key,
                                                )?,
                                        };
                                        if should_apply {
                                            match lines.next() {
                                                Some(next_result) => {
                                                    let next_line =
                                                        next_result.with_context(|| {
                                                            format!(
                                                                "Failed to read line from {}",
                                                                source_name
                                                            )
                                                        })?;
                                                    let next_content =
                                                        source_line_content(&next_line);
                                                    line_num += 1;
                                                    self.current_line = line_num;
                                                    self.current_is_last_line =
                                                        lines.peek().is_none();
                                                    current_original_line.push('\n');
                                                    current_original_line.push_str(next_content);
                                                    processed_line.push('\n');
                                                    processed_line.push_str(next_content);
                                                    original_bytes.push_str(&next_line);
                                                }
                                                None => {
                                                    terminate_after_line = true;
                                                    if self.no_default_output {
                                                        break 'commands;
                                                    }
                                                    break;
                                                }
                                            }
                                        }
                                    }
                                    Command::PrintFirstLine { range } => {
                                        let should_apply = match &range {
                                            None => true,
                                            Some((start, end)) => self
                                                .should_apply_command_with_range(
                                                    &processed_line,
                                                    &(start.clone(), end.clone()),
                                                    range_key,
                                                )?,
                                        };
                                        if should_apply {
                                            let first_line =
                                                processed_line.lines().next().unwrap_or("");
                                            self.emit_explicit_print(
                                                &mut writer,
                                                &mut printed_lines,
                                                first_line,
                                            )?;
                                        }
                                    }
                                    Command::PrintLineNumber { range } => {
                                        let should_apply = range.as_ref().is_none_or(|address| {
                                            self.address_matches_current(address, &processed_line)
                                        });
                                        if should_apply {
                                            let line_number = self.current_line.to_string();
                                            self.record_print(&mut printed_lines, &line_number);
                                        }
                                    }
                                    Command::PrintFilename { range } => {
                                        let should_apply = range.as_ref().is_none_or(|address| {
                                            self.address_matches_current(address, &processed_line)
                                        });
                                        if should_apply {
                                            reported_filename = true;
                                            self.record_print(&mut printed_lines, source_name);
                                        }
                                    }
                                    Command::Insert { text, address }
                                        if self
                                            .address_matches_current(address, &processed_line) =>
                                    {
                                        let insertion_line = writer.next_line;
                                        writeln!(writer, "{}", text)
                                            .with_context(|| "Failed to write inserted line")?;
                                        if let Some(line_number) = insertion_line {
                                            changes.push(LineChange {
                                                line_number,
                                                change_type: ChangeType::Added,
                                                content: text.clone(),
                                                old_content: None,
                                            });
                                        }
                                    }
                                    Command::Append { text, address }
                                        if self
                                            .address_matches_current(address, &processed_line) =>
                                    {
                                        appended_after.push(text.as_str());
                                    }
                                    Command::Change { text, range } => {
                                        let should_apply = self.should_apply_command_with_range(
                                            &processed_line,
                                            &(range.0.clone(), range.1.clone()),
                                            range_key,
                                        )?;
                                        if should_apply {
                                            if self.range_ends_here(
                                                range,
                                                range_key,
                                                &processed_line,
                                                stepped_changes,
                                            ) {
                                                let replacement_line = writer.next_line;
                                                writeln!(writer, "{}", text).with_context(
                                                    || "Failed to write changed line",
                                                )?;
                                                change_replacement_emitted = true;
                                                if let Some(output_line) = replacement_line {
                                                    changes.push(LineChange {
                                                        line_number: change_report_line(
                                                            range,
                                                            line_num,
                                                            output_line,
                                                        ),
                                                        change_type: ChangeType::Modified,
                                                        content: text.clone(),
                                                        old_content: Some(
                                                            current_original_line.clone(),
                                                        ),
                                                    });
                                                }
                                            }
                                            skip_line = true;
                                            if self.no_default_output {
                                                break 'commands;
                                            }
                                        }
                                    }
                                    Command::Hold { range } => {
                                        let should_apply = match &range {
                                            None => true,
                                            Some((start, end)) => self
                                                .should_apply_command_with_range(
                                                    &processed_line,
                                                    &(start.clone(), end.clone()),
                                                    range_key,
                                                )?,
                                        };
                                        if should_apply {
                                            self.hold_space = processed_line.clone();
                                        }
                                    }
                                    Command::HoldAppend { range } => {
                                        let should_apply = match &range {
                                            None => true,
                                            Some((start, end)) => self
                                                .should_apply_command_with_range(
                                                    &processed_line,
                                                    &(start.clone(), end.clone()),
                                                    range_key,
                                                )?,
                                        };
                                        if should_apply {
                                            if !self.hold_space.is_empty() {
                                                self.hold_space.push('\n');
                                            }
                                            self.hold_space.push_str(&processed_line);
                                        }
                                    }
                                    Command::Get { range } => {
                                        let should_apply = match &range {
                                            None => true,
                                            Some((start, end)) => self
                                                .should_apply_command_with_range(
                                                    &processed_line,
                                                    &(start.clone(), end.clone()),
                                                    range_key,
                                                )?,
                                        };
                                        if should_apply && !self.hold_space.is_empty() {
                                            processed_line = self.hold_space.clone();
                                            line_changed = true;
                                        }
                                    }
                                    Command::GetAppend { range } => {
                                        let should_apply = match &range {
                                            None => true,
                                            Some((start, end)) => self
                                                .should_apply_command_with_range(
                                                    &processed_line,
                                                    &(start.clone(), end.clone()),
                                                    range_key,
                                                )?,
                                        };
                                        if should_apply && !self.hold_space.is_empty() {
                                            processed_line.push('\n');
                                            processed_line.push_str(&self.hold_space);
                                            line_changed = true;
                                        }
                                    }
                                    Command::Exchange { range } => {
                                        let should_apply = match &range {
                                            None => true,
                                            Some((start, end)) => self
                                                .should_apply_command_with_range(
                                                    &processed_line,
                                                    &(start.clone(), end.clone()),
                                                    range_key,
                                                )?,
                                        };
                                        if should_apply {
                                            std::mem::swap(
                                                &mut processed_line,
                                                &mut self.hold_space,
                                            );
                                            line_changed = true;
                                        }
                                    }
                                    Command::ClearPatternSpace { range } => {
                                        line_changed |= self.clear_pattern_space(
                                            range.as_ref(),
                                            &mut processed_line,
                                        );
                                    }
                                    _ => {
                                        // Ignore other commands in streaming group for now
                                    }
                                }
                            }
                        }
                        continue;
                    }
                    _ => {
                        // Ignore other commands in streaming for now
                    }
                }
            }

            unchanged_cycles &= !skip_line
                && current_original_line == processed_line
                && !current_original_line.contains('\n')
                && !suppress_default_output;
            if skip_line {
                if collect_changes && !change_replacement_emitted {
                    changes.push(LineChange {
                        line_number: line_num,
                        change_type: ChangeType::Deleted,
                        content: current_original_line.clone(),
                        old_content: None,
                    });
                }
            } else {
                if !self.no_default_output && !suppress_default_output {
                    pattern_output_line = writer.next_line;
                    writeln!(writer, "{}", processed_line)
                        .with_context(|| "Failed to write to writer")?;
                }

                if collect_changes {
                    self.record_line_change(
                        &mut changes,
                        PatternPosition {
                            original_bytes: &original_bytes,
                            input_end: line_num,
                            output_start: pattern_output_line,
                        },
                        current_original_line,
                        processed_line,
                        line_changed,
                        !appended_after.is_empty(),
                    );
                }
            }

            write_appended_lines(&mut writer, &mut changes, &mut appended_after)?;

            if should_quit_after_line {
                self.flush_buffer_to_changes(&mut changes);
                break 'outer;
            }

            if terminate_after_line {
                self.flush_buffer_to_changes(&mut changes);
                break 'outer;
            }
        }

        self.flush_buffer_to_changes(&mut changes);
        writer.flush().with_context(|| "Failed to flush writer")?;
        self.preserve_filename_only_input = self.no_default_output
            && reported_filename
            && unchanged_cycles
            && lines.peek().is_none();

        Ok(FileDiff {
            file_path: source_name.to_string(),
            changes,
            all_lines: Vec::new(),
            printed_lines: printed_lines.unwrap_or_default(),
            is_streaming: true,
        })
    }

    fn record_line_change(
        &mut self,
        changes: &mut Vec<LineChange>,
        position: PatternPosition<'_>,
        current_original_line: String,
        processed_line: String,
        line_changed: bool,
        has_append: bool,
    ) {
        let restored_crlf = position.original_bytes.ends_with("\r\n")
            && position.original_bytes.strip_suffix('\n') == Some(&processed_line);
        let line_changed = line_changed && !restored_crlf;
        if processed_line != current_original_line
            && (processed_line.contains('\n') || current_original_line.contains('\n'))
        {
            // N advances the input address to the last line of the pattern space.
            let input_start = position.input_end + 1 - current_original_line.split('\n').count();
            let output_start = position.output_start.unwrap_or(input_start);
            self.flush_buffer_to_changes(changes);
            // Compare the same physical lines that the writer emits, including
            // an empty last line when the pattern space ends in a newline.
            let new_text = processed_line + "\n";
            let old_text = rewrite_diff_input(position.original_bytes, &new_text);
            changes.extend(
                diff_line_changes(&old_text, &new_text, false)
                    .into_iter()
                    .map(|mut change| {
                        let start = if change.change_type == ChangeType::Deleted {
                            input_start
                        } else {
                            output_start
                        };
                        change.line_number += start - 1;
                        change
                    }),
            );
            self.context_lines_to_read = self.context_size;
            return;
        }

        let line_num = position.output_start.unwrap_or(position.input_end);
        let change_type = if line_changed {
            ChangeType::Modified
        } else {
            ChangeType::Unchanged
        };

        if line_changed || has_append {
            self.flush_buffer_to_changes(changes);
            changes.push(LineChange {
                line_number: line_num,
                change_type,
                content: processed_line,
                old_content: line_changed.then_some(current_original_line),
            });
            self.context_lines_to_read = self.context_size;
        } else if self.context_lines_to_read > 0 {
            changes.push(LineChange {
                line_number: line_num,
                change_type,
                content: processed_line,
                old_content: None,
            });
            self.context_lines_to_read -= 1;
        } else {
            self.context_buffer
                .push_back((line_num, processed_line, change_type));

            while self.context_buffer.len() > self.context_size {
                self.context_buffer.pop_front();
            }
        }
    }

    fn emit_explicit_print(
        &self,
        writer: &mut impl Write,
        printed_lines: &mut Option<Vec<String>>,
        line: &str,
    ) -> Result<()> {
        if self.no_default_output {
            writeln!(writer, "{}", line).context("Failed to write explicitly selected line")?;
        }
        self.record_print(printed_lines, line);
        Ok(())
    }

    fn record_print(&self, printed_lines: &mut Option<Vec<String>>, line: &str) {
        if let Some(printed_lines) = printed_lines {
            if self.print_line_to_stdout {
                println!("{}", line);
            }
            printed_lines.push(line.to_owned());
        }
    }

    fn check_pattern_range(
        &mut self,
        line: &str,
        start_pat: &str,
        end_pat: Option<&str>,
        range_key: MixedRangeKey,
    ) -> Result<bool> {
        let state = self
            .pattern_range_states
            .entry(range_key)
            .or_insert(PatternRangeState::LookingForStart);

        let start_re = Regex::new(start_pat)
            .with_context(|| format!("Invalid regex pattern: {}", start_pat))?;
        let end_re = end_pat
            .map(|pattern| {
                Regex::new(pattern).with_context(|| format!("Invalid regex pattern: {}", pattern))
            })
            .transpose()?;

        let in_range = match state {
            PatternRangeState::LookingForStart => {
                if start_re.is_match(line) {
                    *state = PatternRangeState::InRange;
                    true
                } else {
                    false
                }
            }
            PatternRangeState::InRange => {
                if end_re
                    .as_ref()
                    .map_or(self.current_is_last_line, |regex| regex.is_match(line))
                {
                    *state = PatternRangeState::LookingForStart;
                }
                true
            }
        };

        Ok(in_range)
    }

    fn check_mixed_pattern_to_line(
        &mut self,
        line: &str,
        start_pat: &str,
        end_line: usize,
        range_key: MixedRangeKey,
    ) -> Result<bool> {
        let state = self
            .mixed_range_states
            .entry(range_key)
            .or_insert(MixedRangeState::LookingForPattern);

        let start_re = Regex::new(start_pat)
            .with_context(|| format!("Invalid regex pattern: {}", start_pat))?;

        // An enclosing group can skip the exact closing line.
        if matches!(state, MixedRangeState::InRangeUntilLine { target_line } if self.current_line > *target_line)
        {
            *state = MixedRangeState::LookingForPattern;
        }
        let in_range = match state {
            MixedRangeState::LookingForPattern if start_re.is_match(line) => {
                if self.current_line < end_line {
                    *state = MixedRangeState::InRangeUntilLine {
                        target_line: end_line,
                    };
                }
                true
            }
            MixedRangeState::LookingForPattern => false,
            MixedRangeState::InRangeUntilLine { target_line } => {
                if self.current_line >= *target_line {
                    *state = MixedRangeState::LookingForPattern;
                }
                true
            }
            _ => false,
        };

        Ok(in_range)
    }

    fn check_mixed_line_to_pattern(
        &mut self,
        line: &str,
        start_line: usize,
        end_pat: &str,
        range_key: MixedRangeKey,
    ) -> Result<bool> {
        let state = self.mixed_range_states.entry(range_key).or_insert_with(|| {
            if start_line == 0 {
                // A zero-start range is already open when the first line is read.
                MixedRangeState::InRangeUntilPattern {
                    end_pattern: end_pat.to_owned(),
                }
            } else {
                MixedRangeState::LookingForPattern
            }
        });

        let in_range = match state {
            MixedRangeState::LookingForPattern if self.current_line >= start_line => {
                *state = MixedRangeState::InRangeUntilPattern {
                    end_pattern: end_pat.to_string(),
                };
                true
            }
            MixedRangeState::LookingForPattern => false,
            MixedRangeState::InRangeUntilPattern { end_pattern } => {
                let end_re = Regex::new(end_pattern)
                    .with_context(|| format!("Invalid regex pattern: {}", end_pattern))?;
                if end_re.is_match(line) {
                    *state = MixedRangeState::Finished;
                }
                true
            }
            _ => false,
        };

        Ok(in_range)
    }

    fn check_relative_range(
        &mut self,
        line: &str,
        pattern: &str,
        offset: isize,
        range_key: MixedRangeKey,
    ) -> Result<bool> {
        if let Some(&MixedRangeState::InRangeUntilLine { target_line }) =
            self.mixed_range_states.get(&range_key)
        {
            if self.current_line >= target_line {
                self.mixed_range_states.remove(&range_key);
            }
            if self.current_line <= target_line {
                return Ok(true);
            }
        }

        let pat_re =
            Regex::new(pattern).with_context(|| format!("Invalid regex pattern: {}", pattern))?;
        if !pat_re.is_match(line) {
            return Ok(false);
        }

        let target_line = self.current_line.saturating_add_signed(offset);
        if target_line > self.current_line {
            self.mixed_range_states
                .insert(range_key, MixedRangeState::InRangeUntilLine { target_line });
        }
        Ok(true)
    }

    fn check_stepping(&self, start: usize, step: usize) -> bool {
        if self.current_line < start {
            false
        } else {
            (self.current_line - start).is_multiple_of(step)
        }
    }

    fn clear_pattern_space(&self, address: Option<&Address>, line: &mut String) -> bool {
        if line.is_empty()
            || !address.is_none_or(|address| self.address_matches_current(address, line))
        {
            return false;
        }
        line.clear();
        true
    }

    fn address_matches_current(&self, address: &Address, line: &str) -> bool {
        matches_address(
            address,
            &AddressContext {
                line,
                line_number: self.current_line,
                total_lines: None,
                is_last_line: self.current_is_last_line,
            },
        )
    }

    // Called after selection. A regex may match the opening line too, so
    // testing the end address again would emit a change prematurely.
    fn range_ends_here(
        &self,
        range: &(Address, Address),
        key: MixedRangeKey,
        line: &str,
        stepped_changes: &mut SteppedChanges,
    ) -> bool {
        use Address::*;
        match range {
            (LineNumber(start), LineNumber(end)) => self.current_line == *start.max(end),
            (LineNumber(start), Relative { offset, .. }) => {
                self.current_line == (*start).max(start.saturating_add_signed(*offset))
            }
            (_, Negated(_)) => true,
            (Step { .. }, LineNumber(_) | LastLine) => {
                stepped_changes.ends_here(key, self.current_line)
            }
            (_, LastLine) => self.current_is_last_line,
            (LastLine, LineNumber(end)) => self.current_line >= *end,
            // A range that opens on the last line has no later input on
            // which to match a closing regex or a positive relative offset.
            (LastLine, Pattern(_) | RangeEndPattern(_)) => false,
            (LastLine, Relative { offset, .. }) => *offset <= 0,
            (Step { .. }, _) | (_, Step { .. }) => self.address_matches_current(&range.1, line),
            _ => {
                !matches!(
                    self.pattern_range_states.get(&key),
                    Some(PatternRangeState::InRange)
                ) && !matches!(
                    self.mixed_range_states.get(&key),
                    Some(
                        MixedRangeState::InRangeUntilLine { .. }
                            | MixedRangeState::InRangeUntilPattern { .. }
                    )
                )
            }
        }
    }

    fn should_apply_command_with_range(
        &mut self,
        line: &str,
        range: &(Address, Address),
        range_key: MixedRangeKey,
    ) -> Result<bool> {
        use Address::*;

        let (start, end) = (&range.0, &range.1);
        if start == end && matches!(start, Negated(_)) {
            return Ok(self.address_matches_current(start, line));
        }

        // The parser stores a range's trailing bang on its second address.
        // Evaluate both boundaries before inverting the selection.
        let (end, negated) = match end {
            Negated(inner) => (inner.as_ref(), true),
            end => (end, false),
        };
        match (start, end) {
            (FirstLine, FirstLine) => Ok(self.address_matches_current(start, line)),
            (Pattern(start_pat), Pattern(end_pat)) if start_pat == end_pat => {
                let re = Regex::new(start_pat)
                    .with_context(|| format!("Invalid regex pattern: {}", start_pat))?;
                Ok(re.is_match(line))
            }
            (Pattern(start_pat), Pattern(end_pat) | RangeEndPattern(end_pat)) => {
                self.check_pattern_range(line, start_pat, Some(end_pat), range_key)
            }
            (Pattern(start_pat), LastLine) => {
                self.check_pattern_range(line, start_pat, None, range_key)
            }
            (Pattern(start_pat), LineNumber(end_line)) => {
                self.check_mixed_pattern_to_line(line, start_pat, *end_line, range_key)
            }
            (LineNumber(start_line), Pattern(end_pat) | RangeEndPattern(end_pat)) => {
                self.check_mixed_line_to_pattern(line, *start_line, end_pat, range_key)
            }
            (FirstLine, Pattern(end_pat) | RangeEndPattern(end_pat)) => {
                self.check_mixed_line_to_pattern(line, 0, end_pat, range_key)
            }
            (Pattern(start_pat), Relative { base: _, offset }) => {
                self.check_relative_range(line, start_pat, *offset, range_key)
            }
            (LineNumber(start), LineNumber(end)) => {
                Ok(self.current_line >= *start && self.current_line <= *start.max(end))
            }
            (LineNumber(start), Relative { offset, .. }) => {
                let end = start.saturating_add_signed(*offset);
                Ok(((*start).min(end)..=(*start).max(end)).contains(&self.current_line))
            }
            (
                LastLine,
                LastLine | LineNumber(_) | Pattern(_) | RangeEndPattern(_) | Relative { .. },
            ) => Ok(self.current_is_last_line),
            (LineNumber(start), LastLine) => Ok(self.current_line >= *start),
            (Step { start, step }, LineNumber(end)) => {
                Ok(self.current_line <= *end && self.check_stepping(*start, *step))
            }
            (Step { start, step }, _) | (_, Step { start, step }) => {
                Ok(self.check_stepping(*start, *step))
            }
            _ => Ok(false),
        }
        .map(|selected| selected ^ negated)
    }
}

fn compare_rewrite_lines(
    mut input: impl BufRead,
    mut output: impl BufRead,
    mut on_change: Option<&mut dyn FnMut(LineChange) -> Result<()>>,
) -> Result<bool> {
    let mut changed = false;
    let mut original = Vec::new();
    let mut rewritten = Vec::new();

    // Compare by line position so the preview needs no whole-file alignment.
    // The reader removes an input CRLF, and the writer adds only LF. A CR
    // immediately before that output LF can be part of the script's result.
    for line_number in 1.. {
        original.clear();
        rewritten.clear();
        input.read_until(b'\n', &mut original)?;
        output.read_until(b'\n', &mut rewritten)?;
        let original_content = original
            .strip_suffix(b"\r\n")
            .or_else(|| original.strip_suffix(b"\n"))
            .unwrap_or(&original);
        let rewritten_content = rewritten.strip_suffix(b"\n").unwrap_or(&rewritten);
        let (change_type, content, old_content) = match (original.is_empty(), rewritten.is_empty())
        {
            (true, true) => break,
            (true, false) => (ChangeType::Added, rewritten_content, None),
            (false, true) => (ChangeType::Deleted, original_content, None),
            (false, false) if original == rewritten || original_content == rewritten_content => {
                continue;
            }
            (false, false) => (
                ChangeType::Modified,
                rewritten_content,
                Some(String::from_utf8_lossy(original_content).into_owned()),
            ),
        };
        let Some(on_change) = on_change.as_mut() else {
            return Ok(true);
        };
        on_change(LineChange {
            line_number,
            change_type,
            content: String::from_utf8_lossy(content).into_owned(),
            old_content,
        })?;
        changed = true;
    }
    Ok(changed)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cli::RegexFlavor;
    use crate::parser::Parser;
    use std::fs;
    use std::io::Write;

    #[test]
    fn test_streaming_passthrough() {
        let dir = tempfile::tempdir().unwrap();
        let test_file_path = &dir.path().canonicalize().unwrap().join("input");
        let original_content = "line 1\nline 2\nline 3\nline 4\nline 5\n";

        {
            let mut file = fs::File::create(test_file_path).expect("Failed to create test file");
            file.write_all(original_content.as_bytes())
                .expect("Failed to write to test file");
        }

        let parser = Parser::new(RegexFlavor::PCRE);
        let commands = parser.parse("").expect("Failed to parse empty expression");
        let mut processor = StreamProcessor::new(commands);

        let result = processor.process_streaming_forced(test_file_path);
        assert!(result.is_ok(), "Processing should succeed");

        let diff = result.unwrap();
        assert!(
            diff.changes.len() <= 5,
            "Should have at most 5 line changes"
        );

        let processed_content =
            fs::read_to_string(test_file_path).expect("Failed to read processed file");
        assert_eq!(
            processed_content, original_content,
            "Content should be unchanged"
        );
    }

    #[test]
    fn test_streaming_substitution() {
        let dir = tempfile::tempdir().unwrap();
        let test_file_path = &dir.path().canonicalize().unwrap().join("input");
        let original_content = "foo bar\nbaz foo\nfoo foo\n";

        {
            let mut file = fs::File::create(test_file_path).expect("Failed to create test file");
            file.write_all(original_content.as_bytes())
                .expect("Failed to write to test file");
        }

        let parser = Parser::new(RegexFlavor::PCRE);
        let commands = parser
            .parse("s/foo/QUX/")
            .expect("Failed to parse substitution");
        let mut processor = StreamProcessor::new(commands);

        let result = processor.process_streaming_forced(test_file_path);
        assert!(result.is_ok(), "Processing should succeed");

        let diff = result.unwrap();
        assert_eq!(diff.changes.len(), 3, "Should have 3 line changes");

        let processed_content =
            fs::read_to_string(test_file_path).expect("Failed to read processed file");
        let expected = "QUX bar\nbaz QUX\nQUX foo\n";
        assert_eq!(processed_content, expected, "Content should be substituted");
    }

    #[test]
    fn test_streaming_global_substitution() {
        let dir = tempfile::tempdir().unwrap();
        let test_file_path = &dir.path().canonicalize().unwrap().join("input");
        let original_content = "foo foo foo\nbar foo bar\n";

        {
            let mut file = fs::File::create(test_file_path).expect("Failed to create test file");
            file.write_all(original_content.as_bytes())
                .expect("Failed to write to test file");
        }

        let parser = Parser::new(RegexFlavor::PCRE);
        let commands = parser
            .parse("s/foo/QUX/g")
            .expect("Failed to parse substitution");
        let mut processor = StreamProcessor::new(commands);

        let result = processor.process_streaming_forced(test_file_path);
        assert!(result.is_ok(), "Processing should succeed");

        let processed_content =
            fs::read_to_string(test_file_path).expect("Failed to read processed file");
        let expected = "QUX QUX QUX\nbar QUX bar\n";
        assert_eq!(
            processed_content, expected,
            "All occurrences should be substituted"
        );
    }

    #[test]
    fn test_streaming_numbered_substitution() {
        let dir = tempfile::tempdir().unwrap();
        let test_file_path = &dir.path().canonicalize().unwrap().join("input");
        let original_content = "foo foo foo foo\n";

        {
            let mut file = fs::File::create(test_file_path).expect("Failed to create test file");
            file.write_all(original_content.as_bytes())
                .expect("Failed to write to test file");
        }

        let parser = Parser::new(RegexFlavor::PCRE);
        let commands = parser
            .parse("s/foo/QUX/2")
            .expect("Failed to parse substitution");
        let mut processor = StreamProcessor::new(commands);

        let result = processor.process_streaming_forced(test_file_path);
        assert!(result.is_ok(), "Processing should succeed");

        let processed_content =
            fs::read_to_string(test_file_path).expect("Failed to read processed file");
        let expected = "foo QUX foo foo\n";
        assert_eq!(
            processed_content, expected,
            "Only 2nd occurrence should be substituted"
        );
    }

    #[test]
    fn test_streaming_case_insensitive() {
        let dir = tempfile::tempdir().unwrap();
        let test_file_path = &dir.path().canonicalize().unwrap().join("input");
        let original_content = "FOO bar Foo baz\n";

        {
            let mut file = fs::File::create(test_file_path).expect("Failed to create test file");
            file.write_all(original_content.as_bytes())
                .expect("Failed to write to test file");
        }

        let parser = Parser::new(RegexFlavor::PCRE);
        let commands = parser
            .parse("s/foo/QUX/gi")
            .expect("Failed to parse substitution");
        let mut processor = StreamProcessor::new(commands);

        let result = processor.process_streaming_forced(test_file_path);
        assert!(result.is_ok(), "Processing should succeed");

        let processed_content =
            fs::read_to_string(test_file_path).expect("Failed to read processed file");
        let expected = "QUX bar QUX baz\n";
        assert_eq!(
            processed_content, expected,
            "All case variants should be substituted"
        );
    }

    #[test]
    fn test_streaming_delete() {
        let dir = tempfile::tempdir().unwrap();
        let test_file_path = &dir.path().canonicalize().unwrap().join("input");
        let original_content = "line 1\nline 2\nline 3\n";

        {
            let mut file = fs::File::create(test_file_path).expect("Failed to create test file");
            file.write_all(original_content.as_bytes())
                .expect("Failed to write to test file");
        }

        let parser = Parser::new(RegexFlavor::PCRE);
        let commands = parser.parse(r"1,$d").expect("Failed to parse delete");
        let mut processor = StreamProcessor::new(commands);

        let result = processor.process_streaming_forced(test_file_path);
        assert!(result.is_ok(), "Processing should succeed");

        let diff = result.unwrap();
        assert_eq!(diff.changes.len(), 3, "Should track 3 deleted lines");

        let processed_content =
            fs::read_to_string(test_file_path).expect("Failed to read processed file");
        assert_eq!(processed_content, "", "All lines should be deleted");
    }

    #[test]
    fn test_streaming_print() {
        let dir = tempfile::tempdir().unwrap();
        let test_file_path = &dir.path().canonicalize().unwrap().join("input");
        let original_content = "line 1\nline 2\nline 3\n";

        {
            let mut file = fs::File::create(test_file_path).expect("Failed to create test file");
            file.write_all(original_content.as_bytes())
                .expect("Failed to write to test file");
        }

        let parser = Parser::new(RegexFlavor::PCRE);
        let commands = parser.parse(r"1,$p").expect("Failed to parse print");
        let mut processor = StreamProcessor::new(commands);

        let result = processor.process_streaming_forced(test_file_path);
        assert!(result.is_ok(), "Processing should succeed");

        let processed_content =
            fs::read_to_string(test_file_path).expect("Failed to read processed file");
        assert_eq!(
            processed_content, original_content,
            "File should be unchanged"
        );
    }
}
