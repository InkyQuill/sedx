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
mod parser;
mod path_policy;
mod regex_error;
mod transliteration;

use anyhow::{Context, Result};
use backup_manager::BackupManager;
use batch_resources::{ScratchBudget, ScratchFile};
use cli::{Args, BackupAction, RegexFlavor, parse_args};
use command::Command;
use config::{config_file_path, load_config};
use diff_formatter::{DiffFormatter, JsonChanges};
use file_processor::common::PreviousRegex;
use logger::init_debug_logging;
use parser::Parser;
use std::collections::{HashMap, HashSet};
use std::fs;
use std::io::{self, BufReader, BufWriter, Read, Seek, Write};
use std::path::PathBuf;
use std::process::{Command as ProcessCommand, ExitCode};

fn main() -> Result<ExitCode> {
    let args = parse_args()?;

    // Initialize debug logging early (before any operations)
    let log_path = if let Args::Execute { .. } = args {
        let config = load_config();
        match config {
            Ok(cfg) => {
                let debug_enabled = cfg.processing.debug.unwrap_or(false);
                init_debug_logging(debug_enabled)?
            }
            Err(_) => None,
        }
    } else {
        None
    };

    if let Some(ref path) = log_path {
        tracing::info!("Debug logging enabled. Log file: {}", path.display());
    }

    match args {
        Args::Execute {
            expression,
            script_file_ranges,
            script_boundaries,
            files,
            dry_run,
            interactive,
            context,
            streaming,
            no_streaming,
            regex_flavor,
            no_backup,
            backup_dir,
            quiet,
            list_width,
            json,
        } => {
            let parser = Parser::new(regex_flavor)
                .with_list_width(list_width)
                .with_script_sources(&expression, script_boundaries, script_file_ranges);
            if files.is_empty() {
                execute_stdin(&expression, &parser, regex_flavor, quiet, dry_run)?;
            } else {
                return execute_command(
                    &expression,
                    &parser,
                    &files,
                    dry_run,
                    interactive,
                    context,
                    streaming,
                    no_streaming,
                    regex_flavor,
                    no_backup,
                    backup_dir,
                    quiet,
                    json,
                );
            }
        }
        Args::Rollback { id, backup_dir } => {
            rollback(&BackupManager::configured(backup_dir)?, id)?;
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
                    BackupAction::Restore { id } => backup_restore(&manager, &id)?,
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

fn execute_stdin(
    expression: &str,
    parser: &Parser,
    regex_flavor: RegexFlavor,
    quiet: bool,
    dry_run: bool,
) -> Result<()> {
    if let Ok(config) = load_config() {
        emit_compatibility_warnings(expression, regex_flavor, &config);
    }

    let commands = parser
        .parse(expression)
        .context("Failed to parse expression")?;

    path_policy::validate_script(&commands)?;
    let mut input = Vec::new();
    io::stdin().read_to_end(&mut input)?;

    let mut processor = file_processor::FileProcessor::with_regex_flavor(commands, regex_flavor);
    processor.set_no_default_output(quiet);
    processor.set_dry_run(dry_run);

    io::stdout()
        .lock()
        .write_all(&processor.apply_stdin_bytes(&input)?)?;
    Ok(())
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
    regex_flavor: RegexFlavor,
    no_backup: bool,
    backup_dir: Option<String>,
    quiet: bool,
    json: bool,
) -> Result<ExitCode> {
    let config = load_config()?;
    let backup_dir = backup_dir.or_else(|| config.backup.backup_dir.clone());
    emit_compatibility_warnings(expression, regex_flavor, &config);
    let commands = parser
        .parse(expression)
        .context("Failed to parse expression")?;

    path_policy::validate_script(&commands)?;
    let can_rewrite =
        commands_can_modify_files(&commands) || quiet && contains_explicit_print(&commands);
    let has_quit = contains_quit(&commands);
    // Retain the selection preview for quiet input-control scripts. Other
    // read-only scripts report only what they explicitly print.
    let preview_selection = quiet
        && !can_rewrite
        && (has_quit || file_processor::common::contains_input_read(&commands));
    let report_changes = can_rewrite || preview_selection;
    let supports_streaming = can_use_streaming(&commands);

    if let Err(error) = batch_resources::check_descriptors(&commands) {
        return report_processing_error(std::path::Path::new(&files[0]), &error, expression, json);
    }
    let scratch = ScratchBudget::default();
    let mut retained_paths = 0usize;
    let mut seen = HashSet::new();
    let mut file_paths = Vec::new();
    for f in files {
        let path = PathBuf::from(f);
        path_policy::validate_operand(&path)?;
        let path = fs::canonicalize(&path).unwrap_or(path);
        if seen.insert(path.clone()) {
            // Reserve for the coordinator and the backup/restore metadata copies.
            retained_paths = retained_paths.saturating_add(2048 + 16 * path.as_os_str().len());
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
            file_paths.push(path);
        }
    }

    drop(seen);
    let mut files_to_apply = Vec::new();
    let mut prepared_rewrites = HashMap::new();
    let temp_dir = std::env::temp_dir();
    let mut report = match ScratchFile::new(&temp_dir, &scratch) {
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
    let mut output_spool: Option<ScratchFile> = None;

    let max_mem_bytes = config.processing.max_memory_mb.unwrap_or(100) as u64 * 1024 * 1024;
    let config_streaming = config.processing.streaming.unwrap_or(false);

    let previous_regex = PreviousRegex::default();
    let mut input_status = ExitCode::SUCCESS;
    let write_outputs = if dry_run {
        file_processor::in_memory::WriteOutputs::default()
    } else {
        match file_processor::in_memory::WriteOutputs::for_files(&commands, &file_paths) {
            Ok(outputs) => outputs,
            Err((path, error)) => return report_processing_error(path, &error, expression, json),
        }
    };
    for file_path in &file_paths {
        let metadata = match fs::metadata(file_path) {
            Ok(metadata) => metadata,
            Err(err) => {
                eprintln!(
                    "{}",
                    error_helpers::file_error(file_path, "resolving", &err)
                );
                input_status = ExitCode::from(2);
                continue;
            }
        };
        let use_streaming = supports_streaming
            && !no_streaming
            && (streaming || config_streaming || metadata.len() >= max_mem_bytes);

        let preview = if !report_changes {
            (|| {
                if !json && has_quit && output_spool.is_none() {
                    output_spool = Some(ScratchFile::new(&temp_dir, &scratch)?);
                }
                let mut sink = io::sink();
                let mut writer = BufWriter::new(match &mut output_spool {
                    Some(file) => file as &mut dyn Write,
                    None => &mut sink,
                });
                let diff = if use_streaming {
                    file_processor::StreamProcessor::with_regex_flavor(
                        commands.clone(),
                        regex_flavor,
                    )
                    .with_scratch_budget(scratch.clone())
                    .with_previous_regex(previous_regex.clone())
                    .with_no_default_output(quiet)
                    .with_print_line_to_stdout(false)
                    .without_changes()
                    .process_reader_to_writer(
                        BufReader::new(path_policy::open_input(file_path)?),
                        &mut writer,
                        &file_path.to_string_lossy(),
                    )?
                } else {
                    let mut fp = file_processor::FileProcessor::with_regex_flavor(
                        commands.clone(),
                        regex_flavor,
                    );
                    fp.set_previous_regex(previous_regex.clone());
                    fp.set_write_outputs(write_outputs.clone());
                    fp.set_no_default_output(quiet);
                    fp.set_dry_run(dry_run);
                    fp.preview_file_rewrite(file_path, Some(&mut writer), false)?
                        .0
                };
                writer.flush()?;
                drop(writer);
                Ok((diff, false, None))
            })()
        } else if use_streaming {
            let mut sp =
                file_processor::StreamProcessor::with_regex_flavor(commands.clone(), regex_flavor)
                    .with_scratch_budget(scratch.clone())
                    .with_previous_regex(previous_regex.clone())
                    .with_context_size(context)
                    .with_print_line_to_stdout(false)
                    .with_no_default_output(quiet)
                    .with_dry_run(true);
            if can_rewrite {
                (|| {
                    let prepare = !dry_run;
                    if !(prepare || quiet && json) {
                        let (diff, changed) = sp.preview_file_rewrite(file_path)?;
                        return Ok((diff, changed, None));
                    }
                    let mut json_changes = (quiet && json)
                        .then(|| JsonChanges::with_budget(&scratch))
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
                    let (mut diff, changed) = if prepare {
                        let (diff, prepared) = sp.prepare_file_rewrite(file_path, record)?;
                        let changed = prepared.is_some();
                        if let Some(prepared) = prepared {
                            prepared_rewrites.insert(file_path, prepared);
                        }
                        (diff, changed)
                    } else {
                        sp.visit_file_rewrite(file_path, record)?
                    };
                    if let Some(changes) = &mut json_changes {
                        changes.finish()?;
                    }
                    diff.changes.extend(text_changes);
                    Ok((diff, changed, json_changes))
                })()
            } else if json {
                let mut sp = sp.with_read_only_selection_preview();
                (|| {
                    let mut changes = JsonChanges::with_budget(&scratch)?;
                    let (diff, _) =
                        sp.visit_file_rewrite(file_path, |change| Ok(changes.push(&change)?))?;
                    changes.finish()?;
                    Ok((diff, false, Some(changes)))
                })()
            } else {
                sp.with_read_only_selection_preview()
                    .preview_file_rewrite(file_path)
                    .map(|(diff, _)| (diff, false, None))
            }
        } else {
            let mut fp =
                file_processor::FileProcessor::with_regex_flavor(commands.clone(), regex_flavor);
            fp.set_previous_regex(previous_regex.clone());
            fp.set_write_outputs(write_outputs.clone());
            fp.set_no_default_output(quiet);
            fp.set_dry_run(dry_run);
            fp.preview_file_rewrite(file_path, None, preview_selection)
                .and_then(|(diff, rewrite)| {
                    let rewrite = rewrite.filter(|_| can_rewrite);
                    let changed = rewrite.is_some();
                    if !dry_run && let Some((before, after, identity)) = rewrite {
                        let prepared = file_processor::streaming::PreparedRewrite::from_snapshot(
                            file_path, &before, &after, identity, &scratch,
                        )?;
                        prepared_rewrites.insert(file_path, prepared);
                    }
                    Ok((diff, changed, None))
                })
        };

        let append_report = || -> Result<()> {
            let (diff, changed, mut json_changes) = preview?;
            if changed {
                files_to_apply.push(file_path.clone());
            }
            if json {
                if report_count > 0 {
                    report.write_all(b",")?;
                }
                DiffFormatter::write_json_file(&mut report, &diff, json_changes.as_mut())?;
            } else {
                if let Some(output) = &mut output_spool {
                    if diff.printed_lines.is_empty() && output.stream_position()? > 0 {
                        output.rewind()?;
                        io::copy(output, &mut report)?;
                        writeln!(report)?;
                    }
                    output.set_len(0)?;
                    output.rewind()?;
                }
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
                        DiffFormatter::format_diff_with_context(&diff, context, expression)
                    )?;
                }
            }
            report_count += 1;
            Ok(())
        };
        if let Err(error) = append_report() {
            return report_processing_error(file_path, &error, expression, json);
        }
    }

    write_outputs.flush()?;
    drop(write_outputs);
    drop(output_spool);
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

    if dry_run || !has_changes || interactive {
        io::copy(&mut report, &mut io::stdout().lock())?;
    }

    if dry_run || !has_changes {
        if !has_changes && !dry_run && !json {
            println!("\nNo changes to apply.");
        }
        return Ok(input_status);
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
        write!(
            prompt_output,
            "\nApply changes to {} file(s)? [y/N] ",
            files_to_apply.len()
        )?;
        prompt_output.flush()?;
        let mut input = String::new();
        io::stdin().read_line(&mut input)?;
        if !input.trim().eq_ignore_ascii_case("y") {
            writeln!(prompt_output, "Operation cancelled.")?;
            return Ok(input_status);
        }
    }

    // Paths can change while the user is reviewing the preview.
    path_policy::validate_script(&commands)?;
    let mut apply_space = batch_resources::ApplySpace::default();
    for path in &files_to_apply {
        let mut verify = || -> Result<()> {
            path_policy::validate_operand(path)?
                .with_context(|| format!("Input file disappeared: {}", path.display()))?;
            prepared_rewrites
                .get(path)
                .context("Missing prepared file rewrite")?
                .verify_batch_target(path, &mut apply_space)
        };
        if let Err(error) = verify() {
            let error = error.context(format!(
                "Cannot verify prepared rewrite for {}",
                path.display()
            ));
            if interactive {
                return Err(error);
            }
            eprintln!("{error:#}");
            return report_empty_failure(expression, json);
        }
    }

    let backup_id = if no_backup {
        backup_manager::apply_prepared(&files_to_apply, &mut prepared_rewrites, None)?;
        None
    } else {
        let manager = backup_manager::BackupManager::configured(backup_dir)?;
        Some(manager.edit_with_backup(expression, &files_to_apply, &mut prepared_rewrites)?)
    };

    if !interactive {
        io::copy(&mut report, &mut io::stdout().lock())?;
    }

    if let Some(id) = backup_id
        && !json
    {
        println!("\nBackup ID: {}", id);
        println!("Rollback with: sedx rollback {}", id);
    }

    Ok(input_status)
}

fn report_processing_error(
    file_path: &std::path::Path,
    error: &anyhow::Error,
    expression: &str,
    json: bool,
) -> Result<ExitCode> {
    eprintln!("{}", format_processing_error(file_path, error));
    report_empty_failure(expression, json)
}

fn report_empty_failure(expression: &str, json: bool) -> Result<ExitCode> {
    if json {
        DiffFormatter::write_json(io::stdout().lock(), &mut [], expression)?;
    }
    Ok(ExitCode::FAILURE)
}

fn format_processing_error(file_path: &std::path::Path, error: &anyhow::Error) -> String {
    for cause in error.chain() {
        if let Some(io_error) = cause.downcast_ref::<io::Error>() {
            return error_helpers::file_error(file_path, "processing", io_error);
        }
    }

    format!("Error processing {}: {}", file_path.display(), error)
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

fn contains_explicit_print(commands: &[Command]) -> bool {
    commands.iter().any(|command| match command {
        Command::Print { .. } | Command::PrintFirstLine { .. } => true,
        Command::Substitution { flags, .. } => flags.print,
        Command::Group { commands, .. } => contains_explicit_print(commands),
        _ => false,
    })
}

fn contains_quit(commands: &[Command]) -> bool {
    commands.iter().any(|command| match command {
        Command::Quit { .. } | Command::QuitWithoutPrint { .. } => true,
        Command::Group { commands, .. } => contains_quit(commands),
        _ => false,
    })
}

fn commands_can_modify_files(commands: &[Command]) -> bool {
    for cmd in commands {
        match cmd {
            Command::Print { .. }
            | Command::Quit { .. }
            | Command::QuitWithoutPrint { .. }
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
            Command::Group {
                commands: inner, ..
            } => {
                if commands_can_modify_files(inner) {
                    return true;
                }
            }
            _ => return true,
        }
    }
    false
}

fn rollback(bm: &BackupManager, id: Option<String>) -> Result<()> {
    if let Some(id) = id {
        bm.restore_backup(&id)?;
    } else {
        bm.restore_latest()?;
    }
    println!("\n✅ Rollback complete");
    Ok(())
}

fn show_history(bm: &BackupManager) -> Result<()> {
    let backups = bm.list_backups()?;
    println!("{}", diff_formatter::DiffFormatter::format_history(backups));
    Ok(())
}

fn show_status(bm: &BackupManager) -> Result<()> {
    let (backups, count, bytes, policy) = bm.store_status()?;
    println!("Backup directory: {}", bm.backups_dir().display());
    println!("Total backups: {count}");
    println!("Snapshot size: {bytes} bytes");
    println!(
        "Limits: {} days, {} bytes, {} operations",
        policy.keep_days,
        policy.max_bytes(),
        policy.keep_operations
    );
    if let Some(last) = backups.last() {
        println!(
            "Last backup: {} ({})",
            last.id,
            last.timestamp.strftime("%Y-%m-%d %H:%M:%S%.f UTC")
        );
    }
    backup_schedule::run(bm.backups_dir(), cli::ScheduleAction::Status)?;
    Ok(())
}

fn backup_list(bm: &BackupManager, verbose: bool) -> Result<()> {
    let backups = bm.list_backups()?;
    for b in backups {
        if verbose {
            println!("{:?}", b);
        } else {
            println!("{}", b.id);
        }
    }
    Ok(())
}

fn backup_show(bm: &BackupManager, id: &str) -> Result<()> {
    let backups = bm.list_backups()?;
    let b = backups
        .iter()
        .find(|b| b.id.starts_with(id))
        .context("Backup not found")?;
    println!("{:?}", b);
    Ok(())
}

fn backup_restore(bm: &BackupManager, id: &str) -> Result<()> {
    bm.restore_backup(id)?;
    println!("Restore successful.");
    Ok(())
}

fn backup_remove(bm: &BackupManager, id: &str, force: bool) -> Result<()> {
    let backups = bm.list_backups()?;
    let b = backups
        .iter()
        .find(|b| b.id.starts_with(id))
        .context("Backup not found")?;
    if !force {
        print!("Remove backup {}? [y/N] ", b.id);
        io::stdout().flush()?;
        let mut confirm = String::new();
        io::stdin().read_line(&mut confirm)?;
        if !confirm.trim().eq_ignore_ascii_case("y") {
            return Ok(());
        }
    }
    bm.remove_backup_by_id(&b.id)?;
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
    println!("{}", logger::get_current_log_path().display());
    Ok(())
}

fn config_show() -> Result<()> {
    let path = config_file_path()?;
    let content = fs::read_to_string(path)?;
    println!("{}", content);
    Ok(())
}

fn config_edit() -> Result<()> {
    config::ensure_complete_config()?;
    let path = config_file_path()?;

    let editor = std::env::var("EDITOR").unwrap_or_else(|_| "nano".to_string());

    println!("Opening config file with {}...", editor);

    let status = ProcessCommand::new(&editor)
        .arg(&path)
        .status()
        .context(format!("Failed to open editor: {}", editor))?;

    if status.success() {
        // Validate after editing
        let config = load_config()?;
        config::validate_config(&config)?;
        println!("✅ Configuration validated successfully.");
    } else {
        anyhow::bail!("Editor exited with failure status");
    }

    Ok(())
}
