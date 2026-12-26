use crate::batch_resources::{ScratchBudget, ScratchSpool};
use crate::file_processor::{ChangeType, FileDiff, FileReport, LineChange};
use crate::terminal_text::{visible, visible_lines};
use colored::*;
use serde::Serialize;
use std::io::{self, BufWriter, IsTerminal, Seek, Write};

#[derive(Clone, Copy, Default, Serialize)]
struct ChangeSummary {
    total: usize,
    modified: usize,
    added: usize,
    deleted: usize,
}

impl ChangeSummary {
    fn record(&mut self, change: &LineChange) {
        match change.change_type {
            ChangeType::Unchanged => return,
            ChangeType::Modified => self.modified += 1,
            ChangeType::Added => self.added += 1,
            ChangeType::Deleted => self.deleted += 1,
        }
        self.total += 1;
    }
}

/// Buffer change records on disk until the command can emit its JSON report.
pub struct JsonChanges {
    records: BufWriter<ScratchSpool>,
    summary: ChangeSummary,
}

impl JsonChanges {
    #[allow(dead_code, reason = "library entry point")]
    pub fn new() -> io::Result<Self> {
        Self::with_budget(&ScratchBudget::default()).map_err(io::Error::other)
    }

    pub(crate) fn with_budget(budget: &ScratchBudget) -> anyhow::Result<Self> {
        Ok(Self {
            records: BufWriter::new(ScratchSpool::spool(&std::env::temp_dir(), budget, None)?),
            summary: ChangeSummary::default(),
        })
    }

    #[allow(dead_code, reason = "library entry point")]
    pub fn push(&mut self, change: &LineChange) -> io::Result<()> {
        if self.summary.total > 0 {
            self.records.write_all(b",")?;
        }
        write_json_change(&mut self.records, change)?;
        self.summary.record(change);
        Ok(())
    }

    #[allow(dead_code, reason = "library entry point")]
    pub fn finish(&mut self) -> io::Result<()> {
        self.records.rewind()
    }
}

fn write_json_change(writer: &mut impl Write, change: &LineChange) -> io::Result<()> {
    #[derive(Serialize)]
    struct JsonChange<'a> {
        line_number: usize,
        change_type: &'static str,
        content: &'a str,
        old_content: Option<&'a str>,
    }

    let change_type = match change.change_type {
        ChangeType::Unchanged => "unchanged",
        ChangeType::Modified => "modified",
        ChangeType::Added => "added",
        ChangeType::Deleted => "deleted",
    };
    serde_json::to_writer(
        writer,
        &JsonChange {
            line_number: change.line_number,
            change_type,
            content: &change.content,
            old_content: change.old_content.as_deref(),
        },
    )?;
    Ok(())
}

/// Internal spool records omit the field names repeated by public JSON.
pub(crate) struct ChangeRecords {
    writer: BufWriter<ScratchSpool>,
    has_changes: bool,
}

impl ChangeRecords {
    pub(crate) fn new(spool: ScratchSpool) -> Self {
        Self {
            writer: BufWriter::new(spool),
            has_changes: false,
        }
    }

    pub(crate) fn push(&mut self, change: LineChange) -> serde_json::Result<()> {
        self.has_changes |= change.change_type != ChangeType::Unchanged;
        serde_json::to_writer(
            &mut self.writer,
            &(
                change.line_number,
                change.change_type,
                change.content,
                change.old_content,
            ),
        )
    }

    pub(crate) fn has_changes(&self) -> bool {
        self.has_changes
    }

    pub(crate) fn flush(&mut self) -> io::Result<()> {
        self.writer.flush()
    }

    pub(crate) fn read(
        &mut self,
    ) -> io::Result<impl Iterator<Item = serde_json::Result<LineChange>>> {
        self.writer.rewind()?;
        let reader = io::BufReader::new(self.writer.get_mut());
        Ok(serde_json::Deserializer::from_reader(reader)
            .into_iter::<(usize, ChangeType, String, Option<String>)>()
            .map(|record| {
                record.map(
                    |(line_number, change_type, content, old_content)| LineChange {
                        line_number,
                        change_type,
                        content,
                        old_content,
                    },
                )
            }))
    }
}

/// Keep each file's two event streams until the coordinator appends them
/// in operand order to the batch report.
#[allow(dead_code, reason = "CLI report staging")]
pub(crate) struct StreamingReport {
    pub(crate) prints: ReportPrints,
    rows: Option<ChangeRecords>,
    budget: ScratchBudget,
    json: bool,
    color: bool,
    changed_rows_only: bool,
}

#[allow(dead_code, reason = "CLI report staging")]
impl StreamingReport {
    pub(crate) fn new(budget: &ScratchBudget, json: bool) -> Self {
        let color = !json && DiffFormatter::should_use_color();
        Self {
            prints: ReportPrints::new(budget, json, color),
            rows: None,
            budget: budget.clone(),
            json,
            color,
            changed_rows_only: false,
        }
    }

    pub(crate) fn start_prints(&self) -> ReportPrints {
        ReportPrints::new(&self.budget, self.json, self.color)
    }

    pub(crate) fn set_cycle_rows(&mut self, rows: ChangeRecords, changed_rows_only: bool) {
        self.rows = Some(rows);
        self.changed_rows_only = changed_rows_only;
    }

    pub(crate) fn push(&mut self, change: LineChange) -> anyhow::Result<()> {
        if self.rows.is_none() {
            let spool = ScratchSpool::spool(&std::env::temp_dir(), &self.budget, None)?;
            self.rows = Some(ChangeRecords::new(spool));
        }
        self.rows
            .as_mut()
            .expect("change spool is open")
            .push(change)?;
        Ok(())
    }

    pub(crate) fn write_file(
        &mut self,
        mut writer: impl Write,
        diff: &FileDiff,
        preview: bool,
    ) -> io::Result<()> {
        if let Some(rows) = &mut self.rows {
            rows.flush()?;
        }
        if self.json {
            DiffFormatter::write_json_path(&mut writer, diff)?;
            writer.write_all(br#","printed_lines":["#)?;
            self.prints.copy_to(&mut writer, false)?;
            writer.write_all(br#"],"changes":["#)?;
        } else {
            let show_prints_only =
                self.prints.records.is_some() && !(preview && self.rows.is_some());
            if !show_prints_only {
                self.prints.copy_to(&mut writer, false)?;
            }
            let path = visible(&diff.file_path);
            if self.color {
                writeln!(writer, "{}", path.bold().cyan())?;
            } else {
                writeln!(writer, "{path}")?;
            }
            if show_prints_only {
                return self.prints.copy_to(&mut writer, true);
            }
        }

        let mut summary = ChangeSummary::default();
        if let Some(rows) = &mut self.rows {
            let mut separator = false;
            for change in rows.read()? {
                let change = change?;
                if self.changed_rows_only && change.change_type == ChangeType::Unchanged {
                    continue;
                }
                if self.json {
                    if separator {
                        writer.write_all(b",")?;
                    }
                    write_json_change(&mut writer, &change)?;
                    separator = true;
                } else {
                    DiffFormatter::write_row(
                        &mut writer,
                        change.line_number,
                        &change.content,
                        &change.change_type,
                        self.color,
                    )?;
                }
                summary.record(&change);
            }
        }
        if self.json {
            writer.write_all(br#"],"summary":"#)?;
            serde_json::to_writer(&mut writer, &summary)?;
            writer.write_all(b"}")
        } else {
            DiffFormatter::write_summary(writer, summary, self.color)
        }
    }
}

pub(crate) struct ReportPrints {
    records: Option<BufWriter<ScratchSpool>>,
    budget: ScratchBudget,
    json: bool,
    color: bool,
}

impl ReportPrints {
    #[allow(dead_code, reason = "CLI report staging")]
    pub(crate) fn new(budget: &ScratchBudget, json: bool, color: bool) -> Self {
        Self {
            records: None,
            budget: budget.clone(),
            json,
            color,
        }
    }

    pub(crate) fn push(&mut self, line: &str) -> anyhow::Result<()> {
        let separator = self.records.is_some();
        if self.records.is_none() {
            let spool = ScratchSpool::spool(&std::env::temp_dir(), &self.budget, None)?;
            self.records = Some(BufWriter::new(spool));
        }
        let writer = self.records.as_mut().expect("print spool is open");
        if self.json || self.color {
            if self.json && separator {
                writer.write_all(b",")?;
            }
            // Terminal color is decided after processing, since a preview can
            // show the prints above its change rows without coloring them.
            serde_json::to_writer(writer, line)?;
        } else {
            writeln!(writer, "{line}")?;
        }
        Ok(())
    }

    pub(crate) fn flush(&mut self) -> io::Result<()> {
        if let Some(records) = &mut self.records {
            records.flush()?;
        }
        Ok(())
    }

    #[allow(dead_code, reason = "CLI report staging")]
    fn copy_to(&mut self, mut writer: impl Write, color_prints: bool) -> io::Result<()> {
        let Some(records) = &mut self.records else {
            return Ok(());
        };
        records.rewind()?;
        if self.color {
            let reader = io::BufReader::new(records.get_mut());
            for line in serde_json::Deserializer::from_reader(reader).into_iter::<String>() {
                let line = line?;
                if color_prints {
                    writeln!(writer, "{}", line.white())?;
                } else {
                    writeln!(writer, "{line}")?;
                }
            }
        } else {
            io::copy(records.get_mut(), &mut writer)?;
        }
        Ok(())
    }
}

pub struct DiffFormatter;

impl DiffFormatter {
    pub fn write_json(
        mut writer: impl Write,
        diffs: &mut [(FileDiff, Option<JsonChanges>)],
        expression: &str,
    ) -> io::Result<()> {
        Self::write_json_header(&mut writer, expression)?;
        for (index, (diff, changes)) in diffs.iter_mut().enumerate() {
            if index > 0 {
                writer.write_all(b",")?;
            }
            Self::write_json_file(&mut writer, diff, changes.as_mut())?;
        }
        writer.write_all(b"]}")?;
        if !diffs.is_empty() {
            writer.write_all(b"\n")?;
        }
        writer.flush()
    }

    pub(crate) fn write_json_header(mut writer: impl Write, expression: &str) -> io::Result<()> {
        writer.write_all(br#"{"expression":"#)?;
        serde_json::to_writer(&mut writer, expression)?;
        writer.write_all(br#","files":["#)
    }

    pub(crate) fn write_json_file(
        mut writer: impl Write,
        diff: &FileDiff,
        changes: Option<&mut JsonChanges>,
    ) -> io::Result<()> {
        Self::write_json_path(&mut writer, diff)?;
        writer.write_all(br#","printed_lines":"#)?;
        serde_json::to_writer(&mut writer, &diff.printed_lines)?;
        writer.write_all(br#","changes":["#)?;
        let summary = if let Some(changes) = changes {
            io::copy(changes.records.get_mut(), &mut writer)?;
            changes.summary
        } else {
            let mut summary = ChangeSummary::default();
            for (index, change) in diff.changes.iter().enumerate() {
                if index > 0 {
                    writer.write_all(b",")?;
                }
                write_json_change(&mut writer, change)?;
                summary.record(change);
            }
            summary
        };
        writer.write_all(br#"],"summary":"#)?;
        serde_json::to_writer(&mut writer, &summary)?;
        writer.write_all(b"}")
    }

    fn write_json_path(mut writer: impl Write, diff: &FileDiff) -> io::Result<()> {
        writer.write_all(br#"{"path":"#)?;
        serde_json::to_writer(&mut writer, &diff.file_path)?;
        writer.write_all(br#","is_streaming":"#)?;
        serde_json::to_writer(&mut writer, &diff.is_streaming)?;
        Ok(())
    }

    /// Auto-detect if we should use colors
    fn should_use_color() -> bool {
        // Disable color in tests to ensure consistent output
        if cfg!(test) {
            return false;
        }

        // Check NO_COLOR env var (https://no-color.org/)
        if std::env::var("NO_COLOR").is_ok() {
            return false;
        }

        // Check if terminal supports color (Rust 1.70+)
        std::io::stdout().is_terminal()
    }

    /// Format a file diff with context and change indicators.
    ///
    /// Displays every embedded line feed in `FileDiff::printed_lines` as
    /// a visible `\n`, including continuation breaks generated by listing.
    /// To retain listing wraps, obtain a [FileReport] from a file processor
    /// and call [Self::format_file_report].
    #[allow(dead_code, reason = "library entry point")]
    pub fn format_diff_with_context(
        diff: &FileDiff,
        context_size: usize,
        _expression: &str,
    ) -> String {
        Self::format_diff(diff, context_size, Some(&[]))
    }

    /// Format a processor report, retaining generated listing wraps and
    /// displaying line feeds in user-supplied text as visible escapes.
    #[allow(dead_code, reason = "public library API also compiled into the CLI")]
    pub fn format_file_report(report: &FileReport, context_size: usize) -> String {
        Self::format_diff(report.diff(), context_size, Some(&report.listing_wraps))
    }

    pub(crate) fn format_diff(
        diff: &FileDiff,
        context_size: usize,
        listing_wraps: Option<&[usize]>,
    ) -> String {
        let use_color = Self::should_use_color();
        let mut output = String::new();
        let path = visible(&diff.file_path);

        // If there are printed lines, show only those (print command mode)
        if !diff.printed_lines.is_empty() {
            if use_color {
                output.push_str(&format!("{}\n", path.bold().cyan()));
            } else {
                output.push_str(&format!("{path}\n"));
            }

            for (index, line) in diff.printed_lines.iter().enumerate() {
                let line = match listing_wraps {
                    None => line.as_str().into(),
                    Some(wraps) if wraps.binary_search(&index).is_ok() => visible_lines(line),
                    Some(_) => visible(line),
                };
                if use_color {
                    output.push_str(&format!("{}\n", line.white()));
                } else {
                    output.push_str(&format!("{}\n", line));
                }
            }

            return output;
        }

        Self::format_file_changes(diff, context_size)
    }

    pub fn format_file_changes(diff: &FileDiff, context_size: usize) -> String {
        let use_color = Self::should_use_color();
        let mut output = Vec::new();
        let path = visible(&diff.file_path);
        if use_color {
            writeln!(output, "{}", path.bold().cyan()).expect("writing to a Vec cannot fail");
        } else {
            writeln!(output, "{path}").expect("writing to a Vec cannot fail");
        }

        // Check if this is streaming mode (all_lines is empty)
        let lines_to_show = if diff.is_streaming && diff.all_lines.is_empty() {
            // Streaming mode: use changes directly without context
            Self::format_changes_streaming(&diff.changes, context_size)
        } else {
            // In-memory mode: use all_lines with context
            Self::filter_lines_with_context(&diff.all_lines, context_size)
        };

        for (line_num, content, change_type) in lines_to_show {
            // Special handling for "..." placeholder
            if line_num == 0 && content == "..." {
                if use_color {
                    writeln!(output, "{}", "...".dimmed()).expect("writing to a Vec cannot fail");
                } else {
                    output.extend_from_slice(b"...\n");
                }
                continue;
            }

            Self::write_row(&mut output, line_num, &content, &change_type, use_color)
                .expect("writing to a Vec cannot fail");
        }
        let mut summary = ChangeSummary::default();
        for change in &diff.changes {
            summary.record(change);
        }
        Self::write_summary(&mut output, summary, use_color).expect("writing to a Vec cannot fail");
        String::from_utf8(output).expect("report text is UTF-8")
    }

    fn write_row(
        mut output: impl Write,
        line_num: usize,
        content: &str,
        change_type: &ChangeType,
        use_color: bool,
    ) -> io::Result<()> {
        let content = visible(content);
        let indicator = match change_type {
            ChangeType::Unchanged => "=",
            ChangeType::Modified => "~",
            ChangeType::Added => "+",
            ChangeType::Deleted => "-",
        };

        if use_color {
            let colored_line = match change_type {
                ChangeType::Unchanged => format!(
                    "L{}: {} {}\n",
                    line_num,
                    indicator.dimmed(),
                    content.dimmed()
                ),
                ChangeType::Modified => format!(
                    "L{}: {} {}\n",
                    line_num,
                    indicator.yellow().bold(),
                    content.yellow().bold()
                ),
                ChangeType::Added => format!(
                    "L{}: {} {}\n",
                    line_num,
                    indicator.green().bold(),
                    content.green().bold()
                ),
                ChangeType::Deleted => format!(
                    "L{}: {} {}\n",
                    line_num,
                    indicator.red().bold(),
                    content.red()
                ),
            };
            output.write_all(colored_line.as_bytes())?;
        } else {
            writeln!(output, "L{line_num}: {indicator} {content}")?;
        }
        Ok(())
    }

    fn write_summary(
        mut output: impl Write,
        summary: ChangeSummary,
        use_color: bool,
    ) -> io::Result<()> {
        let ChangeSummary {
            total,
            modified: modified_count,
            added: added_count,
            deleted: deleted_count,
        } = summary;
        if use_color {
            write!(
                output,
                "\nTotal: {} change",
                total.to_string().bold().white()
            )?;
            if total != 1 {
                output.write_all(b"s")?;
            }
            let mut parts = Vec::new();
            if modified_count > 0 {
                parts.push(format!("{} {}", modified_count, "modified".yellow()));
            }
            if added_count > 0 {
                parts.push(format!("{} {}", added_count, "added".green()));
            }
            if deleted_count > 0 {
                parts.push(format!("{} {}", deleted_count, "deleted".red()));
            }
            if !parts.is_empty() {
                write!(output, " ({})", parts.join(", "))?;
            }
            output.write_all(b"\n")?;
        } else {
            write!(output, "\nTotal: {} changes", total)?;
            if modified_count > 0 || added_count > 0 || deleted_count > 0 {
                write!(
                    output,
                    " ({} modified, {} added, {} deleted)",
                    modified_count, added_count, deleted_count
                )?;
            }
            output.write_all(b"\n")?;
        }

        Ok(())
    }

    /// Filter lines to show only changed lines with context, grouping close changes
    fn filter_lines_with_context(
        lines: &[(usize, String, ChangeType)],
        context_size: usize,
    ) -> Vec<(usize, String, ChangeType)> {
        if context_size == 0 {
            // Show only changed lines
            return lines
                .iter()
                .filter(|(_, _, ct)| *ct != ChangeType::Unchanged)
                .cloned()
                .collect();
        }

        // Find indices of all changed lines
        let changed_indices: Vec<usize> = lines
            .iter()
            .enumerate()
            .filter(|(_, (_, _, ct))| *ct != ChangeType::Unchanged)
            .map(|(i, _)| i)
            .collect();

        if changed_indices.is_empty() {
            return Vec::new();
        }

        // Group changes that are close to each other
        // Two changes are in the same group if they're within (context_size * 2 + 1) lines
        let group_threshold = context_size * 2 + 1;
        let mut groups: Vec<Vec<usize>> = vec![vec![changed_indices[0]]];

        for &idx in &changed_indices[1..] {
            // SAFETY: groups is always non-empty because we return early above if changed_indices is empty,
            // and we initialize groups with vec![changed_indices[0]].
            // Each group is also always non-empty because we only push non-empty vectors.
            let last_group = groups.last_mut().unwrap();
            let last_idx = *last_group.last().unwrap();

            // If this change is close to the last change in the group, add to the same group
            if idx.saturating_sub(last_idx) <= group_threshold {
                last_group.push(idx);
            } else {
                // Otherwise start a new group
                groups.push(vec![idx]);
            }
        }

        // Build the result by including context around each group
        let mut result = Vec::new();
        let mut last_included_end = None;

        for group in groups.iter() {
            // SAFETY: Each group is always non-empty (created as vec![idx] or via push)
            let group_start = *group.first().unwrap();
            let group_end = *group.last().unwrap();

            // Calculate the range to include (with context)
            let start = group_start.saturating_sub(context_size);
            let end = (group_end + context_size + 1).min(lines.len());

            // Add "..." between distant groups (but not before the first group)
            if let Some(last_end) = last_included_end {
                // If there's a gap between groups and it's more than context_size lines
                if start > last_end + context_size {
                    // Insert a placeholder for "..."
                    result.push((0, "...".to_string(), ChangeType::Unchanged));
                }
            }

            // Add all lines in this group's range
            for i in start..end {
                if let Some(line) = lines.get(i) {
                    result.push(line.clone());
                }
            }

            last_included_end = Some(end);
        }

        result
    }

    /// Format changes in streaming mode (without storing all lines)
    /// For Chunk 6: Simple diff showing only changed lines without context
    fn format_changes_streaming(
        changes: &[crate::file_processor::LineChange],
        _context_size: usize,
    ) -> Vec<(usize, String, ChangeType)> {
        // In streaming mode (Chunk 6), we show only changed lines without context
        // This saves memory for large files
        changes
            .iter()
            .map(|c| (c.line_number, c.content.clone(), c.change_type.clone()))
            .collect()
    }

    /// Format operation history
    pub fn format_history(backups: Vec<crate::backup_manager::BackupMetadata>) -> String {
        let use_color = Self::should_use_color();
        let mut output = String::new();

        if backups.is_empty() {
            output.push_str("No backup history found.\n");
            return output;
        }

        if use_color {
            output.push_str(&"Operation History:\n\n".bold().white());
        } else {
            output.push_str("Operation History:\n\n");
        }

        for backup in backups {
            let id = visible(&backup.id);
            let expression = visible(&backup.expression);
            if use_color {
                output.push_str(&format!("ID: {}\n", id.yellow()));
                output.push_str(&format!(
                    "  Time: {}\n",
                    backup.timestamp.strftime("%Y-%m-%d %H:%M:%S")
                ));
                output.push_str(&format!("  Command: {}\n", expression.cyan()));
                output.push_str(&format!("  Files: {}\n", backup.files.len()));
            } else {
                output.push_str(&format!("ID: {}\n", id));
                output.push_str(&format!(
                    "  Time: {}\n",
                    backup.timestamp.strftime("%Y-%m-%d %H:%M:%S")
                ));
                output.push_str(&format!("  Command: {}\n", expression));
                output.push_str(&format!("  Files: {}\n", backup.files.len()));
            }
            output.push('\n');
        }

        output
    }

    /// Format dry run header
    pub fn format_dry_run_header(expression: &str) -> String {
        let expression = visible(expression);
        let use_color = Self::should_use_color();

        if use_color {
            format!(
                "{} {}\n\n",
                "🔍 Dry run:".bold().cyan(),
                expression.white().bold()
            )
        } else {
            format!("Dry run: {}\n\n", expression)
        }
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn change_records_reject_invalid_or_truncated_rows() {
        let temp = tempfile::tempdir().unwrap();
        let budget = ScratchBudget::default();
        for (row, is_eof) in [
            (br#"[1,"Modified","text""#.as_slice(), true),
            (br#"[1,"Unknown","text",null]"#.as_slice(), false),
        ] {
            let spool = ScratchSpool::spool(temp.path(), &budget, None).unwrap();
            let mut records = ChangeRecords::new(spool);
            records.writer.write_all(row).unwrap();
            let error = records.read().unwrap().next().unwrap().unwrap_err();
            assert_eq!(error.is_eof(), is_eof);
        }
    }

    use super::*;
    use crate::backup_manager::{BackupMetadata, FileBackup};
    use crate::file_processor::{ChangeType, FileDiff, LineChange};
    use jiff::{SignedDuration, Timestamp};
    use std::path::PathBuf;

    // Helper function to create a test backup metadata
    fn create_test_backup(id: &str, expression: &str, files: Vec<&str>) -> BackupMetadata {
        BackupMetadata {
            format_version: 0,
            id: id.to_string(),
            timestamp: Timestamp::now(),
            expression: expression.to_string(),
            files: files
                .into_iter()
                .map(|f| FileBackup {
                    original_path: PathBuf::from(f),
                    backup_path: PathBuf::from(format!("/tmp/backup/{}", f)),
                    integrity: None,
                })
                .collect(),
        }
    }

    // Helper function to create a test file diff
    fn create_test_diff(
        file_path: &str,
        all_lines: Vec<(usize, String, ChangeType)>,
        changes: Vec<LineChange>,
    ) -> FileDiff {
        FileDiff {
            file_path: file_path.to_string(),
            changes,
            all_lines,
            printed_lines: Vec::new(),
            quit_status: None,
            is_streaming: false,
        }
    }

    // Helper function to create a test line change
    fn create_test_line_change(
        line_number: usize,
        content: &str,
        change_type: ChangeType,
    ) -> LineChange {
        LineChange {
            line_number,
            change_type,
            content: content.to_string(),
            old_content: None,
        }
    }

    #[test]
    fn test_format_diff_with_context_single_change() {
        let all_lines = vec![
            (1, "line 1".to_string(), ChangeType::Unchanged),
            (2, "modified line".to_string(), ChangeType::Modified),
            (3, "line 3".to_string(), ChangeType::Unchanged),
        ];
        let changes = vec![create_test_line_change(
            2,
            "modified line",
            ChangeType::Modified,
        )];
        let diff = create_test_diff("test.txt", all_lines, changes);

        let result = DiffFormatter::format_diff_with_context(&diff, 0, "s/old/new/");

        // Should contain the file path
        assert!(result.contains("test.txt"));
        // Should contain the modified line
        assert!(result.contains("modified line"));
        // Should contain the total changes summary
        assert!(result.contains("Total:"));
        // Should indicate 1 modified
        assert!(result.contains("1 modified"));
    }

    #[test]
    fn test_format_diff_with_context_multiple_changes() {
        let all_lines = vec![
            (1, "line 1".to_string(), ChangeType::Unchanged),
            (2, "modified line 1".to_string(), ChangeType::Modified),
            (3, "line 3".to_string(), ChangeType::Unchanged),
            (4, "added line".to_string(), ChangeType::Added),
            (5, "line 5".to_string(), ChangeType::Unchanged),
            (6, "deleted line".to_string(), ChangeType::Deleted),
        ];
        let changes = vec![
            create_test_line_change(2, "modified line 1", ChangeType::Modified),
            create_test_line_change(4, "added line", ChangeType::Added),
            create_test_line_change(6, "deleted line", ChangeType::Deleted),
        ];
        let diff = create_test_diff("test.txt", all_lines, changes);

        let result = DiffFormatter::format_diff_with_context(&diff, 0, "s/old/new/");

        // Should contain all change types
        assert!(result.contains("modified"));
        assert!(result.contains("added"));
        assert!(result.contains("deleted"));
        // Should indicate 3 total changes
        assert!(result.contains("Total: 3 changes"));
    }

    #[test]
    fn test_format_diff_with_context_with_context_lines() {
        let all_lines = vec![
            (1, "context before".to_string(), ChangeType::Unchanged),
            (2, "context before 2".to_string(), ChangeType::Unchanged),
            (3, "modified line".to_string(), ChangeType::Modified),
            (4, "context after".to_string(), ChangeType::Unchanged),
            (5, "context after 2".to_string(), ChangeType::Unchanged),
        ];
        let changes = vec![create_test_line_change(
            3,
            "modified line",
            ChangeType::Modified,
        )];
        let diff = create_test_diff("test.txt", all_lines, changes);

        let result = DiffFormatter::format_diff_with_context(&diff, 2, "s/old/new/");

        // Should include context lines
        assert!(result.contains("context before"));
        assert!(result.contains("context after"));
        // Should include the modified line
        assert!(result.contains("modified line"));
    }

    #[test]
    fn test_format_diff_with_context_empty_changes() {
        let all_lines = vec![
            (1, "line 1".to_string(), ChangeType::Unchanged),
            (2, "line 2".to_string(), ChangeType::Unchanged),
        ];
        let diff = create_test_diff("test.txt", all_lines, vec![]);

        let result = DiffFormatter::format_diff_with_context(&diff, 0, "s/old/new/");

        // Should contain the file path
        assert!(result.contains("test.txt"));
        // Should indicate 0 total changes
        assert!(result.contains("Total: 0 changes"));
    }

    #[test]
    fn test_format_diff_with_context_distant_changes() {
        let all_lines = vec![
            (1, "line 1".to_string(), ChangeType::Unchanged),
            (2, "modified 1".to_string(), ChangeType::Modified),
            (3, "line 3".to_string(), ChangeType::Unchanged),
            (4, "line 4".to_string(), ChangeType::Unchanged),
            (5, "line 5".to_string(), ChangeType::Unchanged),
            (6, "line 6".to_string(), ChangeType::Unchanged),
            (7, "modified 2".to_string(), ChangeType::Modified),
            (8, "line 8".to_string(), ChangeType::Unchanged),
        ];
        let changes = vec![
            create_test_line_change(2, "modified 1", ChangeType::Modified),
            create_test_line_change(7, "modified 2", ChangeType::Modified),
        ];
        let diff = create_test_diff("test.txt", all_lines, changes);

        let result = DiffFormatter::format_diff_with_context(&diff, 1, "s/old/new/");

        // Should contain "..." placeholder for distant groups
        assert!(result.contains("..."));
    }

    #[test]
    fn test_format_diff_with_context_streaming_mode() {
        let changes = vec![
            create_test_line_change(1, "modified line 1", ChangeType::Modified),
            create_test_line_change(5, "modified line 2", ChangeType::Modified),
        ];
        let diff = FileDiff {
            file_path: "test.txt".to_string(),
            changes,
            all_lines: vec![], // Empty for streaming mode
            printed_lines: vec![],
            quit_status: None,
            is_streaming: true, // Streaming mode
        };

        let result = DiffFormatter::format_diff_with_context(&diff, 2, "s/old/new/");

        // Should still show changes in streaming mode
        assert!(result.contains("modified line 1"));
        assert!(result.contains("modified line 2"));
        assert!(result.contains("Total:"));
    }

    #[test]
    fn test_format_diff_with_context_printed_lines_mode() {
        let diff = FileDiff {
            file_path: "test.txt".to_string(),
            changes: vec![],
            all_lines: vec![],
            printed_lines: vec!["printed line 1".to_string(), "printed line 2".to_string()],
            quit_status: None,
            is_streaming: false,
        };

        let result = DiffFormatter::format_diff_with_context(&diff, 0, "/pattern/p");

        // Should show printed lines
        assert!(result.contains("printed line 1"));
        assert!(result.contains("printed line 2"));
        // Should not show Total summary for printed lines mode
        assert!(!result.contains("Total:"));
    }

    #[test]
    fn test_format_dry_run_header_basic() {
        let result = DiffFormatter::format_dry_run_header("s/foo/bar/");

        assert!(result.contains("Dry run"));
        assert!(result.contains("s/foo/bar/"));
        assert!(result.ends_with("\n\n"));
    }

    #[test]
    fn test_format_dry_run_header_complex_expression() {
        let result = DiffFormatter::format_dry_run_header("1,10{s/foo/bar/; s/baz/qux/}");

        assert!(result.contains("Dry run"));
        assert!(result.contains("1,10{s/foo/bar/; s/baz/qux/}"));
    }

    #[test]
    fn test_format_dry_run_header_with_special_chars() {
        let result = DiffFormatter::format_dry_run_header("s/.*\n\t//g");

        assert!(result.contains("Dry run"));
        assert!(result.contains(r"s/.*\n\t//g"));
    }

    #[test]
    fn test_format_history_empty() {
        let result = DiffFormatter::format_history(vec![]);

        assert_eq!(result, "No backup history found.\n");
    }

    #[test]
    fn test_format_history_single_backup() {
        let backup = create_test_backup("backup-123", "s/foo/bar/", vec!["file1.txt", "file2.txt"]);
        let result = DiffFormatter::format_history(vec![backup]);

        assert!(result.contains("Operation History"));
        assert!(result.contains("backup-123"));
        assert!(result.contains("s/foo/bar/"));
        assert!(result.contains("Files: 2"));
    }

    #[test]
    fn test_format_history_multiple_backups() {
        let backup1 = create_test_backup("backup-001", "s/foo/bar/", vec!["file1.txt"]);
        let backup2 =
            create_test_backup("backup-002", "s/baz/qux/", vec!["file2.txt", "file3.txt"]);
        let result = DiffFormatter::format_history(vec![backup1, backup2]);

        assert!(result.contains("backup-001"));
        assert!(result.contains("s/foo/bar/"));
        assert!(result.contains("Files: 1"));
        assert!(result.contains("backup-002"));
        assert!(result.contains("s/baz/qux/"));
        assert!(result.contains("Files: 2"));
    }

    #[test]
    fn test_format_history_chronological_ordering() {
        // Create backups with different timestamps
        let mut backup1 = create_test_backup("backup-old", "s/old/new/", vec!["file1.txt"]);
        let mut backup2 = create_test_backup("backup-new", "s/new/old/", vec!["file2.txt"]);

        // Manually set timestamps to ensure ordering
        backup1.timestamp = Timestamp::now() - SignedDuration::from_hours(24);
        backup2.timestamp = Timestamp::now();

        let result = DiffFormatter::format_history(vec![backup1, backup2]);

        // Both backups should appear in the result
        assert!(result.contains("backup-old"));
        assert!(result.contains("backup-new"));
    }

    #[test]
    fn test_format_history_with_no_files() {
        let backup = BackupMetadata {
            format_version: 0,
            id: "backup-empty".to_string(),
            timestamp: Timestamp::now(),
            expression: "s/nochange/nochange/".to_string(),
            files: vec![],
        };
        let result = DiffFormatter::format_history(vec![backup]);

        assert!(result.contains("backup-empty"));
        assert!(result.contains("Files: 0"));
    }

    #[test]
    fn test_filter_lines_with_context_no_context() {
        let all_lines = vec![
            (1, "line 1".to_string(), ChangeType::Unchanged),
            (2, "modified".to_string(), ChangeType::Modified),
            (3, "line 3".to_string(), ChangeType::Unchanged),
        ];

        let result = DiffFormatter::filter_lines_with_context(&all_lines, 0);

        // Should only return changed lines
        assert_eq!(result.len(), 1);
        assert_eq!(result[0].0, 2);
        assert_eq!(result[0].1, "modified");
        assert_eq!(result[0].2, ChangeType::Modified);
    }

    #[test]
    fn test_filter_lines_with_context_empty_input() {
        let all_lines = vec![];
        let result = DiffFormatter::filter_lines_with_context(&all_lines, 2);

        assert_eq!(result.len(), 0);
    }

    #[test]
    fn test_filter_lines_with_context_no_changes() {
        let all_lines = vec![
            (1, "line 1".to_string(), ChangeType::Unchanged),
            (2, "line 2".to_string(), ChangeType::Unchanged),
            (3, "line 3".to_string(), ChangeType::Unchanged),
        ];
        let result = DiffFormatter::filter_lines_with_context(&all_lines, 2);

        assert_eq!(result.len(), 0);
    }

    #[test]
    fn test_filter_lines_with_context_groups_nearby_changes() {
        let all_lines = vec![
            (1, "line 1".to_string(), ChangeType::Unchanged),
            (2, "modified 1".to_string(), ChangeType::Modified),
            (3, "line 3".to_string(), ChangeType::Unchanged),
            (4, "modified 2".to_string(), ChangeType::Modified),
            (5, "line 5".to_string(), ChangeType::Unchanged),
        ];
        let result = DiffFormatter::filter_lines_with_context(&all_lines, 1);

        // With context_size=1, threshold is 1*2+1=3
        // Changes at indices 1 and 3 are within threshold (3-1=2 <= 3)
        // So they should be in the same group with context
        assert!(result.len() > 2); // Should include both changes and context
    }

    #[test]
    fn test_filter_lines_with_context_adds_ellipsis_for_distant_groups() {
        let all_lines = vec![
            (1, "line 1".to_string(), ChangeType::Modified),
            (2, "line 2".to_string(), ChangeType::Unchanged),
            (3, "line 3".to_string(), ChangeType::Unchanged),
            (4, "line 4".to_string(), ChangeType::Unchanged),
            (5, "line 5".to_string(), ChangeType::Unchanged),
            (6, "line 6".to_string(), ChangeType::Modified),
        ];
        let result = DiffFormatter::filter_lines_with_context(&all_lines, 1);

        // Should contain "..." for distant groups
        let has_ellipsis = result.iter().any(|(_, content, _)| content == "...");
        assert!(
            has_ellipsis,
            "Expected '...' placeholder in result for distant groups"
        );
    }

    #[test]
    fn test_format_changes_streaming() {
        let changes = vec![
            LineChange {
                line_number: 1,
                content: "modified 1".to_string(),
                change_type: ChangeType::Modified,
                old_content: None,
            },
            LineChange {
                line_number: 5,
                content: "modified 2".to_string(),
                change_type: ChangeType::Added,
                old_content: None,
            },
        ];
        let result = DiffFormatter::format_changes_streaming(&changes, 2);

        assert_eq!(result.len(), 2);
        assert_eq!(result[0].0, 1);
        assert_eq!(result[0].1, "modified 1");
        assert_eq!(result[0].2, ChangeType::Modified);
        assert_eq!(result[1].0, 5);
        assert_eq!(result[1].1, "modified 2");
        assert_eq!(result[1].2, ChangeType::Added);
    }

    #[test]
    fn test_format_changes_streaming_empty() {
        let changes = vec![];
        let result = DiffFormatter::format_changes_streaming(&changes, 2);

        assert_eq!(result.len(), 0);
    }

    #[test]
    fn test_change_type_enum_unchanged() {
        let ct = ChangeType::Unchanged;
        // Ensure it can be cloned and compared
        let ct_clone = ct.clone();
        assert_eq!(ct, ct_clone);
    }

    #[test]
    fn test_change_type_enum_modified() {
        let ct = ChangeType::Modified;
        let ct_clone = ct.clone();
        assert_eq!(ct, ct_clone);
        assert_ne!(ct, ChangeType::Unchanged);
    }

    #[test]
    fn test_change_type_enum_added() {
        let ct = ChangeType::Added;
        assert_ne!(ct, ChangeType::Modified);
        assert_ne!(ct, ChangeType::Unchanged);
    }

    #[test]
    fn test_change_type_enum_deleted() {
        let ct = ChangeType::Deleted;
        assert_ne!(ct, ChangeType::Added);
        assert_ne!(ct, ChangeType::Modified);
        assert_ne!(ct, ChangeType::Unchanged);
    }

    #[test]
    fn test_line_change_creation() {
        let line_change = LineChange {
            line_number: 42,
            content: "test content".to_string(),
            change_type: ChangeType::Modified,
            old_content: Some("old content".to_string()),
        };

        assert_eq!(line_change.line_number, 42);
        assert_eq!(line_change.content, "test content");
        assert_eq!(line_change.change_type, ChangeType::Modified);
        assert_eq!(line_change.old_content, Some("old content".to_string()));
    }

    #[test]
    fn test_line_change_clone() {
        let line_change = LineChange {
            line_number: 1,
            content: "content".to_string(),
            change_type: ChangeType::Added,
            old_content: None,
        };
        let cloned = line_change.clone();

        assert_eq!(cloned.line_number, line_change.line_number);
        assert_eq!(cloned.content, line_change.content);
        assert_eq!(cloned.change_type, line_change.change_type);
    }

    #[test]
    fn test_file_diff_all_change_types() {
        // Test that all change types work in a FileDiff
        let all_lines = vec![
            (1, "unchanged".to_string(), ChangeType::Unchanged),
            (2, "modified".to_string(), ChangeType::Modified),
            (3, "added".to_string(), ChangeType::Added),
            (4, "deleted".to_string(), ChangeType::Deleted),
        ];
        let changes = vec![
            create_test_line_change(2, "modified", ChangeType::Modified),
            create_test_line_change(3, "added", ChangeType::Added),
            create_test_line_change(4, "deleted", ChangeType::Deleted),
        ];
        let diff = create_test_diff("test.txt", all_lines, changes);

        let result = DiffFormatter::format_diff_with_context(&diff, 0, "test/");

        // Verify all change types are represented
        assert!(result.contains("modified"));
        assert!(result.contains("added"));
        assert!(result.contains("deleted"));
        assert!(result.contains("Total: 3 changes"));
    }

    #[test]
    fn test_format_diff_indicators() {
        let all_lines = vec![
            (1, "unchanged".to_string(), ChangeType::Unchanged),
            (2, "modified".to_string(), ChangeType::Modified),
            (3, "added".to_string(), ChangeType::Added),
            (4, "deleted".to_string(), ChangeType::Deleted),
        ];
        let changes = vec![
            create_test_line_change(2, "modified", ChangeType::Modified),
            create_test_line_change(3, "added", ChangeType::Added),
            create_test_line_change(4, "deleted", ChangeType::Deleted),
        ];
        let diff = create_test_diff("test.txt", all_lines, changes);

        let result = DiffFormatter::format_diff_with_context(&diff, 0, "test/");

        // With context_size=0, unchanged lines are filtered out
        // Check for indicators on changed lines
        assert!(
            result.contains("L2:"),
            "Should contain L2 for modified line"
        );
        assert!(result.contains("L3:"), "Should contain L3 for added line");
        assert!(result.contains("L4:"), "Should contain L4 for deleted line");

        // Check for the content
        assert!(result.contains("modified"));
        assert!(result.contains("added"));
        assert!(result.contains("deleted"));
    }

    #[test]
    fn test_filter_lines_with_context_boundary_conditions() {
        // Test with changes at the beginning and end of file
        let all_lines = vec![
            (1, "first modified".to_string(), ChangeType::Modified),
            (2, "line 2".to_string(), ChangeType::Unchanged),
            (3, "line 3".to_string(), ChangeType::Unchanged),
            (4, "last modified".to_string(), ChangeType::Modified),
        ];
        let result = DiffFormatter::filter_lines_with_context(&all_lines, 1);

        // Should handle boundaries correctly
        assert!(!result.is_empty());
        // First result should be near line 1
        assert_eq!(result[0].0, 1);
        // Last result should be near line 4
        assert_eq!(result[result.len() - 1].0, 4);
    }

    #[test]
    fn test_filter_lines_with_context_single_change() {
        let all_lines = vec![
            (1, "line 1".to_string(), ChangeType::Unchanged),
            (2, "modified".to_string(), ChangeType::Modified),
            (3, "line 3".to_string(), ChangeType::Unchanged),
        ];
        let result = DiffFormatter::filter_lines_with_context(&all_lines, 1);

        // Should include the change and context
        assert!(!result.is_empty());
        let has_modified = result
            .iter()
            .any(|(_, content, ct)| content == "modified" && *ct == ChangeType::Modified);
        assert!(has_modified);
    }

    #[test]
    fn test_filter_lines_with_context_large_context_size() {
        let all_lines = vec![
            (1, "line 1".to_string(), ChangeType::Unchanged),
            (2, "line 2".to_string(), ChangeType::Unchanged),
            (3, "modified".to_string(), ChangeType::Modified),
            (4, "line 4".to_string(), ChangeType::Unchanged),
            (5, "line 5".to_string(), ChangeType::Unchanged),
        ];
        let result = DiffFormatter::filter_lines_with_context(&all_lines, 10);

        // With large context, should include most/all lines
        assert!(result.len() >= 3); // At minimum: the change and some context
    }

    #[test]
    fn test_format_history_various_expressions() {
        let backups = vec![
            create_test_backup("b1", "s/foo/bar/", vec!["f1.txt"]),
            create_test_backup("b2", "1,10d", vec!["f2.txt"]),
            create_test_backup("b3", "/pattern/p", vec!["f3.txt"]),
        ];
        let result = DiffFormatter::format_history(backups);

        assert!(result.contains("s/foo/bar/"));
        assert!(result.contains("1,10d"));
        assert!(result.contains("/pattern/p"));
    }
}
