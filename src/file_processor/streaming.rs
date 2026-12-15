use super::common::{PreviousRegex, display_changes, display_text, sed_regex, store_literals};
use crate::cli::RegexFlavor;
use crate::command::AddressPattern;
use crate::command::{Address, Command};
use crate::file_processor::common::{
    AddressContext, ChangeType, FileDiff, FileEffects, LineChange, MixedRangeKey, MixedRangeState,
    Origins, PatternEdit, PatternRangeState, Record, SelectedPrefix, SubstitutionEngine,
    contains_input_read, deleted_line, negated_step_end, original_line_text, output_line_text,
    source_line_content, write_record,
};
use crate::path_policy;
use anyhow::{Context, Result};
use std::collections::{HashMap, VecDeque};
use std::fs::File;
use std::io::{self, BufRead, BufReader, BufWriter, Read, Seek, Write};
use std::path::Path;
use tempfile::NamedTempFile;

enum RewriteDestination {
    InPlace,
    Replace,
}

/// A preview's source snapshot and the exact bytes selected for the rewrite.
pub struct PreparedRewrite {
    original: File,
    rewritten: NamedTempFile,
    destination: RewriteDestination,
}

impl PreparedRewrite {
    pub fn from_bytes(path: &Path, before: &[u8], after: &[u8]) -> Result<Self> {
        let parent = path.parent().unwrap_or(Path::new("."));
        let mut original = tempfile::tempfile_in(parent)?;
        original.write_all(before)?;
        let mut rewritten = NamedTempFile::new_in(parent)?;
        rewritten.write_all(after)?;
        Ok(Self {
            original,
            rewritten,
            destination: RewriteDestination::InPlace,
        })
    }

    pub fn verify(&mut self, path: &Path) -> Result<()> {
        self.original.rewind()?;
        let mut original = BufReader::new(&self.original);
        let mut current = BufReader::new(
            path_policy::open_input(path)
                .with_context(|| format!("Cannot recheck {} after preview", path.display()))?,
        );
        if !same_bytes(&mut original, &mut current)? {
            anyhow::bail!("{} changed after preview. Run sedx again.", path.display());
        }
        Ok(())
    }

    pub fn apply(mut self, path: &Path) -> Result<()> {
        self.verify(path)?;
        match self.destination {
            RewriteDestination::Replace => persist_rewrite(self.rewritten, path),
            RewriteDestination::InPlace => {
                let mut rewritten = self.rewritten.reopen()?;
                let mut destination = path_policy::open_output(path, false)?;
                io::copy(&mut rewritten, &mut destination)
                    .with_context(|| format!("Failed to write file: {}", path.display()))?;
                Ok(())
            }
        }
    }
}

fn same_bytes(left: &mut impl BufRead, right: &mut impl BufRead) -> io::Result<bool> {
    loop {
        let before = left.fill_buf()?;
        let after = right.fill_buf()?;
        let count = before.len().min(after.len());
        if before[..count] != after[..count] {
            return Ok(false);
        }
        if count == 0 {
            return Ok(before.len() == after.len());
        }
        left.consume(count);
        right.consume(count);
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
    byte_mode: bool,
    inner: W,
    pending_lf: bool,
    next_line: Option<usize>,
    collect_changes: bool,
    selected_prefixes: Option<Vec<SelectedPrefix>>,
}

struct PatternPosition<'a> {
    original_bytes: &'a str,
    terminated: bool,
    origins: &'a Origins,
    input_end: usize,
    output_start: Option<usize>,
}

fn read_source_line(reader: &mut impl BufRead, byte_mode: bool) -> Option<io::Result<String>> {
    if byte_mode {
        let mut data = Vec::new();
        return match reader.read_until(b'\n', &mut data) {
            Ok(0) => None,
            Ok(_) => Some(Ok(sed_regex::store(&data))),
            Err(error) => Some(Err(error)),
        };
    }
    let mut line = String::new();
    match reader.read_line(&mut line) {
        Ok(0) => None,
        Ok(_) => Some(Ok(line)),
        Err(error) => Some(Err(error)),
    }
}

impl<W> OutputWriter<W> {
    fn report_line(&self) -> Option<usize> {
        self.next_line.filter(|_| self.collect_changes)
    }
}

impl<W: Write> OutputWriter<W> {
    fn emit(&mut self, text: &str, terminated: bool) -> io::Result<()> {
        let decoded;
        let payload = if self.byte_mode {
            decoded = sed_regex::bytes(text);
            decoded.as_slice()
        } else {
            text.as_bytes()
        };
        write_record(
            &mut self.inner,
            &mut self.pending_lf,
            Record {
                text: payload,
                terminated,
            },
        )?;
        if let Some(next_line) = &mut self.next_line {
            *next_line += text.split('\n').count();
        }
        Ok(())
    }
    fn emit_added(&mut self, text: &str, changes: &mut Vec<LineChange>) -> Result<()> {
        let start = self.report_line();
        self.emit(text, true)?;
        if let Some(start) = start {
            changes.extend(
                text.split('\n')
                    .enumerate()
                    .map(|(index, content)| LineChange {
                        line_number: start + index,
                        change_type: ChangeType::Added,
                        content: content.to_owned(),
                        old_content: None,
                    }),
            );
        }
        Ok(())
    }
}

fn record_selected_pattern(
    spool: &mut Option<BufWriter<File>>,
    writer: &mut OutputWriter<impl Write>,
    input: std::ops::Range<usize>,
    output_start: Option<usize>,
    replacement: Option<usize>,
    report_replacement_source: bool,
) -> Result<()> {
    if let (Some(spool), Some(start), Some(end), Some(prefixes)) = (
        spool,
        output_start,
        writer.next_line,
        &mut writer.selected_prefixes,
    ) {
        serde_json::to_writer(
            spool,
            &PatternEdit {
                input,
                output: start - 1..end - 1,
                replacement: replacement.map(|line| line - 1),
                report_replacement_source,
                selection: Some(std::mem::take(prefixes)),
            },
        )?;
    }
    Ok(())
}

fn flatten_commands<'a>(
    commands: &'a [Command],
    entries: &mut Vec<(&'a Command, MixedRangeKey, usize)>,
    group: Option<(usize, usize)>,
) {
    for (command_index, command) in commands.iter().enumerate() {
        let index = entries.len();
        let key = match group {
            Some((command_index, start)) => MixedRangeKey {
                command_index,
                group_command_index: Some(index - start),
            },
            None => MixedRangeKey {
                command_index,
                group_command_index: None,
            },
        };
        entries.push((command, key, 0));
        if let Command::Group { commands, .. } = command {
            flatten_commands(
                commands,
                entries,
                group.or(Some((command_index, index + 1))),
            );
        }
        entries[index].2 = entries.len();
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
    hold_terminated: bool,
    hold_origins: Origins,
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
    effects: FileEffects,
    preview_selection: bool,
    pattern_edits: Option<BufWriter<File>>,
    change_records: Option<BufWriter<File>>,
}

impl StreamProcessor {
    pub fn new(commands: Vec<Command>) -> Self {
        Self {
            commands,
            hold_space: String::new(),
            hold_terminated: true,
            hold_origins: Origins::default(),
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
            effects: FileEffects::default(),
            preview_selection: false,
            pattern_edits: None,
            change_records: None,
        }
    }

    pub fn with_regex_flavor(mut commands: Vec<Command>, regex_flavor: RegexFlavor) -> Self {
        store_literals(&mut commands, regex_flavor);
        let mut processor = Self::new(commands);
        processor.sub_engine = SubstitutionEngine::new(regex_flavor);
        processor
    }

    /// Share regex history with the other inputs in this script execution.
    pub fn with_previous_regex(mut self, previous: PreviousRegex) -> Self {
        self.sub_engine.set_previous_regex(previous);
        self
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

    fn emit_added(
        &mut self,
        writer: &mut OutputWriter<impl Write>,
        changes: &mut Vec<LineChange>,
        text: &str,
    ) -> Result<()> {
        if writer.collect_changes {
            self.flush_buffer_to_changes(changes);
            self.context_lines_to_read = self.context_size;
        }
        writer.emit_added(text, changes)?;
        self.effects.edited = true;
        Ok(())
    }

    fn write_appended_lines(
        &mut self,
        writer: &mut OutputWriter<impl Write>,
        changes: &mut Vec<LineChange>,
        appended_after: &mut Vec<&str>,
    ) -> Result<()> {
        for text in appended_after.drain(..) {
            self.emit_added(writer, changes, text)
                .context("Failed to write appended text")?;
        }
        Ok(())
    }

    #[allow(dead_code, reason = "public library API also compiled into the CLI")]
    pub fn without_changes(mut self) -> Self {
        self.collect_changes = false;
        self
    }

    #[allow(dead_code, reason = "public library API also compiled into the CLI")]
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
                destination: RewriteDestination::Replace,
            }),
        ))
    }

    #[allow(dead_code, reason = "only the CLI reports read-only selections")]
    pub(crate) fn with_read_only_selection_preview(mut self) -> Self {
        self.preview_selection = true;
        self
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
        let parent = path.parent().unwrap_or(Path::new("."));
        let edits = BufWriter::new(tempfile::tempfile_in(parent)?);
        if !self.no_default_output {
            self.change_records = Some(BufWriter::new(tempfile::tempfile_in(parent)?));
        }
        self.pattern_edits = Some(edits);
        let result = self.process_seekable_stream(
            &mut reader,
            writer,
            &path.to_string_lossy(),
            !self.no_default_output,
        );
        let edits = self.pattern_edits.take();
        let changes = self.change_records.take();
        let mut diff = result?;
        let preserve_input = self.effects.preserves_input(self.no_default_output);
        if preserve_input && !self.effects.reports_selection(self.preview_selection)
            || self.preserve_filename_only_input
                && !contains_input_read(&self.commands)
                && rewritten.as_file().metadata()?.len() == 0
        {
            diff.changes.clear();
            return Ok((diff, false));
        }
        reader.rewind()?;
        let mut output = BufReader::new(rewritten.reopen()?);
        if self.rewrite_matches_input(&mut reader, &mut output)? {
            diff.changes.clear();
            return Ok((diff, false));
        }
        reader.rewind()?;
        output.rewind()?;
        let mut edits = edits
            .expect("the preview owns its pattern edit spool")
            .into_inner()?;
        edits.rewind()?;
        let edit_records =
            serde_json::Deserializer::from_reader(BufReader::new(edits)).into_iter::<PatternEdit>();
        // A byte-identical result can include arbitrarily many cancelling
        // edits. Only load change records after the comparison finds a write.
        if let Some(changes) = changes {
            let mut change_file = changes.into_inner()?;
            change_file.rewind()?;
            diff.changes = serde_json::Deserializer::from_reader(BufReader::new(change_file))
                .into_iter::<LineChange>()
                .collect::<serde_json::Result<_>>()?;
        }
        let has_cycle_changes = diff
            .changes
            .iter()
            .any(|change| change.change_type != ChangeType::Unchanged);
        if !has_cycle_changes {
            diff.changes.clear();
            compare_rewrite_lines(reader, output, edit_records, Some(on_change))?;
        }
        Ok((diff, !preserve_input && !self.preview_selection))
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

        let mut reader = BufReader::new(input_file);
        let writer = BufWriter::new(temp_file.as_file());
        let source_name = file_path.to_string_lossy();
        let mut diff = if has_stepped_change(&self.commands) {
            self.process_seekable_stream(&mut reader, writer, &source_name, self.collect_changes)
        } else {
            self.process_reader_to_writer(&mut reader, writer, &source_name)
        }?;

        if self.effects.preserves_input(self.no_default_output) {
            diff.changes.clear();
            return Ok((diff, false));
        }
        let quit_flush = self.effects.quit_added_lf && !self.no_default_output;
        if (quit_flush || !self.dry_run)
            && !(self.preserve_filename_only_input && temp_file.as_file().metadata()?.len() == 0)
        {
            reader.rewind()?;
            if self.rewrite_matches_input(&mut reader, &mut BufReader::new(temp_file.reopen()?))? {
                if quit_flush {
                    diff.changes.clear();
                }
            } else if !self.dry_run {
                persist_rewrite(temp_file, file_path)?;
            }
        }

        Ok((diff, false))
    }

    fn rewrite_matches_input(
        &self,
        input: &mut (impl BufRead + Seek),
        output: &mut BufReader<File>,
    ) -> io::Result<bool> {
        if self.effects.quit_added_lf && !self.no_default_output {
            // Compare without the stdout-only flush. If other bytes changed,
            // the complete output (including the LF) is the rewrite.
            let len = output.get_ref().metadata()?.len();
            if same_bytes(input, &mut (&mut *output).take(len - 1))? {
                return Ok(true);
            }
            input.rewind()?;
            output.rewind()?;
        }
        same_bytes(input, output)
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
            let initial_hold_terminated = self.hold_terminated;
            let initial_hold_origins = self.hold_origins.clone();
            stepped_changes.finding_endpoints = true;
            let previous = self.sub_engine.previous_regex();
            let scan = PreviousRegex::scan(previous, || {
                self.process_stream(
                    &mut reader,
                    io::sink(),
                    source_name,
                    false,
                    &mut stepped_changes,
                )
            });
            self.hold_space = initial_hold_space;
            self.hold_terminated = initial_hold_terminated;
            self.hold_origins = initial_hold_origins;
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

    fn spool_changes(&mut self, changes: &mut Vec<LineChange>) -> Result<()> {
        if let Some(records) = &mut self.change_records {
            if self.sub_engine.byte_mode() {
                display_changes(changes);
            }
            for change in changes.drain(..) {
                serde_json::to_writer(&mut *records, &change)?;
            }
        }
        Ok(())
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
        self.effects = FileEffects::default();
        self.context_lines_to_read = 0;
        self.context_buffer.clear();
        self.pattern_range_states.clear();
        self.mixed_range_states.clear();
        let mut negated_step_changes = HashMap::new();
        let track_edits = self.pattern_edits.is_some() && !stepped_changes.finding_endpoints;
        self.sub_engine.reset_search();
        let byte_mode = self.sub_engine.byte_mode();
        let mut writer = OutputWriter {
            byte_mode,
            inner: writer,
            pending_lf: false,
            next_line: (collect_changes || track_edits).then_some(1),
            selected_prefixes: (track_edits && self.no_default_output).then(Vec::new),
            collect_changes,
        };
        let mut line_num = 0;
        let mut changes: Vec<LineChange> = Vec::new();
        let mut printed_lines = (!stepped_changes.finding_endpoints).then(Vec::new);
        let commands = self.commands.clone(); // Clone once per stream
        let mut entries = Vec::new();
        flatten_commands(&commands, &mut entries, None);

        let mut lines = std::iter::from_fn(|| read_source_line(&mut reader, byte_mode)).peekable();
        let mut reported_filename = false;
        let mut unchanged_cycles = true;

        'outer: while let Some(line_result) = lines.next() {
            if collect_changes {
                self.spool_changes(&mut changes)?;
            }
            let mut original_bytes =
                line_result.with_context(|| format!("Failed to read line from {}", source_name))?;

            line_num += 1;
            self.current_line = line_num;
            self.current_is_last_line = lines.peek().is_none();

            let mut pattern_terminated = original_bytes.ends_with('\n');
            let mut pattern_origins = Origins::input(line_num - 1);
            let mut processed_line = source_line_content(&original_bytes).to_owned();
            let mut current_original_line = processed_line.clone();
            let mut output_start = writer.next_line;
            let mut input_start = line_num - 1;
            if let Some(prefixes) = &mut writer.selected_prefixes {
                prefixes.clear();
            }
            let mut skip_line = false;
            let mut appended_after = Vec::new();
            let mut should_quit_after_line = false;
            let mut flush_on_quit = false;
            let mut terminate_after_line = false;
            let mut suppress_default_output = false;
            let mut change_replacement = None;
            let mut replacement_position = None;
            let mut report_replacement_source = false;
            let mut pattern_output_line = None;

            let mut next_index = 0;
            while let Some(&(cmd, range_key, end_index)) = entries.get(next_index) {
                next_index += 1;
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
                            let (result, matched) = self.sub_engine.apply_with_origins(
                                &processed_line,
                                pattern,
                                replacement,
                                flags,
                                &mut pattern_origins,
                            )?;
                            processed_line = result;

                            if matched && flags.print {
                                self.emit_explicit_print(
                                    &mut writer,
                                    &mut printed_lines,
                                    Record {
                                        text: &processed_line,
                                        terminated: pattern_terminated,
                                    },
                                    &pattern_origins,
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
                            break;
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
                                Record {
                                    text: &processed_line,
                                    terminated: pattern_terminated,
                                },
                                &pattern_origins,
                            )?;
                        }
                    }
                    Command::Insert { text, address }
                        if self.address_matches_current(address, &processed_line) =>
                    {
                        self.emit_added(&mut writer, &mut changes, text)
                            .context("Failed to write inserted text")?;
                    }
                    Command::Append { text, address }
                        if self.address_matches_current(address, &processed_line) =>
                    {
                        appended_after.push(text.as_str());
                    }
                    Command::Change { text, range } => {
                        let negated_step_end = negated_step_end(range);
                        let should_apply = if let Some(end) = negated_step_end {
                            !self.step_start_range_contains(
                                &range.0,
                                end,
                                &processed_line,
                                negated_step_changes.entry(range_key).or_insert(false),
                            )
                        } else {
                            self.should_apply_command_with_range(&processed_line, range, range_key)?
                        };
                        if should_apply {
                            if self.range_ends_here(
                                range,
                                range_key,
                                &processed_line,
                                stepped_changes,
                            ) {
                                replacement_position = writer.next_line;
                                report_replacement_source = negated_step_end.is_some();
                                let replacement_line = writer.report_line();
                                writer
                                    .emit(text, true)
                                    .with_context(|| "Failed to write changed line")?;
                                change_replacement = replacement_line.map(|line| {
                                    (
                                        line,
                                        text,
                                        is_bounded_step(range) || negated_step_end.is_some(),
                                    )
                                });
                            }
                            skip_line = true;
                            break;
                        }
                    }
                    Command::Quit { address }
                        if address.as_ref().is_none_or(|address| {
                            self.address_matches_current(address, &processed_line)
                        }) =>
                    {
                        should_quit_after_line = true;
                        flush_on_quit = true;
                        break;
                    }
                    Command::QuitWithoutPrint { address }
                        if address.as_ref().is_none_or(|address| {
                            self.address_matches_current(address, &processed_line)
                        }) =>
                    {
                        should_quit_after_line = true;
                        skip_line = true;
                        appended_after.clear();
                        break;
                    }
                    Command::DeleteFirstLine { range } => {
                        let applies = match range {
                            Some(range) => self.should_apply_command_with_range(
                                &processed_line,
                                range,
                                range_key,
                            )?,
                            None => true,
                        };
                        if applies {
                            let Some(offset) = processed_line.find('\n') else {
                                skip_line = true;
                                break;
                            };
                            processed_line.drain(..=offset);
                            pattern_origins.discard_prefix(offset + 1);
                            next_index = 0;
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
                            self.effects.edited |= processed_line != current_original_line
                                || original_bytes.ends_with('\n') != pattern_terminated;
                            if !self.no_default_output {
                                pattern_output_line = writer.next_line;
                                writer
                                    .emit(&processed_line, pattern_terminated)
                                    .with_context(|| "Failed to write next output line")?;
                            }
                            self.effects.input_read = true;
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
                                                terminated: pattern_terminated,
                                                origins: &pattern_origins,
                                                input_end: line_num,
                                                output_start: pattern_output_line,
                                            },
                                            current_original_line,
                                            processed_line,
                                        );
                                    }
                                    record_selected_pattern(
                                        &mut self.pattern_edits,
                                        &mut writer,
                                        input_start..line_num,
                                        output_start,
                                        None,
                                        false,
                                    )?;
                                    input_start = line_num;
                                    line_num += 1;
                                    self.current_line = line_num;
                                    self.current_is_last_line = lines.peek().is_none();
                                    original_bytes = next_line;
                                    pattern_terminated = original_bytes.ends_with('\n');
                                    pattern_origins = Origins::input(line_num - 1);
                                    processed_line =
                                        source_line_content(&original_bytes).to_owned();
                                    current_original_line = processed_line.clone();
                                    unchanged_cycles = false;
                                    self.write_appended_lines(
                                        &mut writer,
                                        &mut changes,
                                        &mut appended_after,
                                    )?;
                                    pattern_output_line = None;
                                    output_start = writer.next_line;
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
                            self.effects.input_read = true;
                            match lines.next() {
                                Some(next_result) => {
                                    let next_line = next_result.with_context(|| {
                                        format!("Failed to read line from {}", source_name)
                                    })?;
                                    line_num += 1;
                                    self.current_line = line_num;
                                    self.current_is_last_line = lines.peek().is_none();
                                    self.write_appended_lines(
                                        &mut writer,
                                        &mut changes,
                                        &mut appended_after,
                                    )?;
                                    current_original_line.push('\n');
                                    let next_content = source_line_content(&next_line);
                                    current_original_line.push_str(next_content);
                                    processed_line.push('\n');
                                    pattern_origins.append(
                                        processed_line.len(),
                                        &Origins::input(line_num - 1),
                                    );
                                    processed_line.push_str(next_content);
                                    pattern_terminated = next_line.ends_with('\n');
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
                            let first_line = Record {
                                text: processed_line.as_str(),
                                terminated: pattern_terminated,
                            }
                            .first();
                            self.emit_explicit_print(
                                &mut writer,
                                &mut printed_lines,
                                first_line,
                                &pattern_origins,
                            )?;
                        }
                    }
                    Command::PrintLineNumber { range } => {
                        let should_apply = range.as_ref().is_none_or(|address| {
                            self.address_matches_current(address, &processed_line)
                        });
                        if should_apply {
                            self.effects.metadata = true;
                            let line_number = self.current_line.to_string();
                            self.record_print(&mut printed_lines, &line_number);
                        }
                    }
                    Command::PrintFilename { range } => {
                        let should_apply = range.as_ref().is_none_or(|address| {
                            self.address_matches_current(address, &processed_line)
                        });
                        if should_apply {
                            self.effects.metadata = true;
                            reported_filename = true;
                            let name = if byte_mode {
                                sed_regex::store(source_name.as_bytes())
                            } else {
                                source_name.to_owned()
                            };
                            self.record_print(&mut printed_lines, &name);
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
                            self.hold_space.clone_from(&processed_line);
                            self.hold_terminated = pattern_terminated;
                            self.hold_origins.clone_from(&pattern_origins);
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
                            self.hold_space.push('\n');
                            self.hold_origins
                                .append(self.hold_space.len(), &pattern_origins);
                            self.hold_space.push_str(&processed_line);
                            self.hold_terminated = pattern_terminated;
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
                        if should_apply {
                            processed_line.clone_from(&self.hold_space);
                            pattern_terminated = self.hold_terminated;
                            pattern_origins.clone_from(&self.hold_origins);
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
                        if should_apply {
                            processed_line.push('\n');
                            pattern_origins.append(processed_line.len(), &self.hold_origins);
                            processed_line.push_str(&self.hold_space);
                            pattern_terminated = self.hold_terminated;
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
                            std::mem::swap(&mut pattern_origins, &mut self.hold_origins);
                            std::mem::swap(&mut pattern_terminated, &mut self.hold_terminated);
                        }
                    }
                    Command::ClearPatternSpace { range } => {
                        self.clear_pattern_space(range.as_ref(), &mut processed_line);
                    }
                    Command::Group { range, .. } => {
                        if let Some(range) = range
                            && !self.should_apply_command_with_range(
                                &processed_line,
                                range,
                                range_key,
                            )?
                        {
                            next_index = end_index;
                        }
                    }
                    _ => {
                        // Ignore other commands in streaming for now
                    }
                }
            }

            self.effects.quit |= should_quit_after_line;
            self.effects.edited |= (skip_line && !should_quit_after_line)
                || processed_line != current_original_line
                || original_bytes.ends_with('\n') != pattern_terminated;
            unchanged_cycles &= !skip_line
                && current_original_line == processed_line
                && original_bytes.ends_with('\n') == pattern_terminated
                && !current_original_line.contains('\n')
                && !suppress_default_output;
            let discarded_with_selection = skip_line
                && writer
                    .selected_prefixes
                    .as_ref()
                    .is_some_and(|prefixes| !prefixes.is_empty());
            if skip_line {
                let input_start = line_num + 1 - current_original_line.split('\n').count();
                if track_edits
                    && !discarded_with_selection
                    && let (Some(edits), Some(start), Some(end)) =
                        (&mut self.pattern_edits, output_start, writer.next_line)
                {
                    serde_json::to_writer(
                        edits,
                        &PatternEdit {
                            input: input_start - 1..line_num,
                            output: start - 1..end - 1,
                            replacement: replacement_position.map(|line| line - 1),
                            report_replacement_source,
                            selection: None,
                        },
                    )?;
                }
                if collect_changes {
                    self.flush_buffer_to_changes(&mut changes);
                    let originals = current_original_line.split('\n');
                    if let Some((output_line, replacement, stepped)) = change_replacement {
                        let new = replacement.split('\n');
                        if originals.clone().ne(new.clone()) || !original_bytes.ends_with('\n') {
                            let edit = PatternEdit {
                                input: input_start - 1..line_num,
                                output: output_line - 1..output_line - 1 + new.clone().count(),
                                replacement: Some(output_line - 1),
                                report_replacement_source: stepped,
                                selection: None,
                            };
                            changes.extend(
                                edit.changes(originals.map(str::to_owned), new.map(str::to_owned)),
                            );
                        }
                    } else {
                        changes.extend((input_start..).zip(originals).map(
                            |(line_number, original)| {
                                deleted_line(line_number, original.to_owned())
                            },
                        ));
                    }
                    self.context_lines_to_read = self.context_size;
                }
            } else {
                let has_append = !appended_after.is_empty();
                let terminated = pattern_terminated || flush_on_quit;
                if !self.no_default_output && !suppress_default_output {
                    self.effects.quit_added_lf =
                        flush_on_quit && !pattern_terminated && !has_append;
                    pattern_output_line = writer.next_line;
                    writer
                        .emit(&processed_line, terminated)
                        .with_context(|| "Failed to write to writer")?;
                }

                if collect_changes && !self.no_default_output {
                    self.record_line_change(
                        &mut changes,
                        PatternPosition {
                            original_bytes: &original_bytes,
                            // The queued output materializes the pending LF.
                            terminated: terminated || has_append,
                            origins: &pattern_origins,
                            input_end: line_num,
                            output_start: pattern_output_line,
                        },
                        current_original_line,
                        processed_line,
                    );
                }
            }

            // At EOF, n finishes the current cycle. Its queued output
            // belongs to the same selection as the last suppressed pattern.
            if self.no_default_output && suppress_default_output {
                self.write_appended_lines(&mut writer, &mut changes, &mut appended_after)?;
            }
            if !skip_line || discarded_with_selection {
                record_selected_pattern(
                    &mut self.pattern_edits,
                    &mut writer,
                    input_start..line_num,
                    output_start,
                    replacement_position,
                    report_replacement_source,
                )?;
            }
            self.write_appended_lines(&mut writer, &mut changes, &mut appended_after)?;

            if should_quit_after_line {
                if flush_on_quit && writer.pending_lf {
                    writer.inner.write_all(b"\n")?;
                    writer.pending_lf = false;
                    self.effects.quit_added_lf = true;
                }
                if track_edits
                    && let (Some(edits), Some(output)) = (&mut self.pattern_edits, writer.next_line)
                {
                    serde_json::to_writer(
                        edits,
                        &PatternEdit {
                            input: line_num..line_num,
                            output: output - 1..output - 1,
                            replacement: None,
                            report_replacement_source: false,
                            selection: None,
                        },
                    )?;
                }
                if collect_changes && !self.effects.preserves_input(self.no_default_output) {
                    self.flush_buffer_to_changes(&mut changes);
                    for remaining in lines.by_ref() {
                        let original = remaining
                            .with_context(|| format!("Failed to read line from {}", source_name))?;
                        line_num += 1;
                        changes.push(deleted_line(
                            line_num,
                            source_line_content(&original).to_owned(),
                        ));
                        self.spool_changes(&mut changes)?;
                    }
                }
                break 'outer;
            }

            if terminate_after_line {
                break 'outer;
            }
        }

        self.sub_engine.check_search()?;
        if byte_mode && self.change_records.is_none() {
            display_changes(&mut changes);
        }
        // Buffered lines are waiting for a later change to make them context.
        self.context_buffer.clear();
        if collect_changes {
            self.spool_changes(&mut changes)?;
        }
        writer
            .inner
            .flush()
            .with_context(|| "Failed to flush writer")?;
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
    ) {
        let line_changed = processed_line != current_original_line
            || position.original_bytes.ends_with('\n') != position.terminated;
        let single_source = position.origins.sources(&processed_line);
        if line_changed
            && (processed_line.contains('\n')
                || current_original_line.contains('\n')
                || single_source.as_slice() != [Some(position.input_end - 1)]
                || processed_line.is_empty() && !position.terminated)
        {
            let old: Vec<_> = position.original_bytes.split_inclusive('\n').collect();
            let input_start = position.input_end - old.len();
            let output_start = position.output_start.unwrap_or(input_start + 1) - 1;
            let sources = single_source;
            let mut new_text = processed_line;
            if position.terminated {
                new_text.push('\n');
            }
            let new: Vec<_> = new_text.split_inclusive('\n').collect();
            let edit = PatternEdit {
                input: input_start..position.input_end,
                output: output_start..output_start + new.len(),
                replacement: None,
                report_replacement_source: false,
                selection: Some(vec![SelectedPrefix {
                    output_start,
                    sources,
                }]),
            };
            for change in edit.selected_changes(
                &old,
                &new,
                self.context_size > 0,
                |line| source_line_content(line).to_owned(),
                |line| source_line_content(line).to_owned(),
            ) {
                self.record_output_change(changes, change);
            }
            return;
        }

        let line_num = position.output_start.unwrap_or(position.input_end);
        if line_changed || self.context_size > 0 && !processed_line.contains('\n') {
            self.record_output_change(
                changes,
                LineChange {
                    line_number: line_num,
                    change_type: if line_changed {
                        ChangeType::Modified
                    } else {
                        ChangeType::Unchanged
                    },
                    content: processed_line,
                    old_content: line_changed.then_some(current_original_line),
                },
            );
        } else if self.context_size > 0 {
            for (index, content) in processed_line.split('\n').enumerate() {
                self.record_output_change(
                    changes,
                    LineChange {
                        line_number: line_num + index,
                        change_type: ChangeType::Unchanged,
                        content: content.to_owned(),
                        old_content: None,
                    },
                );
            }
        }
    }

    fn record_output_change(&mut self, changes: &mut Vec<LineChange>, change: LineChange) {
        if change.change_type != ChangeType::Unchanged {
            self.flush_buffer_to_changes(changes);
            changes.push(change);
            self.context_lines_to_read = self.context_size;
        } else if self.context_lines_to_read > 0 {
            changes.push(change);
            self.context_lines_to_read -= 1;
        } else {
            self.context_buffer
                .push_back((change.line_number, change.content, change.change_type));
            if self.context_buffer.len() > self.context_size {
                self.context_buffer.pop_front();
            }
        }
    }

    fn emit_explicit_print(
        &mut self,
        writer: &mut OutputWriter<impl Write>,
        printed_lines: &mut Option<Vec<String>>,
        record: Record<&str>,
        origins: &Origins,
    ) -> Result<()> {
        self.effects.selected = true;
        if self.no_default_output {
            if let (Some(prefixes), Some(output)) =
                (&mut writer.selected_prefixes, writer.next_line)
            {
                prefixes.push(SelectedPrefix {
                    output_start: output - 1,
                    sources: origins.sources(record.text),
                });
            }
            writer
                .emit(record.text, record.terminated)
                .context("Failed to write explicitly selected line")?;
        }
        self.record_print(printed_lines, record.text);
        Ok(())
    }

    fn record_print(&self, printed_lines: &mut Option<Vec<String>>, line: &str) {
        if let Some(printed_lines) = printed_lines {
            let display = display_text(line, self.sub_engine.byte_mode());
            if self.print_line_to_stdout {
                println!("{}", display);
            }
            printed_lines.push(display);
        }
    }

    fn check_pattern_range(
        &mut self,
        line: &str,
        start_pat: AddressPattern<'_>,
        end_pat: Option<AddressPattern<'_>>,
        range_key: MixedRangeKey,
    ) -> Result<bool> {
        let state = self
            .pattern_range_states
            .entry(range_key)
            .or_insert(PatternRangeState::LookingForStart);

        let in_range = match state {
            PatternRangeState::LookingForStart => {
                if self.sub_engine.matches_pattern(start_pat, line)? {
                    *state = PatternRangeState::InRange;
                    true
                } else {
                    false
                }
            }
            PatternRangeState::InRange => {
                let ends_here = match end_pat {
                    Some(pattern) => self.sub_engine.matches_pattern(pattern, line)?,
                    None => self.current_is_last_line,
                };
                if ends_here {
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
        start_pat: AddressPattern<'_>,
        end_line: usize,
        range_key: MixedRangeKey,
    ) -> Result<bool> {
        let state = self
            .mixed_range_states
            .entry(range_key)
            .or_insert(MixedRangeState::LookingForPattern);

        // An enclosing group can skip the exact closing line.
        if matches!(state, MixedRangeState::InRangeUntilLine { target_line } if self.current_line > *target_line)
        {
            *state = MixedRangeState::LookingForPattern;
        }
        let in_range = match state {
            MixedRangeState::LookingForPattern
                if self.sub_engine.matches_pattern(start_pat, line)? =>
            {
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
        end_pat: AddressPattern<'_>,
        range_key: MixedRangeKey,
    ) -> Result<bool> {
        let state = self.mixed_range_states.entry(range_key).or_insert_with(|| {
            if start_line == 0 {
                // A zero-start range is already open when the first line is read.
                MixedRangeState::InRangeUntilPattern
            } else {
                MixedRangeState::LookingForPattern
            }
        });

        let in_range = match state {
            MixedRangeState::LookingForPattern if self.current_line >= start_line => {
                *state = MixedRangeState::InRangeUntilPattern;
                true
            }
            MixedRangeState::LookingForPattern => false,
            MixedRangeState::InRangeUntilPattern => {
                if self.sub_engine.matches_pattern(end_pat, line)? {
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
        pattern: AddressPattern<'_>,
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

        if !self.sub_engine.matches_pattern(pattern, line)? {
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

    fn step_start_range_contains(
        &self,
        start: &Address,
        end: &Address,
        line: &str,
        open: &mut bool,
    ) -> bool {
        let past_end = matches!(end, Address::LineNumber(end) if self.current_line > *end);
        if *open && past_end {
            // A group can skip the closing line. GNU sed closes the active
            // range on this visit and only looks for a start on a later visit.
            *open = false;
            return false;
        }
        let selected = *open || self.address_matches_current(start, line);
        *open = selected && !past_end && !self.address_matches_current(end, line);
        selected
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
        self.sub_engine.matches_address(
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
            (LastLine, Pattern(_) | RangeEndPattern(_) | Regex { .. }) => false,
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
                            | MixedRangeState::InRangeUntilPattern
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
        let regex_selection = match (start.pattern(), end.pattern(), start, end) {
            (Some(pattern), _, _, _) if start == end => {
                self.sub_engine.matches_pattern(pattern, line)
            }
            (Some(first), Some(last), _, _) => {
                self.check_pattern_range(line, first, Some(last), range_key)
            }
            (Some(first), _, _, LastLine) => self.check_pattern_range(line, first, None, range_key),
            (Some(first), _, _, LineNumber(last)) => {
                self.check_mixed_pattern_to_line(line, first, *last, range_key)
            }
            (Some(first), _, _, Relative { offset, .. }) => {
                self.check_relative_range(line, first, *offset, range_key)
            }
            (_, Some(last), LineNumber(first), _) => {
                self.check_mixed_line_to_pattern(line, *first, last, range_key)
            }
            (_, Some(last), FirstLine, _) => {
                self.check_mixed_line_to_pattern(line, 0, last, range_key)
            }
            _ => match (start, end) {
                (FirstLine, FirstLine) => Ok(self.address_matches_current(start, line)),
                (LineNumber(start), LineNumber(end)) => {
                    Ok(self.current_line >= *start && self.current_line <= *start.max(end))
                }
                (LineNumber(start), Relative { offset, .. }) => {
                    let end = start.saturating_add_signed(*offset);
                    Ok(((*start).min(end)..=(*start).max(end)).contains(&self.current_line))
                }
                (
                    LastLine,
                    LastLine
                    | LineNumber(_)
                    | Pattern(_)
                    | RangeEndPattern(_)
                    | Regex { .. }
                    | Relative { .. },
                ) => Ok(self.current_is_last_line),
                (LineNumber(start), LastLine) => Ok(self.current_line >= *start),
                (Step { start, step }, LineNumber(end)) => {
                    Ok(self.current_line <= *end && self.check_stepping(*start, *step))
                }
                (Step { start, step }, _) | (_, Step { start, step }) => {
                    Ok(self.check_stepping(*start, *step))
                }
                _ => Ok(false),
            },
        };
        regex_selection.map(|selected| selected ^ negated)
    }
}

fn compare_rewrite_lines(
    mut input: impl BufRead,
    mut output: impl BufRead,
    mut edits: impl Iterator<Item = serde_json::Result<PatternEdit>>,
    mut on_change: Option<&mut dyn FnMut(LineChange) -> Result<()>>,
) -> Result<bool> {
    let mut changed = false;
    let mut original = Vec::new();
    let mut rewritten = Vec::new();

    // Compare by line position so the preview needs no whole-file alignment.
    // Keep endings in the comparison to detect newline-only rewrites.
    let mut next_edit = edits.next().transpose()?;
    let mut input_index = 0;
    let mut output_index = 0;

    loop {
        if let Some(edit) = &next_edit
            && input_index == edit.input.start
            && output_index == edit.output.start
        {
            let old = read_rewrite_region(&mut input, edit.input.len())?;
            let new = read_rewrite_region(&mut output, edit.output.len())?;
            input_index = edit.input.end;
            output_index = edit.output.end;
            if edit.selection.is_some() {
                for change in edit.selected_changes(
                    &old,
                    &new,
                    false,
                    |line| original_line_text(line),
                    |line| output_line_text(line),
                ) {
                    let Some(on_change) = on_change.as_mut() else {
                        return Ok(true);
                    };
                    on_change(change)?;
                    changed = true;
                }
            } else if old != new || edit.replacement.is_none() {
                for change in edit.changes(
                    old.iter().map(|line| original_line_text(line)),
                    new.iter().map(|line| output_line_text(line)),
                ) {
                    let Some(on_change) = on_change.as_mut() else {
                        return Ok(true);
                    };
                    on_change(change)?;
                    changed = true;
                }
            }
            next_edit = edits.next().transpose()?;
            continue;
        }

        original.clear();
        rewritten.clear();
        if next_edit
            .as_ref()
            .is_none_or(|edit| input_index < edit.input.start)
        {
            input.read_until(b'\n', &mut original)?;
        }
        if next_edit
            .as_ref()
            .is_none_or(|edit| output_index < edit.output.start)
        {
            output.read_until(b'\n', &mut rewritten)?;
        }
        input_index += usize::from(!original.is_empty());
        output_index += usize::from(!rewritten.is_empty());
        let original_content = original.strip_suffix(b"\n").unwrap_or(&original);
        let rewritten_content = rewritten.strip_suffix(b"\n").unwrap_or(&rewritten);
        let (change_type, content, old_content) = match (original.is_empty(), rewritten.is_empty())
        {
            (true, true) => break,
            (true, false) => (ChangeType::Added, rewritten_content, None),
            (false, true) => (ChangeType::Deleted, original_content, None),
            (false, false) if original == rewritten => {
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
            line_number: if change_type == ChangeType::Deleted {
                input_index
            } else {
                output_index
            },
            change_type,
            content: String::from_utf8_lossy(content).into_owned(),
            old_content,
        })?;
        changed = true;
    }
    Ok(changed)
}

fn read_rewrite_region(reader: &mut impl BufRead, len: usize) -> Result<Vec<Vec<u8>>> {
    let mut lines = Vec::new();
    for _ in 0..len {
        let mut line = Vec::new();
        if reader.read_until(b'\n', &mut line)? == 0 {
            break;
        }
        lines.push(line);
    }
    Ok(lines)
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
