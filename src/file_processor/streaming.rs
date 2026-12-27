use super::common::{
    PreparedScript, PreviousRegex, display_changes, display_text, list_pattern, sed_regex,
};
use crate::batch_resources::{ApplySpace, ClosedScratch, ScratchBudget, ScratchFile, ScratchSpool};
use crate::cli::RegexFlavor;
use crate::command::{Command, CommandAddress};
use crate::diff_formatter::{ChangeRecords, ReportPrints, StreamingReport};
use crate::file_processor::common::spool::{read_edit, write_edit};
use crate::file_processor::common::{
    AddressContext, ChangeType, FileDiff, FileEffects, FileReport, LineChange, Origins,
    PatternEdit, RangeMatch, RangeState, Record, SelectedPrefix, SubstitutionEngine,
    contains_input_read, deleted_line, flatten_commands, original_line_text, output_line_text,
    source_line_content, write_record,
};
use crate::file_processor::in_memory::WriteOutputs;
use crate::path_policy;
use crate::terminal_text::{visible, visible_path};
use anyhow::{Context, Result};
use std::borrow::Cow;
use std::collections::{HashSet, VecDeque};
use std::fs::File;
use std::io::{self, BufRead, BufReader, BufWriter, Read, Seek, Write};
use std::path::Path;
use std::sync::Arc;

/// A preview's source snapshot and the exact bytes selected for the rewrite.
pub struct PreparedRewrite {
    original: ClosedScratch,
    rewritten: ClosedScratch,
    input_binding: path_policy::OperandBinding,
}

impl PreparedRewrite {
    #[allow(dead_code, reason = "library entry point")]
    pub fn from_bytes(path: &Path, before: &[u8], after: &[u8]) -> Result<Self> {
        let (_, binding) = path_policy::open_input_snapshot(path, None)?;
        Self::from_snapshot(path, before, after, binding, &ScratchBudget::default())
    }

    pub(crate) fn from_snapshot(
        path: &Path,
        before: &[u8],
        after: &[u8],
        input_binding: path_policy::OperandBinding,
        budget: &ScratchBudget,
    ) -> Result<Self> {
        let (mut original, mut rewritten) = budget.rewrite_files(path, input_binding.parent)?;
        original.write_all(before)?;
        rewritten.write_all(after)?;
        Ok(Self {
            original: original.seal()?,
            rewritten: rewritten.seal()?,
            input_binding,
        })
    }

    #[allow(dead_code, reason = "public library entry point")]
    pub fn original_for_backup(&self) -> Result<File> {
        self.original.open()
    }

    pub(crate) fn backup_source(&self) -> crate::backup_manager::BackupSource<'_> {
        crate::backup_manager::BackupSource::Scratch(&self.original)
    }

    fn open_target(&self, directory: &File, path: &Path) -> Result<File> {
        let target = path_policy::open_edit_target_in(directory, path)
            .with_context(|| format!("Cannot recheck {} after preview", visible_path(path)))?;
        anyhow::ensure!(
            path_policy::FileIdentity::of(directory)? == self.input_binding.parent
                && path_policy::FileIdentity::of(&target)? == self.input_binding.file,
            "{} changed after preview. Run sedx again.",
            visible_path(path)
        );
        Ok(target)
    }

    fn verify_original(original: &ClosedScratch, target: &File, path: &Path) -> Result<()> {
        let matches = original.read_verified(|source| {
            let mut source = BufReader::new(source);
            let matches = same_bytes(&mut source, &mut BufReader::new(target))?;
            if !matches {
                // A mismatch can come from either file. Finish checking the
                // scratch data before attributing the change to the target.
                io::copy(&mut source, &mut io::sink())?;
            }
            Ok(matches)
        })?;
        anyhow::ensure!(
            matches,
            "{} changed after preview. Run sedx again.",
            visible_path(path)
        );
        Ok(())
    }

    pub fn verify(&self, path: &Path) -> Result<()> {
        let directory = path_policy::open_output_parent(path)?;
        Self::verify_original(&self.original, &self.open_target(&directory, path)?, path)?;
        self.rewritten.open()?;
        Ok(())
    }

    #[allow(dead_code, reason = "library entry point")]
    pub fn verify_for_backup_commit(&self, path: &Path) -> Result<()> {
        self.verify_batch_target(path, &mut ApplySpace::default())
    }

    pub(crate) fn verify_batch_target(&self, path: &Path, space: &mut ApplySpace) -> Result<()> {
        self.verify(path)?;
        if self.needs_local_stage() {
            space.check(
                rewrite_parent(path),
                path,
                self.rewritten.len(),
                self.rewritten.volume() != self.input_binding.parent.volume(),
            )?;
        }
        Ok(())
    }

    fn needs_local_stage(&self) -> bool {
        !self.rewritten.is_in_parent(self.input_binding.parent)
    }

    pub fn apply(self, path: &Path) -> Result<()> {
        let directory = path_policy::open_output_parent(path)?;
        anyhow::ensure!(
            path_policy::FileIdentity::of(&directory)? == self.input_binding.parent,
            "{} changed after preview. Run sedx again.",
            visible_path(path)
        );
        let local_stage = if self.needs_local_stage() {
            let scratch = std::sync::Arc::new(path_policy::ScratchDirectory::create_in(
                directory.try_clone()?,
                rewrite_parent(path),
            )?);
            let (mut file, stage) = scratch.scratch_file()?;
            self.rewritten
                .read_verified(|source| Ok(io::copy(source, &mut file)?))
                .with_context(|| format!("Cannot stage rewrite for {}", visible_path(path)))?;
            Some(stage)
        } else {
            None
        };
        let target = self.open_target(&directory, path)?;
        let verify_original = |target: &File| Self::verify_original(&self.original, target, path);
        if let Some(stage) = local_stage {
            stage.persist(
                target,
                &directory,
                path,
                |file| self.rewritten.verify_contents(file),
                verify_original,
            )
        } else {
            self.rewritten
                .persist(target, &directory, path, verify_original)
        }
    }
}

trait ReadSeek: Read + Seek {}
impl<T: Read + Seek> ReadSeek for T {}

fn rewrite_parent(path: &Path) -> &Path {
    path.parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .unwrap_or(Path::new("."))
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

fn persist_rewrite(
    stage: path_policy::ScratchPath,
    path: &Path,
    input_binding: path_policy::OperandBinding,
    original: &mut (impl BufRead + Seek),
) -> Result<()> {
    let directory = path_policy::open_output_parent(path)?;
    let target = path_policy::open_edit_target_in(&directory, path)?;
    anyhow::ensure!(
        path_policy::FileIdentity::of(&directory)? == input_binding.parent
            && path_policy::FileIdentity::of(&target)? == input_binding.file,
        "{} changed while processing. Run sedx again.",
        visible_path(path)
    );
    stage.persist(
        target,
        &directory,
        path,
        |_| Ok(()),
        |target| {
            original.rewind()?;
            anyhow::ensure!(
                same_bytes(original, &mut BufReader::new(target))?,
                "{} changed while processing. Run sedx again.",
                visible_path(path)
            );
            Ok(())
        },
    )
}

// Keep output positions independent of the input addresses used by commands.
struct OutputWriter<W> {
    byte_mode: bool,
    inner: W,
    pending_lf: bool,
    raw_prefix: String,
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
    prefix: &'a str,
}

fn read_source_line(
    reader: &mut impl BufRead,
    byte_mode: bool,
    line: &mut String,
) -> Option<io::Result<()>> {
    // Don't retain an unusually large record for the rest of the stream.
    line.clear();
    if line.capacity() > 1024 * 1024 {
        line.shrink_to(64 * 1024);
    }
    let read = if byte_mode {
        let mut data = std::mem::take(line).into_bytes();
        let read = reader.read_until(b'\n', &mut data);
        *line = if data.is_ascii() {
            String::from_utf8(data).expect("ASCII bytes are valid UTF-8")
        } else {
            sed_regex::store(&data)
        };
        read
    } else {
        reader.read_line(line)
    };
    match read {
        Ok(0) => None,
        Ok(_) => Some(Ok(())),
        Err(error) => Some(Err(error)),
    }
}

impl<W> OutputWriter<W> {
    fn report_line(&self) -> Option<usize> {
        self.next_line.filter(|_| self.collect_changes)
    }
}

impl<W: Write> OutputWriter<W> {
    fn emit(&mut self, text: &str, terminated: bool) -> io::Result<String> {
        let decoded;
        let payload = if self.byte_mode && !text.is_ascii() {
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
        Ok(std::mem::take(&mut self.raw_prefix))
    }

    fn emit_added(&mut self, text: &str, changes: &mut Vec<LineChange>) -> Result<()> {
        let start = self.report_line();
        let mut prefix = self.emit(text, true)?;
        if let Some(start) = start {
            let mut rows = text.split('\n');
            prefix.push_str(rows.next().unwrap_or_default());
            changes.push(added_line(start, prefix));
            changes.extend(
                rows.enumerate()
                    .map(|(index, content)| added_line(start + index + 1, content.to_owned())),
            );
        }
        Ok(())
    }

    fn emit_raw_append(&mut self, text: &str, changes: &mut Vec<LineChange>) -> io::Result<()> {
        if std::mem::take(&mut self.pending_lf) {
            self.inner.write_all(b"\n")?;
        }
        if self.byte_mode {
            self.inner.write_all(&sed_regex::bytes(text))?;
        } else {
            self.inner.write_all(text.as_bytes())?;
        }

        // Complete rows are insertions. The final fragment belongs to the
        // next physical row, which can still carry an input line's origin.
        if let Some(next_line) = &mut self.next_line {
            for row in text.split_inclusive('\n') {
                if let Some(content) = row.strip_suffix('\n') {
                    if self.collect_changes {
                        self.raw_prefix.push_str(content);
                        changes.push(added_line(*next_line, std::mem::take(&mut self.raw_prefix)));
                    }
                    *next_line += 1;
                } else if self.collect_changes {
                    self.raw_prefix.push_str(row);
                }
            }
        }
        Ok(())
    }
}

fn added_line(line_number: usize, content: String) -> LineChange {
    LineChange {
        line_number,
        change_type: ChangeType::Added,
        content,
        old_content: None,
    }
}

fn record_selected_pattern(
    spool: &mut Option<BufWriter<ScratchSpool>>,
    writer: &mut OutputWriter<impl Write>,
    input: std::ops::Range<usize>,
    output_start: Option<usize>,
    replacement: Option<usize>,
) -> Result<()> {
    if let (Some(spool), Some(start), Some(end), Some(prefixes)) = (
        spool,
        output_start,
        writer.next_line,
        &mut writer.selected_prefixes,
    ) {
        write_edit(
            spool,
            &PatternEdit {
                input,
                output: start - 1..end - 1,
                replacement: replacement.map(|line| line - 1),
                selection: Some(std::mem::take(prefixes)),
            },
        )?;
    }
    Ok(())
}

pub struct StreamProcessor {
    input_display_name: Option<String>,
    input_binding: Option<path_policy::OperandBinding>,
    script: PreparedScript,
    hold_space: String,
    hold_terminated: bool,
    hold_origins: Origins,
    current_line: usize,
    stdin_output: bool,
    // Sliding window for diff context
    context_buffer: VecDeque<(usize, String, ChangeType)>,
    context_size: usize,
    // State for reading context after a change
    context_lines_to_read: usize,
    // Dry run mode: if true, don't persist changes to disk
    dry_run: bool,
    write_outputs: Option<WriteOutputs>,
    // Substitution engine for centralized escape processing
    sub_engine: SubstitutionEngine,
    // Suppress automatic output (-n flag)
    no_default_output: bool,
    print_line_to_stdout: bool,
    escape_preview_prints: bool,
    listing_wraps: Vec<usize>,
    report_prints: Option<ReportPrints>,
    collect_changes: bool,
    preserve_filename_only_input: bool,
    effects: FileEffects,
    preview_selection: bool,
    scratch: ScratchBudget,
    pattern_edits: Option<BufWriter<ScratchSpool>>,
    change_records: Option<ChangeRecords>,
    report_changes: Option<ChangeRecords>,
    raw_append_written: bool,
}

impl StreamProcessor {
    #[allow(dead_code, reason = "public library constructor")]
    pub fn new(commands: Vec<Command>) -> Self {
        Self::with_regex_flavor(commands, RegexFlavor::PCRE)
    }

    pub(crate) fn with_script(script: PreparedScript) -> Self {
        let sub_engine = SubstitutionEngine::new(script.flavor);
        Self {
            input_display_name: None,
            input_binding: None,
            script,
            hold_space: String::new(),
            hold_terminated: true,
            hold_origins: Origins::default(),
            current_line: 0,
            stdin_output: false,
            context_buffer: VecDeque::new(),
            context_size: 2,
            context_lines_to_read: 0,
            dry_run: false,
            write_outputs: None,
            sub_engine,
            no_default_output: false,
            print_line_to_stdout: true,
            escape_preview_prints: false,
            listing_wraps: Vec::new(),
            report_prints: None,
            collect_changes: true,
            preserve_filename_only_input: false,
            effects: FileEffects::default(),
            preview_selection: false,
            scratch: ScratchBudget::default(),
            pattern_edits: None,
            change_records: None,
            report_changes: None,
            raw_append_written: false,
        }
    }

    pub fn with_regex_flavor(commands: Vec<Command>, regex_flavor: RegexFlavor) -> Self {
        Self::with_script(PreparedScript::new(commands, regex_flavor))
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

    #[allow(dead_code, reason = "used by the CLI build of this module")]
    pub(crate) fn with_write_outputs(mut self, outputs: WriteOutputs) -> Self {
        self.write_outputs = Some(outputs);
        self
    }

    #[allow(dead_code, reason = "used by CLI file previews")]
    pub(crate) fn with_escape_preview_prints(mut self, enabled: bool) -> Self {
        self.escape_preview_prints = enabled;
        self
    }

    pub fn with_print_line_to_stdout(mut self, enabled: bool) -> Self {
        self.print_line_to_stdout = enabled;
        self
    }

    #[allow(dead_code, reason = "CLI report staging")]
    pub(crate) fn start_report(&mut self, report: &StreamingReport) {
        self.report_prints = Some(report.start_prints());
    }

    #[allow(dead_code, reason = "CLI report staging")]
    pub(crate) fn finish_report(&mut self, report: &mut StreamingReport) {
        report.prints = self
            .report_prints
            .take()
            .expect("CLI attached print staging");
        if let Some(rows) = self.report_changes.take() {
            report.set_cycle_rows(rows, self.raw_append_written);
        }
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
        appended_after: &mut Vec<(&str, bool)>,
    ) -> Result<()> {
        for (text, joins_next) in appended_after.drain(..) {
            if joins_next {
                if writer.collect_changes {
                    self.flush_buffer_to_changes(changes);
                    self.context_lines_to_read = self.context_size;
                }
                writer.emit_raw_append(text, changes)?;
                self.raw_append_written = true;
                self.effects.edited = true;
            } else {
                self.emit_added(writer, changes, text)
                    .context("Failed to write appended text")?;
            }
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

    /// Process a file using the streaming engine and retain generated listing wraps.
    #[allow(dead_code, reason = "public library API also compiled into the CLI")]
    pub fn process_streaming_report(&mut self, file_path: &Path) -> Result<FileReport> {
        let diff = self.process_streaming_forced(file_path)?;
        Ok(FileReport {
            diff,
            listing_wraps: std::mem::take(&mut self.listing_wraps),
        })
    }

    #[allow(dead_code, reason = "library entry point")]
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
        let dry_run = std::mem::replace(&mut self.dry_run, true);
        let preview = self.process_streaming_internal(file_path, Some(&mut on_change));
        self.dry_run = dry_run;
        preview
    }

    pub fn prepare_file_rewrite(
        &mut self,
        path: &Path,
        mut on_change: impl FnMut(LineChange) -> Result<()>,
    ) -> Result<(FileDiff, Option<PreparedRewrite>)> {
        let (mut input, input_binding) =
            path_policy::open_input_snapshot(path, self.input_binding)?;
        let (mut original, mut rewritten) =
            self.scratch.rewrite_files(path, input_binding.parent)?;
        io::copy(&mut input, &mut original)?;
        drop(input);
        original.rewind()?;
        let (diff, changed) = self.compare_file_rewrite(
            path,
            &mut original,
            input_binding,
            &mut rewritten,
            &mut on_change,
        )?;
        let prepared = if changed {
            Some(PreparedRewrite {
                original: original.seal()?,
                rewritten: rewritten.seal()?,
                input_binding,
            })
        } else {
            None
        };
        Ok((diff, prepared))
    }

    #[allow(dead_code, reason = "used by the CLI build of this module")]
    pub(crate) fn with_input_display_name(mut self, name: &str) -> Self {
        self.input_display_name = Some(name.to_owned());
        self
    }

    #[allow(dead_code, reason = "used by the CLI build of this module")]
    pub(crate) fn with_input_binding(
        mut self,
        binding: Option<path_policy::OperandBinding>,
    ) -> Self {
        self.input_binding = binding;
        self
    }

    #[allow(dead_code, reason = "used by the CLI build of this module")]
    pub(crate) fn with_scratch_budget(mut self, budget: ScratchBudget) -> Self {
        self.scratch = budget;
        self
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
        input_binding: path_policy::OperandBinding,
        rewritten: &mut ScratchFile,
        on_change: &mut dyn FnMut(LineChange) -> Result<()>,
    ) -> Result<(FileDiff, bool)> {
        let mut reader = BufReader::new(input);
        let writer = BufWriter::new(&mut *rewritten);
        let spool = || {
            ScratchSpool::spool(
                rewrite_parent(path),
                &self.scratch,
                Some(input_binding.parent),
            )
        };
        // An unconditional quiet print emits exactly one output record per
        // input record. There are no origin offsets to preserve for replay.
        let one_to_one_print = self.no_default_output
            && matches!(self.script.commands(), [command @ Command::Print { .. }]
                if matches!(command.address(), CommandAddress::Any));
        let edits = (!one_to_one_print).then(spool).transpose()?;
        self.change_records = (!self.no_default_output)
            .then(spool)
            .transpose()?
            .map(ChangeRecords::new);
        self.pattern_edits = edits.map(BufWriter::new);
        let result = self.process_stream(
            &mut reader,
            writer,
            &path.to_string_lossy(),
            !self.no_default_output,
            Some(input_binding.file),
        );
        let mut edits = self.pattern_edits.take();
        let mut changes = self.change_records.take();
        let mut diff = result?;
        if let Some(edits) = &mut edits {
            edits.flush()?;
        }
        if let Some(changes) = &mut changes {
            changes.flush()?;
        }
        let preserve_input = self
            .effects
            .preserves_input(self.no_default_output, self.script.commands());
        if preserve_input && !self.effects.reports_selection(self.preview_selection)
            || self.preserve_filename_only_input
                && !contains_input_read(self.script.commands())
                && rewritten.stream_position()? == 0
        {
            diff.changes.clear();
            return Ok((diff, false));
        }
        reader.rewind()?;
        let mut output = BufReader::new(rewritten.reopen()?);
        if same_bytes(&mut reader, &mut output)? {
            diff.changes.clear();
            return Ok((diff, false));
        }
        // A byte-identical result may include arbitrarily many cancelling
        // edits. Only hand off the spool once the byte comparison succeeds.
        if let Some(mut changes) = changes.filter(ChangeRecords::has_changes) {
            if self.report_prints.is_some() {
                self.report_changes = Some(changes);
            } else {
                for change in changes.read()? {
                    let change = change?;
                    if !self.raw_append_written || change.change_type != ChangeType::Unchanged {
                        diff.changes.push(change);
                    }
                }
            }
        } else {
            diff.changes.clear();
            reader.rewind()?;
            output.rewind()?;
            if let Some(edits) = &mut edits {
                edits.rewind()?;
            }
            let edit_records = edits.iter_mut().flat_map(|edits| {
                let mut reader = BufReader::new(edits.get_mut());
                std::iter::from_fn(move || match read_edit(&mut reader) {
                    Ok(Some(edit)) => Some(Ok(edit)),
                    Ok(None) => None,
                    Err(error) => Some(Err(error)),
                })
            });
            compare_rewrite_lines(
                reader,
                output,
                edit_records,
                Some(on_change),
                self.no_default_output
                    && self.effects.quit_status.is_some()
                    && self.raw_append_written,
            )?;
        }

        Ok((diff, !preserve_input && !self.preview_selection))
    }

    fn process_streaming_internal(
        &mut self,
        file_path: &Path,
        on_change: Option<&mut dyn FnMut(LineChange) -> Result<()>>,
    ) -> Result<(FileDiff, bool)> {
        let (mut input_file, input_binding) =
            path_policy::open_input_snapshot(file_path, self.input_binding)?;
        let input_identity = input_binding.file;
        let parent_dir = rewrite_parent(file_path);
        if let Some(on_change) = on_change {
            let mut scratch =
                ScratchFile::new_private(parent_dir, &self.scratch, input_binding.parent)?;
            return self.compare_file_rewrite(
                file_path,
                input_file,
                input_binding,
                &mut scratch,
                on_change,
            );
        }
        let (temp_file, stage) =
            path_policy::ScratchPath::create_private(parent_dir, input_binding.parent)
                .with_context(|| {
                    format!("Failed to create temp file in {}", visible_path(parent_dir))
                })?;
        let mut original;
        let mut reader: BufReader<&mut dyn ReadSeek> = if self.dry_run {
            BufReader::new(&mut input_file)
        } else {
            original = ScratchSpool::spool(parent_dir, &self.scratch, Some(input_binding.parent))?;
            io::copy(&mut input_file, &mut original)?;
            original.rewind()?;
            BufReader::new(&mut original)
        };
        let writer = BufWriter::new(&temp_file);
        let source_name = file_path.to_string_lossy();
        let mut diff = self.process_stream(
            &mut reader,
            writer,
            &source_name,
            self.collect_changes,
            Some(input_identity),
        )?;

        if self
            .effects
            .preserves_input(self.no_default_output, self.script.commands())
        {
            diff.changes.clear();
            return Ok((diff, false));
        }
        if self.raw_append_written && self.collect_changes {
            if self.no_default_output {
                // This entry point has no selection spool for quiet scripts.
                diff.changes.clear();
                reader.rewind()?;
                compare_rewrite_lines(
                    &mut reader,
                    BufReader::new(stage.reopen(false)?),
                    std::iter::empty(),
                    Some(&mut |change| {
                        diff.changes.push(change);
                        Ok(())
                    }),
                    false,
                )?;
            } else {
                diff.changes
                    .retain(|change| change.change_type != ChangeType::Unchanged);
            }
        }
        if !self.dry_run && !(self.preserve_filename_only_input && temp_file.metadata()?.len() == 0)
        {
            reader.rewind()?;
            if !same_bytes(&mut reader, &mut BufReader::new(stage.reopen(false)?))? {
                drop(temp_file);
                reader.rewind()?;
                persist_rewrite(stage, file_path, input_binding, &mut reader)?;
            }
        }

        Ok((diff, false))
    }

    pub fn process_reader_to_writer<R: BufRead, W: Write>(
        &mut self,
        reader: R,
        writer: W,
        source_name: &str,
    ) -> Result<FileDiff> {
        self.process_stream(reader, writer, source_name, self.collect_changes, None)
    }

    /// Stream filter output without retaining file reports or draining input after quit.
    pub fn process_stdin(mut self, reader: impl BufRead, writer: impl Write) -> Result<Option<u8>> {
        self.stdin_output = true;
        self.process_stream(reader, writer, "-", false, None)
            .map(|diff| diff.quit_status)
    }

    fn spool_changes(&mut self, changes: &mut Vec<LineChange>) -> Result<()> {
        if let Some(records) = &mut self.change_records {
            if self.sub_engine.byte_mode() {
                display_changes(changes);
            }
            for change in changes.drain(..) {
                records.push(change)?;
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
        input_identity: Option<path_policy::FileIdentity>,
    ) -> Result<FileDiff> {
        let mut write_outputs = self.write_outputs.clone().unwrap_or_default();
        write_outputs.bind_script_if_needed(self.script.commands())?;
        self.sub_engine.validate_patterns(self.script.commands())?;
        self.effects = FileEffects::default();
        self.raw_append_written = false;
        self.context_lines_to_read = 0;
        self.context_buffer.clear();
        let track_edits = self.pattern_edits.is_some();
        self.sub_engine.reset_search();
        let byte_mode = self.sub_engine.byte_mode();
        let mut writer = OutputWriter {
            byte_mode,
            inner: writer,
            pending_lf: false,
            raw_prefix: String::new(),
            next_line: (collect_changes || track_edits).then_some(1),
            selected_prefixes: (track_edits && self.no_default_output).then(Vec::new),
            collect_changes,
        };
        let mut line_num = 0;
        let mut changes: Vec<LineChange> = Vec::new();
        let mut printed_lines = Vec::new();
        self.listing_wraps.clear();
        let commands = Arc::clone(&self.script.commands);
        let mut entries = Vec::new();
        flatten_commands(&commands, &mut entries);
        let mut range_states = vec![RangeState::default(); entries.len()];
        let mut input_outputs = HashSet::new();
        if !self.dry_run {
            for (command, _) in &entries {
                if let Command::Substitution { flags, .. } = command
                    && let Some(filename) = flags.write_filename.as_deref()
                    && write_outputs.prepare(filename, input_identity)?
                {
                    input_outputs.insert(filename);
                }
            }
        }

        let mut reported_filename = false;
        let mut unchanged_cycles = true;

        let mut original_bytes = String::new();
        let mut next_line = String::new();
        'outer: while let Some(line_result) =
            read_source_line(&mut reader, byte_mode, &mut original_bytes)
        {
            if collect_changes {
                self.spool_changes(&mut changes)?;
            }
            line_result.with_context(|| format!("Failed to read line from {}", source_name))?;

            line_num += 1;
            self.current_line = line_num;
            let mut input_end = None;

            let mut pattern_terminated = original_bytes.ends_with('\n');
            let mut pattern_origins = Origins::input(line_num - 1);
            // Borrowed pattern space always covers the current source records.
            let mut processed_line = Cow::Borrowed(source_line_content(&original_bytes));
            let mut output_start = writer.next_line;
            let mut input_start = line_num - 1;
            if let Some(prefixes) = &mut writer.selected_prefixes {
                prefixes.clear();
            }
            let mut skip_line = false;
            let mut appended_after = Vec::new();
            let mut flush_on_quit = false;
            let mut terminate_after_line = false;
            let mut suppress_default_output = false;
            let mut change_replacement = None;
            let mut replacement_position = None;
            let mut pattern_output_line = None;
            let mut pattern_prefix = String::new();

            let mut next_index = 0;
            while let Some(&(cmd, end_index)) = entries.get(next_index) {
                let selection =
                    range_states[next_index].visit(cmd.address(), line_num, |address| {
                        if address.needs_input_end() && input_end.is_none() {
                            input_end = Some(
                                reader
                                    .fill_buf()
                                    .with_context(|| {
                                        format!("Failed to read line from {}", source_name)
                                    })?
                                    .is_empty(),
                            );
                        }
                        Ok(self.sub_engine.matches_address(
                            address,
                            &AddressContext {
                                line: &processed_line,
                                line_number: line_num,
                                total_lines: None,
                                is_last_line: input_end.unwrap_or(false),
                            },
                        ))
                    })?;
                self.sub_engine.check_search()?;
                next_index += 1;
                if selection == RangeMatch::Outside {
                    next_index = end_index;
                    continue;
                }
                match cmd {
                    Command::Substitution {
                        pattern,
                        replacement,
                        flags,
                        ..
                    } => {
                        let result = self.sub_engine.apply_with_origins(
                            &processed_line,
                            pattern,
                            replacement,
                            flags,
                            &mut pattern_origins,
                        )?;
                        let matched = result.is_some();
                        if let Some(result) = result {
                            processed_line = Cow::Owned(result);
                        }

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
                        if matched
                            && !self.dry_run
                            && let Some(filename) = flags.write_filename.as_deref()
                        {
                            if input_outputs.contains(filename) {
                                anyhow::bail!("Script output refers to an input file: {filename}");
                            }
                            write_outputs.write(
                                filename,
                                Record {
                                    text: &processed_line,
                                    terminated: pattern_terminated,
                                },
                                byte_mode,
                            )?;
                        }
                    }
                    Command::Transliterate { table, .. } => {
                        self.sub_engine.transliterate(
                            processed_line.to_mut(),
                            table,
                            &mut pattern_origins,
                        )?;
                    }
                    Command::Delete { .. } => {
                        skip_line = true;
                        break;
                    }
                    Command::Print { .. } => {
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
                    Command::Insert { text, .. } => {
                        self.emit_added(&mut writer, &mut changes, text.as_str()?)
                            .context("Failed to write inserted text")?;
                    }
                    Command::Append {
                        text, joins_next, ..
                    } => {
                        appended_after.push((text.as_str()?, *joins_next));
                    }
                    Command::Change { text, .. } => {
                        if selection == RangeMatch::End {
                            let text = text.as_str()?;
                            replacement_position = writer.next_line;
                            let replacement_line = writer.report_line();
                            let mut prefix = writer
                                .emit(text, true)
                                .context("Failed to write changed line")?;
                            change_replacement = replacement_line.map(|line| {
                                prefix.push_str(text);
                                (line, prefix)
                            });
                        }
                        skip_line = true;
                        break;
                    }
                    Command::Quit { status, .. } => {
                        self.effects.quit_status = Some(*status);
                        flush_on_quit = true;
                        break;
                    }
                    Command::QuitWithoutPrint { status, .. } => {
                        self.effects.quit_status = Some(*status);
                        skip_line = true;
                        appended_after.clear();
                        break;
                    }
                    Command::DeleteFirstLine { .. } => {
                        let Some(offset) = processed_line.find('\n') else {
                            skip_line = true;
                            break;
                        };
                        processed_line.to_mut().drain(..=offset);
                        pattern_origins.discard_prefix(offset + 1);
                        next_index = 0;
                    }
                    Command::Next { .. } => {
                        self.effects.edited |= processed_line
                            != source_line_content(&original_bytes)
                            || original_bytes.ends_with('\n') != pattern_terminated;
                        if !self.no_default_output {
                            pattern_output_line = writer.next_line;
                            pattern_prefix = writer
                                .emit(&processed_line, pattern_terminated)
                                .with_context(|| "Failed to write next output line")?;
                        }
                        if self.stdin_output {
                            self.write_appended_lines(
                                &mut writer,
                                &mut changes,
                                &mut appended_after,
                            )?;
                        }
                        self.effects.input_read = true;
                        match read_source_line(&mut reader, byte_mode, &mut next_line) {
                            Some(next_result) => {
                                next_result.with_context(|| {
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
                                            prefix: &pattern_prefix,
                                        },
                                        std::mem::take(&mut processed_line),
                                    );
                                }
                                record_selected_pattern(
                                    &mut self.pattern_edits,
                                    &mut writer,
                                    input_start..line_num,
                                    output_start,
                                    None,
                                )?;
                                input_start = line_num;
                                line_num += 1;
                                self.current_line = line_num;
                                input_end = None;
                                drop(processed_line);
                                std::mem::swap(&mut original_bytes, &mut next_line);
                                pattern_terminated = original_bytes.ends_with('\n');
                                pattern_origins = Origins::input(line_num - 1);
                                processed_line =
                                    Cow::Borrowed(source_line_content(&original_bytes));
                                unchanged_cycles = false;
                                if !self.stdin_output {
                                    self.write_appended_lines(
                                        &mut writer,
                                        &mut changes,
                                        &mut appended_after,
                                    )?;
                                }
                                pattern_output_line = None;
                                pattern_prefix.clear();
                                output_start = writer.next_line;
                            }
                            None => {
                                suppress_default_output = true;
                                terminate_after_line = true;
                                break;
                            }
                        }
                    }
                    Command::NextAppend { .. } => {
                        self.effects.input_read = true;
                        match read_source_line(&mut reader, byte_mode, &mut next_line) {
                            Some(next_result) => {
                                next_result.with_context(|| {
                                    format!("Failed to read line from {}", source_name)
                                })?;
                                line_num += 1;
                                self.current_line = line_num;
                                input_end = None;
                                self.write_appended_lines(
                                    &mut writer,
                                    &mut changes,
                                    &mut appended_after,
                                )?;
                                pattern_origins.append(
                                    processed_line.len() + 1,
                                    &Origins::input(line_num - 1),
                                );
                                let modified = match processed_line {
                                    Cow::Owned(mut text) => {
                                        text.push('\n');
                                        text.push_str(source_line_content(&next_line));
                                        Some(text)
                                    }
                                    Cow::Borrowed(_) => None,
                                };
                                pattern_terminated = next_line.ends_with('\n');
                                original_bytes.push_str(&next_line);
                                processed_line = modified.map_or_else(
                                    || Cow::Borrowed(source_line_content(&original_bytes)),
                                    Cow::Owned,
                                );
                            }
                            None => {
                                terminate_after_line = true;
                                break;
                            }
                        }
                    }
                    Command::PrintFirstLine { .. } => {
                        let first_line = Record {
                            text: processed_line.as_ref(),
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
                    Command::List { width, .. } => {
                        self.effects.listed = true;
                        let listed = list_pattern(&processed_line, byte_mode, *width);
                        if self.stdin_output {
                            writer.emit(&listed, true)?;
                        } else {
                            if self.report_prints.is_none() && listed.contains('\n') {
                                self.listing_wraps.push(printed_lines.len());
                            }
                            self.record_print(&mut printed_lines, &listed, true)?;
                        }
                    }
                    Command::PrintLineNumber { .. } => {
                        self.effects.metadata = true;
                        let line_number = self.current_line.to_string();
                        if self.stdin_output {
                            writer.emit(&line_number, true)?;
                        } else {
                            self.record_print(&mut printed_lines, &line_number, false)?;
                        }
                    }
                    Command::PrintFilename { .. } => {
                        self.effects.metadata = true;
                        reported_filename = true;
                        let display_name =
                            self.input_display_name.as_deref().unwrap_or(source_name);
                        let name = if byte_mode {
                            sed_regex::store(display_name.as_bytes())
                        } else {
                            display_name.to_owned()
                        };
                        if self.stdin_output {
                            writer.emit(&name, true)?;
                        } else {
                            self.record_print(&mut printed_lines, &name, false)?;
                        }
                    }
                    Command::Hold { .. } => {
                        processed_line.as_ref().clone_into(&mut self.hold_space);
                        self.hold_terminated = pattern_terminated;
                        self.hold_origins.clone_from(&pattern_origins);
                    }
                    Command::HoldAppend { .. } => {
                        self.hold_space.push('\n');
                        self.hold_origins
                            .append(self.hold_space.len(), &pattern_origins);
                        self.hold_space.push_str(&processed_line);
                        self.hold_terminated = pattern_terminated;
                    }
                    Command::Get { .. } => {
                        processed_line = Cow::Owned(self.hold_space.clone());
                        pattern_terminated = self.hold_terminated;
                        pattern_origins.clone_from(&self.hold_origins);
                    }
                    Command::GetAppend { .. } => {
                        let text = processed_line.to_mut();
                        text.push('\n');
                        pattern_origins.append(text.len(), &self.hold_origins);
                        text.push_str(&self.hold_space);
                        pattern_terminated = self.hold_terminated;
                    }
                    Command::Exchange { .. } => {
                        let held = Cow::Owned(std::mem::take(&mut self.hold_space));
                        self.hold_space = std::mem::replace(&mut processed_line, held).into_owned();
                        std::mem::swap(&mut pattern_origins, &mut self.hold_origins);
                        std::mem::swap(&mut pattern_terminated, &mut self.hold_terminated);
                    }
                    Command::ClearPatternSpace { .. } => {
                        processed_line = Cow::Owned(String::new());
                    }
                    Command::Group { .. } | Command::EmptyInsertion { .. } => {}
                    _ => {
                        // Ignore other commands in streaming for now
                    }
                }
            }

            let current_original_line = source_line_content(&original_bytes);
            let should_quit_after_line = self.effects.quit_status.is_some();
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
                // Default-output deletes already have cycle rows and never
                // need the secondary line comparison to recover their origins.
                if track_edits
                    && !(collect_changes && change_replacement.is_none())
                    && !discarded_with_selection
                    && let (Some(edits), Some(start), Some(end)) =
                        (&mut self.pattern_edits, output_start, writer.next_line)
                {
                    write_edit(
                        edits,
                        &PatternEdit {
                            input: input_start - 1..line_num,
                            output: start - 1..end - 1,
                            replacement: replacement_position.map(|line| line - 1),
                            selection: None,
                        },
                    )?;
                }
                if collect_changes {
                    self.flush_buffer_to_changes(&mut changes);
                    let originals = current_original_line.split('\n');
                    if let Some((output_line, replacement)) = change_replacement {
                        let new = replacement.split('\n');
                        if originals.clone().ne(new.clone()) || !original_bytes.ends_with('\n') {
                            let edit = PatternEdit {
                                input: input_start - 1..line_num,
                                output: output_line - 1..output_line - 1 + new.clone().count(),
                                replacement: Some(output_line - 1),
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
                    pattern_output_line = writer.next_line;
                    pattern_prefix = writer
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
                            prefix: &pattern_prefix,
                        },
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
                )?;
            }
            self.write_appended_lines(&mut writer, &mut changes, &mut appended_after)?;

            if should_quit_after_line {
                if flush_on_quit && writer.pending_lf {
                    writer.inner.write_all(b"\n")?;
                    writer.pending_lf = false;
                }
                if track_edits
                    && let (Some(edits), Some(output)) = (&mut self.pattern_edits, writer.next_line)
                {
                    write_edit(
                        edits,
                        &PatternEdit {
                            input: line_num..line_num,
                            output: output - 1..output - 1,
                            replacement: None,
                            selection: None,
                        },
                    )?;
                }
                if collect_changes
                    && !self
                        .effects
                        .preserves_input(self.no_default_output, self.script.commands())
                {
                    self.flush_buffer_to_changes(&mut changes);
                    while let Some(remaining) =
                        read_source_line(&mut reader, byte_mode, &mut next_line)
                    {
                        remaining
                            .with_context(|| format!("Failed to read line from {}", source_name))?;
                        line_num += 1;
                        changes.push(deleted_line(
                            line_num,
                            source_line_content(&next_line).to_owned(),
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
        if let Some(line) = writer.report_line()
            && !writer.raw_prefix.is_empty()
        {
            changes.push(added_line(line, std::mem::take(&mut writer.raw_prefix)));
        }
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
        if self.write_outputs.is_none() {
            write_outputs.flush()?;
        }
        self.preserve_filename_only_input = !self.stdin_output
            && self.no_default_output
            && reported_filename
            && !super::common::contains_quit(self.script.commands())
            && unchanged_cycles
            && reader.fill_buf()?.is_empty();

        if let Some(prints) = &mut self.report_prints {
            prints.flush()?;
        }

        Ok(FileDiff {
            file_path: source_name.to_string(),
            changes,
            all_lines: Vec::new(),
            printed_lines,
            is_streaming: true,
            quit_status: self.effects.quit_status,
        })
    }

    fn record_line_change(
        &mut self,
        changes: &mut Vec<LineChange>,
        position: PatternPosition<'_>,
        processed_line: Cow<'_, str>,
    ) {
        let current_original_line = source_line_content(position.original_bytes);
        let line_changed = current_original_line.strip_prefix(position.prefix)
            != Some(processed_line.as_ref())
            || position.original_bytes.ends_with('\n') != position.terminated;
        let sources = line_changed.then(|| position.origins.sources(&processed_line));
        let processed_line = if position.prefix.is_empty() {
            processed_line
        } else {
            let mut joined = position.prefix.to_owned();
            joined.push_str(&processed_line);
            Cow::Owned(joined)
        };
        if let Some(sources) = sources
            && (processed_line.contains('\n')
                || current_original_line.contains('\n')
                || sources.as_slice() != [Some(position.input_end - 1)]
                || processed_line.is_empty() && !position.terminated)
        {
            let old: Vec<_> = position.original_bytes.split_inclusive('\n').collect();
            let input_start = position.input_end - old.len();
            let output_start = position.output_start.unwrap_or(input_start + 1) - 1;
            let mut new_text = processed_line.into_owned();
            if position.terminated {
                new_text.push('\n');
            }
            let new: Vec<_> = new_text.split_inclusive('\n').collect();
            let edit = PatternEdit {
                input: input_start..position.input_end,
                output: output_start..output_start + new.len(),
                replacement: None,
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
                    content: processed_line.into_owned(),
                    old_content: line_changed.then(|| current_original_line.to_owned()),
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
        printed_lines: &mut Vec<String>,
        record: Record<&str>,
        origins: &Origins,
    ) -> Result<()> {
        self.effects.selected = true;
        if self.stdin_output {
            writer.emit(record.text, record.terminated)?;
            return Ok(());
        }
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
        self.record_print(printed_lines, record.text, false)
    }

    fn record_print(
        &mut self,
        printed_lines: &mut Vec<String>,
        line: &str,
        is_listing: bool,
    ) -> Result<()> {
        let display = display_text(line, self.sub_engine.byte_mode());
        if self.print_line_to_stdout {
            println!("{}", display);
        }
        let display = if self.escape_preview_prints && !is_listing {
            visible(&display).into_owned()
        } else {
            display
        };
        if let Some(prints) = &mut self.report_prints {
            prints.push(&display)?;
        } else {
            printed_lines.push(display);
        }
        Ok(())
    }
}

fn compare_rewrite_lines(
    mut input: impl BufRead,
    mut output: impl BufRead,
    mut edits: impl Iterator<Item = io::Result<PatternEdit>>,
    mut on_change: Option<&mut dyn FnMut(LineChange) -> Result<()>>,
    discard_unread_input: bool,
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
        // After the quiet quit anchor, a remaining raw fragment is an
        // insertion. Unread input cannot supply its origin.
        let follows_quit = discard_unread_input && next_edit.is_none();
        if (!follows_quit || original.is_empty())
            && next_edit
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
    fn reusable_line_buffer_preserves_bytes_and_final_record() {
        let mut line = String::with_capacity(2 * 1024 * 1024);
        for byte_mode in [false, true] {
            let mut reader = &b"first\n\nlast"[..];
            for expected in ["first\n", "\n", "last"] {
                read_source_line(&mut reader, byte_mode, &mut line)
                    .unwrap()
                    .unwrap();
                assert_eq!(line, expected);
                assert!(line.capacity() <= 1024 * 1024);
            }
            assert!(read_source_line(&mut reader, byte_mode, &mut line).is_none());
        }
        let mut reader = &b"\xff\0\nascii"[..];
        read_source_line(&mut reader, true, &mut line)
            .unwrap()
            .unwrap();
        assert_eq!(sed_regex::bytes(&line), b"\xff\0\n");
        read_source_line(&mut reader, true, &mut line)
            .unwrap()
            .unwrap();
        assert_eq!(line, "ascii");
    }

    #[cfg(unix)]
    fn with_replaced_parent(
        mut exercise: impl FnMut(&Path, &Path, &dyn Fn() -> Result<()>) -> Result<()>,
    ) -> Result<()> {
        for replace_ancestor in [false, true] {
            for use_symlink in [false, true] {
                let temp = tempfile::tempdir()?;
                let root = temp.path().canonicalize()?;
                let parent = root.join("active/parent");
                let replacement = root.join("replacement/parent");
                let displaced = root.join("displaced");
                fs::create_dir_all(&parent)?;
                fs::create_dir_all(&replacement)?;
                let replaced = if replace_ancestor {
                    root.join("active")
                } else {
                    parent.clone()
                };
                let replacement_root = if replace_ancestor {
                    root.join("replacement")
                } else {
                    replacement.clone()
                };
                let original = if replace_ancestor {
                    displaced.join("parent")
                } else {
                    displaced.clone()
                };
                let change_parent = || {
                    fs::rename(&replaced, &displaced)?;
                    if use_symlink {
                        std::os::unix::fs::symlink(&replacement_root, &replaced)?;
                    } else {
                        fs::rename(&replacement_root, &replaced)?;
                    }
                    Ok(())
                };
                exercise(&parent, &original, &change_parent).with_context(|| {
                    format!("replace_ancestor={replace_ancestor}, use_symlink={use_symlink}")
                })?;
            }
        }
        Ok(())
    }

    #[cfg(unix)]
    #[test]
    fn direct_script_output_refuses_to_truncate_or_create_after_parent_changes() -> Result<()> {
        with_replaced_parent(|parent, original, change_parent| {
            let existing = parent.join("existing");
            let missing = parent.join("missing");
            fs::write(&existing, b"original\n")?;
            let commands = [&existing, &missing].map(|path| Command::WriteFile {
                filename: path.to_str().expect("UTF-8 test path").to_owned(),
                range: None,
            });
            let mut outputs = WriteOutputs::default();
            outputs.bind_script_if_needed(&commands)?;
            change_parent()?;
            fs::write(&existing, b"keep\n")?;

            for command in &commands {
                let filename = command.output_filename().expect("script output");
                let error = outputs.prepare(filename, None).unwrap_err();
                assert!(format!("{error:#}").contains("script output"));
            }
            assert_eq!(fs::read(&existing)?, b"keep\n");
            assert_eq!(fs::read(original.join("existing"))?, b"original\n");
            assert!(!missing.exists());
            assert!(!original.join("missing").exists());
            assert_eq!(fs::read_dir(parent)?.count(), 1);
            assert_eq!(fs::read_dir(original)?.count(), 1);
            Ok(())
        })
    }

    #[cfg(unix)]
    #[test]
    fn prepared_rewrite_refuses_changed_parent_and_cleans_up_its_files() -> Result<()> {
        for streaming in [false, true] {
            with_replaced_parent(|parent, original, change_parent| {
                let input = parent.join("input");
                fs::write(&input, b"before\n")?;
                let prepared = if streaming {
                    let commands = Parser::new(RegexFlavor::BRE).parse("s/before/after/")?;
                    StreamProcessor::new(commands)
                        .prepare_file_rewrite(&input, |_| Ok(()))?
                        .1
                        .context("expected a prepared rewrite")?
                } else {
                    PreparedRewrite::from_bytes(&input, b"before\n", b"after\n")?
                };
                prepared.verify(&input)?;
                assert!(fs::read_dir(parent)?.count() > 1);
                change_parent()?;
                // Preserve file identity as well as bytes. The parent
                // binding alone must stop the rewrite in the new tree.
                fs::hard_link(original.join("input"), &input)?;

                let error = prepared.apply(&input).unwrap_err();
                let diagnostic = format!("{error:#}");
                assert!(
                    diagnostic.contains("changed after preview")
                        || diagnostic.contains("directory without symlinks"),
                    "{diagnostic}"
                );
                assert_eq!(fs::read(&input)?, b"before\n");
                assert_eq!(fs::read(original.join("input"))?, b"before\n");
                assert_eq!(fs::read_dir(parent)?.count(), 1);
                assert_eq!(fs::read_dir(original)?.count(), 1);
                Ok(())
            })?;
        }
        Ok(())
    }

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
