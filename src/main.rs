mod backup_manager;
mod backup_schedule;
mod batch_resources;
mod bre_converter;
mod cli;
mod command;
mod config;
mod diff_formatter;
mod ere_converter;
mod error_helpers;
mod file_processor;
mod logger;
mod metadata_limits;
mod parallel_prepare;
mod parser;
mod path_policy;
mod regex_error;
mod terminal_text;
mod transliteration;

use anyhow::{Context, Result, ensure};
use backup_manager::{BackupManager, BackupMetadata};
use batch_resources::{ScratchBudget, ScratchSpool};
use cli::{Args, BackupAction, FileJsonScriptReadError, RegexFlavor, parse_args};
use command::Command;
use config::{config_file_path, load_config};
use diff_formatter::{DiffFormatter, JsonChanges};
use file_processor::FileDiff;
use file_processor::common::PreviousRegex;
use file_processor::in_memory::WriteOutputs;
use file_processor::streaming::PreparedRewrite;
use logger::init_debug_logging;
use parser::Parser;
use std::collections::{HashMap, HashSet};
use std::fs;
use std::io::{self, BufReader, BufWriter, Seek, Write};
use std::num::NonZeroUsize;
use std::path::{Path, PathBuf};
use std::process::{Command as ProcessCommand, ExitCode};
use std::thread;
use terminal_text::{visible, visible_lines, visible_path};

fn main() -> ExitCode {
    match run().and_then(|status| {
        io::stdout().flush()?;
        Ok(status)
    }) {
        Ok(status) => status,
        Err(error) => {
            eprintln!("Error: {}", visible_lines(&format!("{error:?}")));
            ExitCode::FAILURE
        }
    }
}

fn run() -> Result<ExitCode> {
    let args = match parse_args() {
        Ok(args) => args,
        Err(error) => {
            if let Some(context) = error.downcast_ref::<FileJsonScriptReadError>() {
                return report_file_error(&error, &context.expression, true);
            }
            return Err(error);
        }
    };
    match args {
        Args::Execute {
            expression,
            script_file_ranges: _,
            script_boundaries,
            files,
            dry_run,
            interactive,
            context,
            streaming,
            no_streaming,
            jobs,
            regex_flavor,
            no_backup,
            backup_dir,
            quiet,
            list_width,
            json,
        } => {
            let parser = Parser::new(regex_flavor)
                .with_list_width(list_width)
                .with_script_sources(&expression, script_boundaries);
            if files.is_empty() {
                if let Ok(config) = load_config() {
                    start_debug_logging(&config)?;
                    emit_compatibility_warnings(&expression, regex_flavor, &config);
                }
                return execute_stdin(
                    &expression,
                    &parser,
                    regex_flavor,
                    quiet,
                    dry_run,
                    no_streaming,
                );
            } else {
                let config = match backup_manager::sedx_home()
                    .and_then(|home| config::read_config_at(&home))
                {
                    Ok(config) => config,
                    Err(error) => {
                        return report_startup_error(error, &expression, json, jobs.is_some());
                    }
                };
                return execute_command(
                    &expression,
                    &parser,
                    &files,
                    dry_run,
                    interactive,
                    context,
                    streaming,
                    no_streaming,
                    jobs,
                    regex_flavor,
                    no_backup,
                    backup_dir,
                    quiet,
                    json,
                    config,
                );
            }
        }
        Args::Rollback {
            id,
            allow_legacy,
            backup_dir,
        } => {
            rollback(&BackupManager::configured(backup_dir)?, id, allow_legacy)?;
        }
        Args::History { backup_dir } => {
            show_history(&BackupManager::configured(backup_dir)?)?;
        }
        Args::Status { backup_dir } => {
            show_status(&BackupManager::configured(backup_dir)?)?;
        }
        Args::Backup { action, backup_dir } => {
            if let BackupAction::Maintenance { state_dir } = action {
                let manager = BackupManager::configured_at(backup_dir, &state_dir)?;
                backup_schedule::maintenance(&manager)?;
            } else {
                let manager = BackupManager::configured(backup_dir)?;
                match action {
                    BackupAction::List { verbose } => backup_list(&manager, verbose)?,
                    BackupAction::Show { id } => backup_show(&manager, &id)?,
                    BackupAction::Restore { id, allow_legacy } => {
                        backup_restore(&manager, &id, allow_legacy)?
                    }
                    BackupAction::Remove { id, force } => backup_remove(&manager, &id, force)?,
                    BackupAction::Prune {
                        keep,
                        keep_days,
                        force,
                    } => {
                        backup_prune(&manager, keep, keep_days, force)?;
                    }
                    BackupAction::Status => show_status(&manager)?,
                    BackupAction::Schedule { action } => {
                        if !matches!(action, cli::ScheduleAction::Disable) {
                            manager.verify_store_trust()?;
                        }
                        backup_schedule::run(manager.backups_dir(), action)?;
                    }
                    BackupAction::Maintenance { .. } => unreachable!(),
                }
            }
        }
        Args::Config { show, log_path } => {
            if log_path {
                config_log_path()?;
            } else if show {
                config_show()?;
            } else {
                config_edit()?;
            }
        }
    }

    Ok(ExitCode::SUCCESS)
}

fn start_debug_logging(config: &config::Config) -> Result<()> {
    if let Some(path) = init_debug_logging(config.processing.debug.unwrap_or(false))? {
        tracing::info!("Debug logging enabled. Log file: {}", visible_path(&path));
    }
    Ok(())
}

fn execute_stdin(
    expression: &str,
    parser: &Parser,
    regex_flavor: RegexFlavor,
    quiet: bool,
    dry_run: bool,
    no_streaming: bool,
) -> Result<ExitCode> {
    let commands = parser
        .parse(expression)
        .context("Failed to parse expression")?;

    let mut outputs = WriteOutputs::default();
    let parents = path_policy::validate_script(&commands)?;
    let external_writes = !dry_run && file_processor::common::contains_external_write(&commands);
    let stream = !no_streaming
        && can_use_streaming(&commands)
        && !(external_writes && stdin_output_aliases_stdout(&commands, &parents)?);
    outputs.set_script_parents(parents);
    let status = if stream {
        // A later stdin read can fail after substitutions have already run.
        if external_writes {
            outputs.defer(ScratchBudget::default());
        }
        let processor = file_processor::StreamProcessor::with_regex_flavor(commands, regex_flavor)
            .with_no_default_output(quiet)
            .with_dry_run(dry_run)
            .with_write_outputs(outputs.clone());
        let stdin = io::stdin().lock();
        let stdout = io::stdout().lock();
        if external_writes {
            let mut stdout = StdinOutput {
                writer: stdout,
                error: None,
            };
            let status = processor.process_stdin(stdin, &mut stdout)?;
            outputs.finish()?;
            if outputs.has_staged_outputs() {
                outputs.publish()?;
            }
            if let Some(error) = stdout.error {
                return Err(error).context("Failed to write stdout");
            }
            status
        } else {
            processor.process_stdin(stdin, stdout)?
        }
    } else {
        let mut processor =
            file_processor::FileProcessor::with_regex_flavor(commands, regex_flavor);
        processor.set_write_outputs(outputs);
        processor.set_input_display_name("-");
        processor.set_no_default_output(quiet);
        processor.set_dry_run(dry_run);
        let (output, status) = processor.apply_stdin_reader_with_status(io::stdin().lock())?;
        io::stdout().lock().write_all(&output)?;
        status
    };
    Ok(ExitCode::from(status.unwrap_or_default()))
}

// Keep processing auxiliary writes after a stdout error. A failed input read
// still prevents publication, and a successful run reports the stdout error.
struct StdinOutput<W> {
    writer: W,
    error: Option<io::Error>,
}

impl<W: Write> Write for StdinOutput<W> {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        if self.error.is_none() {
            self.error = self.writer.write_all(buf).err();
        }
        Ok(buf.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        if self.error.is_none() {
            self.error = self.writer.flush().err();
        }
        Ok(())
    }
}

fn stdin_output_aliases_stdout(
    commands: &[Command],
    parents: &path_policy::ScriptParents,
) -> Result<bool> {
    #[cfg(unix)]
    let stdout = {
        use std::os::fd::AsFd;
        io::stdout()
            .as_fd()
            .try_clone_to_owned()
            .map(fs::File::from)
    };
    #[cfg(windows)]
    let stdout = {
        use std::os::windows::io::AsHandle;
        io::stdout()
            .as_handle()
            .try_clone_to_owned()
            .map(fs::File::from)
    };
    let Ok(stdout) = stdout else {
        return Ok(false);
    };
    if !stdout.metadata().is_ok_and(|metadata| metadata.is_file()) {
        return Ok(false);
    }

    // Publishing staged writes after streaming stdout changes both the
    // destination snapshot and the order of writes through the two handles.
    script_outputs_contain(commands, parents, path_policy::FileIdentity::of(&stdout)?)
}

fn script_outputs_contain(
    commands: &[Command],
    parents: &path_policy::ScriptParents,
    identity: path_policy::FileIdentity,
) -> Result<bool> {
    for command in commands {
        if let Command::Group { commands, .. } = command
            && script_outputs_contain(commands, parents, identity)?
        {
            return Ok(true);
        }
        if let Some(filename) = command.output_filename() {
            let directory = parents.directory(filename)?;
            if let Some(file) = path_policy::inspect_output_in(&directory, Path::new(filename))?
                && path_policy::FileIdentity::of(&file)? == identity
            {
                return Ok(true);
            }
        }
    }
    Ok(false)
}

#[allow(clippy::too_many_arguments)]
fn execute_command(
    expression: &str,
    parser: &Parser,
    files: &[String],
    dry_run: bool,
    interactive: bool,
    context: usize,
    streaming: bool,
    no_streaming: bool,
    jobs: Option<NonZeroUsize>,
    regex_flavor: RegexFlavor,
    no_backup: bool,
    backup_dir: Option<String>,
    quiet: bool,
    json: bool,
    config: Option<config::Config>,
) -> Result<ExitCode> {
    let create_config = no_backup && config.is_none();
    let config = config.unwrap_or_default();
    emit_compatibility_warnings(expression, regex_flavor, &config);
    let backup_dir = backup_dir.or_else(|| config.backup.backup_dir.clone());
    let commands = match parser
        .parse(expression)
        .context("Failed to parse expression")
    {
        Ok(commands) => commands,
        Err(error) => return report_startup_error(error, expression, json, jobs.is_some()),
    };

    let parents = match path_policy::validate_script(&commands) {
        Ok(parents) => parents,
        Err(error) => {
            if !dry_run && jobs.is_none() && error.is::<path_policy::ScriptOutputContext>() {
                return report_file_error(&error, expression, json);
            }
            return report_startup_error(error, expression, json, jobs.is_some());
        }
    };

    let mut independent = jobs.is_some()
        && commands.iter().all(|command| {
            matches!(command, Command::Substitution { pattern, flags, range: None, .. }
            if !pattern.is_empty() && (dry_run || flags.write_filename.is_none()))
        });
    let can_rewrite = file_processor::common::can_rewrite_files(&commands, quiet);
    let has_quit = file_processor::common::contains_quit(&commands);
    // Retain the selection preview for quiet input-control scripts. Other
    // read-only scripts report only what they explicitly print.
    let preview_selection =
        quiet && !can_rewrite && file_processor::common::contains_input_read(&commands);
    let report_changes = can_rewrite || preview_selection;
    let supports_streaming = can_use_streaming(&commands);

    let descriptor_limit = match batch_resources::worker_descriptor_limit(&commands) {
        Ok(limit) => limit,
        Err(error) => {
            return report_processing_error(Path::new(&files[0]), &error, expression, json);
        }
    };
    let scratch = ScratchBudget::default();
    let mut retained_paths = 0usize;
    let mut seen = HashSet::new();
    let mut file_paths = Vec::new();
    let mut identities = HashSet::new();
    let mut input_details = Vec::new();
    let mut sizes = Vec::new();
    let mut input_error = None;
    let mut operands = files.iter();
    for display_name in operands.by_ref() {
        let operand = PathBuf::from(display_name);
        let (path, binding, metadata) =
            match path_policy::resolve_operand(&operand, jobs.is_some() && !has_quit) {
                Ok(Some((path, binding, metadata))) => (path, Some(binding), Some(metadata)),
                Ok(None) => (operand, None, None),
                Err(error) if jobs.is_some() || has_quit => {
                    // An earlier quit can stop execution before this operand.
                    input_error = Some((operand, error));
                    break;
                }
                Err(error) => return report_startup_error(error, expression, json, false),
            };
        if seen.insert(path.clone()) {
            // Reserve for the coordinator and the backup/restore metadata copies.
            retained_paths = retained_paths
                .saturating_add(2048 + 16 * path.as_os_str().len())
                .saturating_add(display_name.len());
            if retained_paths > 64 * 1024 * 1024 {
                return report_processing_error(
                    &path,
                    &anyhow::anyhow!(
                        "Batch metadata exceeds 64 MiB. Split the input into smaller groups."
                    ),
                    expression,
                    json,
                );
            }
            if independent && let (Some(binding), Some(metadata)) = (binding, metadata) {
                independent = identities.insert(binding.file);
                sizes.push(metadata.len());
            }
            input_details.push(InputDetails {
                binding,
                display_name,
            });
            file_paths.push(path);
        }
    }

    if file_paths.is_empty()
        && let Some((path, error)) = input_error
    {
        return report_processing_error(&path, &error, expression, json);
    }

    drop(seen);
    drop(identities);
    let inputs: HashMap<_, _> = file_paths
        .iter()
        .map(PathBuf::as_path)
        .zip(input_details)
        .collect();
    let mut files_to_apply = Vec::new();
    let mut prepared_rewrites = HashMap::new();
    let temp_dir = std::env::temp_dir();
    let mut report = match ScratchSpool::spool(&temp_dir, &scratch, None) {
        Ok(file) => BufWriter::new(file),
        Err(error) => return report_processing_error(&temp_dir, &error, expression, json),
    };
    let mut report_count = 0;
    let preview_header = (dry_run || interactive) && !json;
    let header = if json {
        DiffFormatter::write_json_header(&mut report, expression)
    } else if preview_header {
        writeln!(
            report,
            "{}",
            DiffFormatter::format_dry_run_header(expression)
        )
    } else {
        Ok(())
    };
    if let Err(error) = header {
        return report_processing_error(&temp_dir, &error.into(), expression, json);
    }

    let max_mem_bytes =
        (config.processing.max_memory_mb.unwrap_or(100) as u64).saturating_mul(1024 * 1024);
    let config_streaming = config.processing.streaming.unwrap_or(false);

    let previous_regex = PreviousRegex::default();
    let mut input_status = ExitCode::SUCCESS;
    let mut quit_status = None;
    let mut write_outputs = if dry_run {
        WriteOutputs::default()
    } else {
        let later_operands = input_error
            .iter()
            .map(|(path, _)| path.clone())
            .chain(operands.map(PathBuf::from));
        match WriteOutputs::for_files(&commands, &file_paths, later_operands, has_quit) {
            Ok(outputs) => outputs,
            Err((path, error)) => return report_processing_error(path, &error, expression, json),
        }
    };
    write_outputs.set_script_parents(parents);
    // A file JSON startup failure must leave script outputs untouched, even
    // when an invalid input can only be reported after checking for quit.
    if (json
        || interactive
        || jobs.is_some()
        || create_config
        || config.processing.debug.unwrap_or(false))
        && !dry_run
        && file_processor::common::contains_external_write(&commands)
    {
        write_outputs.defer(scratch.clone());
    }
    let preparation = Preparation {
        commands: &commands,
        regex_flavor,
        quiet,
        dry_run,
        context,
        json,
        report_changes,
        preview_header,
        can_rewrite,
        preview_selection,
        scratch: &scratch,
        inputs: &inputs,
    };
    let mut append_report = |index: usize, preview: Result<FilePreview>| -> Result<Option<u8>> {
        let file_path = &file_paths[index];
        let (diff, changed, mut json_changes, prepared) = preview?;
        if let Some(prepared) = prepared {
            prepared_rewrites.insert(file_path, prepared);
        }
        if changed {
            files_to_apply.push(file_path.clone());
        }
        if json {
            if report_count > 0 {
                report.write_all(b",")?;
            }
            DiffFormatter::write_json_file(&mut report, &diff, json_changes.as_mut())?;
        } else {
            if preview_header && report_changes && !diff.changes.is_empty() {
                for line in &diff.printed_lines {
                    writeln!(report, "{line}")?;
                }
                write!(
                    report,
                    "{}",
                    DiffFormatter::format_file_changes(&diff, context)
                )?;
            } else {
                write!(
                    report,
                    "{}",
                    DiffFormatter::format_diff(&diff, context, None)
                )?;
            }
        }
        report_count += 1;
        Ok(diff.quit_status)
    };
    let use_streaming = |size| {
        supports_streaming
            && !no_streaming
            && (streaming || config_streaming || size >= max_mem_bytes)
    };

    if independent {
        let workers = jobs
            .map_or(1, NonZeroUsize::get)
            .min(descriptor_limit)
            .min(thread::available_parallelism().map_or(1, NonZeroUsize::get));
        let growth = parallel_prepare::ReplacementGrowth::for_commands(&commands);
        let mut last_estimate = None;
        let result = parallel_prepare::prepare_in_order(
            &file_paths,
            &sizes,
            workers,
            max_mem_bytes,
            |index| {
                // A job that did not fit the previous window is considered again.
                if let Some((previous, estimate)) = last_estimate
                    && previous == index
                {
                    return estimate;
                }
                let path = file_paths[index].as_path();
                let estimate =
                    growth.working_set(path, inputs[path].binding, sizes[index], max_mem_bytes);
                last_estimate = Some((index, estimate));
                estimate
            },
            |path, size| {
                preparation.file(
                    path,
                    use_streaming(size),
                    &PreviousRegex::default(),
                    &write_outputs,
                )
            },
            |index, preview| append_report(index, Ok(preview)).map(|_| ()),
        );
        if let Err((path, error)) = result {
            return report_processing_error(path, &error, expression, json);
        }
    } else {
        for (index, file_path) in file_paths.iter().enumerate() {
            let metadata = match inputs[file_path.as_path()]
                .binding
                .ok_or_else(|| io::Error::from(io::ErrorKind::NotFound))
                .and_then(|_| fs::metadata(file_path))
            {
                Ok(metadata) => metadata,
                Err(err) if jobs.is_some() => {
                    return report_processing_error(file_path, &err.into(), expression, json);
                }
                Err(err) => {
                    eprintln!(
                        "{}",
                        error_helpers::file_error(file_path, "resolving", &err)
                    );
                    input_status = ExitCode::from(2);
                    continue;
                }
            };
            let use_streaming = use_streaming(metadata.len());

            let preview =
                preparation.file(file_path, use_streaming, &previous_regex, &write_outputs);
            quit_status = match append_report(index, preview) {
                Ok(status) => status,
                Err(error) => return report_processing_error(file_path, &error, expression, json),
            };
            if quit_status.is_some() {
                break;
            }
        }
    }

    if let Err(error) = write_outputs.finish() {
        if !json && jobs.is_none() {
            return Err(error);
        }
        eprintln!("{}", visible_lines(&format!("{error:#}")));
        return report_empty_failure(expression, json);
    }
    if quit_status.is_none()
        && let Some((path, error)) = input_error
    {
        if jobs.is_none() && !json {
            return Err(error);
        }
        return report_processing_error(&path, &error, expression, json);
    }
    let status = if input_status == ExitCode::SUCCESS {
        ExitCode::from(quit_status.unwrap_or_default())
    } else {
        input_status
    };
    let has_changes = !files_to_apply.is_empty();
    let finish_report = || -> io::Result<_> {
        if json {
            report.write_all(if report_count == 0 { b"]}" } else { b"]}\n" })?;
        }
        let mut report = report.into_inner().map_err(|error| error.into_error())?;
        report.rewind()?;
        Ok(report)
    };
    let mut report = match finish_report() {
        Ok(report) => report,
        Err(error) => return report_processing_error(&temp_dir, &error.into(), expression, json),
    };

    // Both processors can discover invalid regexes during preparation.
    if let Err(error) = start_debug_logging(&config) {
        return report_startup_error(error, expression, json, jobs.is_some());
    }
    if create_config && let Err(error) = config::ensure_complete_config() {
        return report_startup_error(error, expression, json, jobs.is_some());
    }

    // Ordinary runs publish script output before applying input edits.
    if !interactive
        && jobs.is_none()
        && let Err(error) = write_outputs.publish()
    {
        return report_startup_error(error, expression, json, false);
    }

    let has_pending_work = has_changes || write_outputs.has_staged_outputs();
    if dry_run || !has_pending_work || interactive {
        io::copy(&mut report, &mut io::stdout().lock())?;
    }

    if dry_run || !has_pending_work {
        if !has_changes && !dry_run && !json {
            writeln!(io::stdout().lock(), "\nNo changes to apply.")?;
        }
        return Ok(status);
    }

    if interactive {
        let mut stdout = io::stdout();
        let mut stderr = io::stderr();
        let prompt_output: &mut dyn Write = if json {
            stdout.flush()?;
            &mut stderr
        } else {
            &mut stdout
        };
        if has_changes {
            write!(
                prompt_output,
                "\nApply changes to {} file(s)? [y/N] ",
                files_to_apply.len()
            )?;
        } else {
            write!(prompt_output, "\nWrite script output files? [y/N] ")?;
        }
        prompt_output.flush()?;
        let mut input = String::new();
        io::stdin().read_line(&mut input)?;
        if !input.trim().eq_ignore_ascii_case("y") {
            writeln!(prompt_output, "Operation cancelled.")?;
            return Ok(status);
        }
    }

    // Paths can change while the user is reviewing the preview.
    if let Err(error) = write_outputs.verify_script_parents(&commands) {
        return report_apply_error(error, expression, json, jobs.is_some(), interactive);
    }
    if let Err(error) = write_outputs.verify_staged() {
        return report_apply_error(error, expression, json, jobs.is_some(), interactive);
    }
    let mut apply_space = batch_resources::ApplySpace::default();
    for path in &files_to_apply {
        let mut verify = || -> Result<()> {
            path_policy::validate_operand(path)?
                .with_context(|| format!("Input file disappeared: {}", visible_path(path)))?;
            prepared_rewrites
                .get(path)
                .context("Missing prepared file rewrite")?
                .verify_batch_target(path, &mut apply_space)
        };
        if let Err(error) = verify() {
            let error = error.context(format!(
                "Cannot verify prepared rewrite for {}",
                visible_path(path)
            ));
            if interactive {
                return Err(error);
            }
            eprintln!("{}", visible_lines(&format!("{error:#}")));
            return report_empty_failure(expression, json);
        }
    }

    let mut apply = || -> Result<Option<String>> {
        if !has_changes {
            Ok(None)
        } else if no_backup {
            backup_manager::apply_prepared(&files_to_apply, &mut prepared_rewrites, None)?;
            Ok(None)
        } else {
            let manager = backup_manager::BackupManager::configured(backup_dir.clone())?;
            // Create the default config only after the selected store passes
            // the trust check. The edit revalidates the store under its lock.
            manager.verify_store_trust()?;
            load_config()?;
            manager
                .edit_with_backup(expression, &files_to_apply, &mut prepared_rewrites)
                .map(Some)
        }
    };
    let backup_id = match apply() {
        Ok(id) => id,
        Err(mut error) => {
            if let Some(paths) = write_outputs.staged_output_paths() {
                error = error.context(format!("Untouched script outputs: [{paths}]"));
            }
            return report_apply_error(error, expression, json, jobs.is_some(), interactive);
        }
    };

    if let Err(mut error) = write_outputs.publish() {
        if has_changes {
            let paths = files_to_apply
                .iter()
                .map(|path| visible_path(path))
                .collect::<Vec<_>>()
                .join(", ");
            error = error.context(format!("Already applied input edits to: {paths}"));
        }
        if let Some(id) = &backup_id {
            let directory_arg = backup_dir.as_deref().map_or_else(String::new, |path| {
                format!(
                    " --backup-dir {}",
                    terminal_text::shell_path_arg(Path::new(path))
                )
            });
            eprintln!("Backup ID: {id}");
            eprintln!("Rollback with: sedx rollback {id}{directory_arg}");
        }
        return report_apply_error(error, expression, json, jobs.is_some(), interactive);
    }

    if !interactive {
        io::copy(&mut report, &mut io::stdout().lock())?;
    }

    if let Some(id) = backup_id
        && !json
    {
        let mut stdout = io::stdout().lock();
        writeln!(stdout, "\nBackup ID: {id}")?;
        writeln!(stdout, "Rollback with: sedx rollback {id}")?;
    }

    Ok(status)
}

type FilePreview = (FileDiff, bool, Option<JsonChanges>, Option<PreparedRewrite>);

struct InputDetails<'a> {
    binding: Option<path_policy::OperandBinding>,
    display_name: &'a str,
}

struct Preparation<'a> {
    commands: &'a [Command],
    regex_flavor: RegexFlavor,
    quiet: bool,
    dry_run: bool,
    context: usize,
    json: bool,
    report_changes: bool,
    preview_header: bool,
    can_rewrite: bool,
    preview_selection: bool,
    scratch: &'a ScratchBudget,
    inputs: &'a HashMap<&'a Path, InputDetails<'a>>,
}

impl Preparation<'_> {
    fn file(
        &self,
        file_path: &Path,
        use_streaming: bool,
        previous_regex: &PreviousRegex,
        write_outputs: &WriteOutputs,
    ) -> Result<FilePreview> {
        let Self {
            commands,
            regex_flavor,
            quiet,
            dry_run,
            context,
            json,
            report_changes,
            preview_header,
            can_rewrite,
            preview_selection,
            scratch,
            ..
        } = *self;
        let InputDetails {
            binding,
            display_name,
        } = self.inputs[file_path];
        if !report_changes {
            (|| {
                let mut writer = io::sink();
                let diff = if use_streaming {
                    file_processor::StreamProcessor::with_regex_flavor(
                        commands.to_vec(),
                        regex_flavor,
                    )
                    .with_scratch_budget(scratch.clone())
                    .with_previous_regex(previous_regex.clone())
                    .with_input_display_name(display_name)
                    .with_no_default_output(quiet)
                    .with_print_line_to_stdout(false)
                    .with_escape_preview_prints(preview_header)
                    .without_changes()
                    .process_reader_to_writer(
                        BufReader::new(path_policy::open_bound_input(file_path, binding)?),
                        &mut writer,
                        &file_path.to_string_lossy(),
                    )?
                } else {
                    let mut fp = file_processor::FileProcessor::with_regex_flavor(
                        commands.to_vec(),
                        regex_flavor,
                    );
                    fp.set_input_display_name(display_name);
                    fp.set_input_binding(binding);
                    fp.set_previous_regex(previous_regex.clone());
                    fp.set_write_outputs(write_outputs.clone());
                    fp.set_no_default_output(quiet);
                    fp.set_dry_run(dry_run);
                    fp.set_escape_preview_prints(preview_header);
                    fp.preview_file_rewrite(file_path, Some(&mut writer), false)?
                        .0
                };
                Ok((diff, false, None, None))
            })()
        } else if use_streaming {
            let mut sp =
                file_processor::StreamProcessor::with_regex_flavor(commands.to_vec(), regex_flavor)
                    .with_scratch_budget(scratch.clone())
                    .with_previous_regex(previous_regex.clone())
                    .with_context_size(context)
                    .with_print_line_to_stdout(false)
                    .with_escape_preview_prints(preview_header)
                    .with_no_default_output(quiet)
                    .with_write_outputs(write_outputs.clone())
                    .with_input_display_name(display_name)
                    .with_input_binding(binding)
                    .with_dry_run(dry_run);
            if can_rewrite {
                (|| {
                    let prepare = !dry_run;
                    if !(prepare || quiet && json) {
                        let (diff, changed) = sp.preview_file_rewrite(file_path)?;
                        return Ok((diff, changed, None, None));
                    }
                    let mut json_changes = (quiet && json)
                        .then(|| JsonChanges::with_budget(scratch))
                        .transpose()?;
                    let mut text_changes = Vec::new();
                    let record = |change| {
                        if let Some(changes) = &mut json_changes {
                            changes.push(&change)?;
                        } else {
                            text_changes.push(change);
                        }
                        Ok(())
                    };
                    let (mut diff, changed, rewrite) = if prepare {
                        let (diff, prepared) = sp.prepare_file_rewrite(file_path, record)?;
                        let changed = prepared.is_some();
                        (diff, changed, prepared)
                    } else {
                        let (diff, changed) = sp.visit_file_rewrite(file_path, record)?;
                        (diff, changed, None)
                    };
                    if let Some(changes) = &mut json_changes {
                        changes.finish()?;
                    }
                    diff.changes.extend(text_changes);
                    Ok((diff, changed, json_changes, rewrite))
                })()
            } else if json {
                let mut sp = sp.with_read_only_selection_preview();
                (|| {
                    let mut changes = JsonChanges::with_budget(scratch)?;
                    let (diff, _) =
                        sp.visit_file_rewrite(file_path, |change| Ok(changes.push(&change)?))?;
                    changes.finish()?;
                    Ok((diff, false, Some(changes), None))
                })()
            } else {
                sp.with_read_only_selection_preview()
                    .preview_file_rewrite(file_path)
                    .map(|(diff, _)| (diff, false, None, None))
            }
        } else {
            let mut fp =
                file_processor::FileProcessor::with_regex_flavor(commands.to_vec(), regex_flavor);
            fp.set_input_display_name(display_name);
            fp.set_input_binding(binding);
            fp.set_previous_regex(previous_regex.clone());
            fp.set_write_outputs(write_outputs.clone());
            fp.set_no_default_output(quiet);
            fp.set_dry_run(dry_run);
            fp.set_escape_preview_prints(preview_header);
            fp.preview_file_rewrite(file_path, None, preview_selection)
                .and_then(|(diff, rewrite)| {
                    let rewrite = rewrite.filter(|_| can_rewrite);
                    let changed = rewrite.is_some();
                    let prepared = rewrite
                        .filter(|_| !dry_run)
                        .map(|(before, after, identity)| {
                            PreparedRewrite::from_snapshot(
                                file_path, &before, &after, identity, scratch,
                            )
                        })
                        .transpose()?;
                    Ok((diff, changed, None, prepared))
                })
        }
    }
}

fn report_apply_error(
    error: anyhow::Error,
    expression: &str,
    json: bool,
    batch: bool,
    preview_shown: bool,
) -> Result<ExitCode> {
    if preview_shown {
        Err(error)
    } else {
        report_startup_error(error, expression, json, batch)
    }
}

fn report_startup_error(
    error: anyhow::Error,
    expression: &str,
    json: bool,
    batch: bool,
) -> Result<ExitCode> {
    if json || batch {
        report_file_error(&error, expression, json)
    } else {
        Err(error)
    }
}

fn report_file_error(error: &anyhow::Error, expression: &str, json: bool) -> Result<ExitCode> {
    eprintln!("{}", visible_lines(&format!("{error:#}")));
    report_empty_failure(expression, json)
}

fn report_processing_error(
    file_path: &std::path::Path,
    error: &anyhow::Error,
    expression: &str,
    json: bool,
) -> Result<ExitCode> {
    eprintln!(
        "{}",
        visible_lines(&format_processing_error(file_path, error))
    );
    report_empty_failure(expression, json)
}

fn report_empty_failure(expression: &str, json: bool) -> Result<ExitCode> {
    if json {
        DiffFormatter::write_json(io::stdout().lock(), &mut [], expression)?;
    }
    Ok(ExitCode::FAILURE)
}

fn format_processing_error(file_path: &std::path::Path, error: &anyhow::Error) -> String {
    if error.is::<path_policy::ScriptOutputContext>() {
        return format!("{error:#}");
    }
    for cause in error.chain() {
        if let Some(io_error) = cause.downcast_ref::<io::Error>() {
            return error_helpers::file_error(file_path, "processing", io_error);
        }
    }

    format!("Error processing {}: {}", visible_path(file_path), error)
}

fn emit_compatibility_warnings(
    expression: &str,
    regex_flavor: RegexFlavor,
    config: &config::Config,
) {
    if config.compatibility.show_warnings != Some(true) || regex_flavor != RegexFlavor::PCRE {
        return;
    }

    for warning in pcre_compatibility_warnings(expression) {
        eprintln!("Warning: {}", warning);
    }
}

fn pcre_compatibility_warnings(expression: &str) -> Vec<&'static str> {
    let mut warnings = Vec::new();
    if expression.contains(r"\d")
        || expression.contains(r"\w")
        || expression.contains(r"\s")
        || expression.contains("(?")
    {
        warnings.push(
            "PCRE-specific regex syntax may not behave the same as GNU sed BRE/ERE; use -E or -B for GNU-compatible parsing.",
        );
    }
    if expression.contains("$1")
        || expression.contains("$2")
        || expression.contains("$3")
        || expression.contains("${")
    {
        warnings.push(
            "PCRE-style replacement backreferences differ from GNU sed; GNU sed uses \\1-style replacement references.",
        );
    }
    warnings
}

fn can_use_streaming(commands: &[Command]) -> bool {
    for cmd in commands {
        match cmd {
            Command::Substitution { .. }
            | Command::Transliterate { .. }
            | Command::Delete { .. }
            | Command::DeleteFirstLine { .. }
            | Command::QuitWithoutPrint { .. }
            | Command::Print { .. }
            | Command::Quit { .. }
            | Command::Hold { .. }
            | Command::HoldAppend { .. }
            | Command::Get { .. }
            | Command::GetAppend { .. }
            | Command::Exchange { .. }
            | Command::Next { .. }
            | Command::NextAppend { .. }
            | Command::PrintFirstLine { .. }
            | Command::List { .. }
            | Command::PrintLineNumber { .. }
            | Command::PrintFilename { .. }
            | Command::ClearPatternSpace { .. } => {}
            Command::Insert { .. } | Command::Append { .. } | Command::EmptyInsertion { .. } => {}
            Command::Change { .. } => {}
            Command::Group {
                commands: inner, ..
            } => {
                if !can_use_streaming(inner) {
                    return false;
                }
            }
            _ => return false,
        }
    }
    true
}

fn rollback(bm: &BackupManager, id: Option<String>, allow_legacy: bool) -> Result<()> {
    if let Some(id) = id {
        bm.restore_selected(&id, allow_legacy)?;
    } else {
        bm.restore_latest()?;
    }
    println!("\n✅ Rollback complete");
    Ok(())
}

fn show_history(bm: &BackupManager) -> Result<()> {
    let (backups, limit_error) = bm.backup_listing()?;
    println!("{}", diff_formatter::DiffFormatter::format_history(backups));
    report_incomplete_backups(limit_error)
}

fn report_incomplete_backups(limit_error: Option<anyhow::Error>) -> Result<()> {
    match limit_error {
        Some(error) => Err(error).context("Backup output is incomplete"),
        None => Ok(()),
    }
}

fn show_status(bm: &BackupManager) -> Result<()> {
    let (inventory, policy) = bm.status_inventory()?;
    let (backups, count, bytes, limit_error) = inventory.summarize();
    println!("Backup directory: {}", visible_path(bm.backups_dir()));
    println!("Total backups: {count}");
    println!("Snapshot size: {bytes} bytes");
    println!(
        "Limits: {} days, {} bytes, {} operations",
        policy.keep_days,
        policy.max_bytes(),
        policy.keep_operations
    );
    if let Some(last) = backups.last() {
        let label = if limit_error.is_some() {
            "Last readable backup"
        } else {
            "Last backup"
        };
        println!(
            "{label}: {} ({})",
            visible(&last.id),
            last.timestamp.strftime("%Y-%m-%d %H:%M:%S%.f UTC")
        );
    }
    let schedule_status = backup_schedule::run(bm.backups_dir(), cli::ScheduleAction::Status);
    report_incomplete_backups(limit_error)?;
    schedule_status
}

fn backup_list(bm: &BackupManager, verbose: bool) -> Result<()> {
    let (backups, limit_error) = bm.backup_listing()?;
    for b in backups {
        if verbose {
            println!("{}", visible(&format!("{b:?}")));
        } else {
            println!("{}", b.id);
        }
    }
    report_incomplete_backups(limit_error)
}

fn resolve_backup<'a>(backups: &'a [BackupMetadata], id: &str) -> Result<&'a BackupMetadata> {
    ensure!(!id.is_empty(), "Backup ID cannot be empty");
    if let Some(exact) = backups.iter().find(|backup| backup.id == id) {
        return Ok(exact);
    }

    let mut matches = backups.iter().filter(|backup| backup.id.starts_with(id));
    let backup = matches
        .next()
        .with_context(|| format!("Backup not found: {id:?}"))?;
    ensure!(
        matches.next().is_none(),
        "Ambiguous backup ID prefix {id:?}. Use a longer unique prefix or a full ID from `sedx backup list`."
    );
    Ok(backup)
}

#[cfg(test)]
#[test]
fn backup_resolution_is_independent_of_inventory_order() {
    let metadata = |id: &str| BackupMetadata {
        id: id.into(),
        format_version: 0,
        timestamp: jiff::Timestamp::UNIX_EPOCH,
        expression: String::new(),
        files: Vec::new(),
    };
    for backups in [
        [metadata("202612-abc"), metadata("202612-a")],
        [metadata("202612-a"), metadata("202612-abc")],
    ] {
        assert_eq!(resolve_backup(&backups, "202612-a").unwrap().id, "202612-a");
        assert_eq!(
            resolve_backup(&backups, "202612-ab").unwrap().id,
            "202612-abc"
        );
        assert!(resolve_backup(&backups, "202612").is_err());
    }
}

fn backup_show(bm: &BackupManager, id: &str) -> Result<()> {
    if let Some(backup) = bm.metadata_by_id(id)? {
        println!("{}", visible(&format!("{backup:?}")));
        return Ok(());
    }
    let backups = bm.list_backups()?;
    let backup = resolve_backup(&backups, id)?;
    println!("{}", visible(&format!("{backup:?}")));
    Ok(())
}

fn backup_restore(bm: &BackupManager, id: &str, allow_legacy: bool) -> Result<()> {
    bm.restore_selected(id, allow_legacy)?;
    println!("Restore successful.");
    Ok(())
}

fn backup_remove(bm: &BackupManager, id: &str, force: bool) -> Result<()> {
    let backups = bm.list_backups()?;
    let backup = resolve_backup(&backups, id)?;
    if !force {
        print!("Remove backup {}? [y/N] ", visible(&backup.id));
        io::stdout().flush()?;
        let mut confirm = String::new();
        io::stdin().read_line(&mut confirm)?;
        if !confirm.trim().eq_ignore_ascii_case("y") {
            return Ok(());
        }
    }
    bm.remove_backup_by_id(&backup.id)?;
    println!("Backup removed.");
    Ok(())
}

fn backup_prune(
    bm: &BackupManager,
    keep: Option<usize>,
    keep_days: Option<usize>,
    _force: bool,
) -> Result<()> {
    let count = if let Some(days) = keep_days {
        let days = i64::try_from(days).context("Backup retention in days is out of range")?;
        bm.prune_backups_older_than(days)?
    } else if let Some(keep) = keep {
        bm.prune_backups(keep)?
    } else {
        bm.prune_policy()?
    };
    println!("Pruned {} backups.", count);
    Ok(())
}

fn config_log_path() -> Result<()> {
    let path = logger::try_current_log_path()?;
    println!("{}", terminal_text::single_line_path(&path));
    Ok(())
}

fn config_show() -> Result<()> {
    let path = config_file_path()?;
    let content = config::read_config_text(&path)?;
    println!("{}", content);
    Ok(())
}

fn config_edit() -> Result<()> {
    let editor = std::env::var("EDITOR").unwrap_or_else(|_| "nano".to_string());
    config::edit_config_at(&backup_manager::sedx_home()?, |draft| {
        println!("Opening config file with {}...", visible(&editor));
        let status = ProcessCommand::new(&editor)
            .arg(draft)
            .status()
            .with_context(|| format!("Failed to open editor: {}", visible(&editor)))?;
        anyhow::ensure!(
            status.success(),
            "Editor exited with failure status: {status}"
        );
        Ok(())
    })?;
    println!("✅ Configuration validated successfully.");
    Ok(())
}
