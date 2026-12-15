mod backup_manager;
mod bre_converter;
mod cli;
mod command;
mod config;
mod diff_formatter;
mod disk_space;
mod ere_converter;
mod error_helpers;
mod file_processor;
mod logger;
mod parser;
mod path_policy;
mod regex_error;

use anyhow::{Context, Result};
use cli::{Args, RegexFlavor, parse_args};
use command::Command;
use config::{config_file_path, load_config};
use diff_formatter::{DiffFormatter, JsonChanges};
use file_processor::ChangeType;
use logger::init_debug_logging;
use parser::Parser;
use std::collections::{HashMap, HashSet};
use std::fs;
use std::io::{self, Read, Write};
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
            json,
        } => {
            if files.is_empty() {
                execute_stdin(&expression, regex_flavor, quiet, dry_run)?;
            } else {
                return execute_command(
                    &expression,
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
        Args::Rollback { id } => {
            rollback(id)?;
        }
        Args::History => {
            show_history()?;
        }
        Args::Status => {
            show_status()?;
        }
        Args::BackupList { verbose } => {
            backup_list(verbose)?;
        }
        Args::BackupShow { id } => {
            backup_show(&id)?;
        }
        Args::BackupRestore { id } => {
            backup_restore(&id)?;
        }
        Args::BackupRemove { id, force } => {
            backup_remove(&id, force)?;
        }
        Args::BackupPrune {
            keep,
            keep_days,
            force,
        } => {
            backup_prune(keep, keep_days, force)?;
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
    regex_flavor: RegexFlavor,
    quiet: bool,
    dry_run: bool,
) -> Result<()> {
    if let Ok(config) = load_config() {
        emit_compatibility_warnings(expression, regex_flavor, &config);
    }

    let parser = Parser::new(regex_flavor);
    let commands = parser
        .parse(expression)
        .context("Failed to parse expression")?;

    path_policy::validate_script(&commands)?;
    let mut input = String::new();
    io::stdin().read_to_string(&mut input)?;
    let lines: Vec<String> = input.lines().map(|s| s.to_string()).collect();

    let mut processor = file_processor::FileProcessor::with_regex_flavor(commands, regex_flavor);
    processor.set_no_default_output(quiet);
    processor.set_dry_run(dry_run);

    let result_lines = processor.apply_cycle_based(lines)?;
    for line in result_lines {
        println!("{}", line);
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn execute_command(
    expression: &str,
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
    let parser = Parser::new(regex_flavor);
    emit_compatibility_warnings(expression, regex_flavor, &config);
    let commands = parser
        .parse(expression)
        .context("Failed to parse expression")?;

    path_policy::validate_script(&commands)?;
    let can_modify_files = commands_can_modify_files(&commands);
    let quiet_print = quiet && contains_explicit_print(&commands, false);
    let quiet_cycle = quiet && contains_cycle_exit(&commands);
    let quiet_rewrite = quiet_print || quiet_cycle && can_modify_files;
    let quiet_read_preview = json
        && quiet
        && !quiet_rewrite
        && (contains_streaming_quit(&commands)
            || file_processor::common::contains_input_read(&commands));
    let show_selection_diff =
        quiet_print && (dry_run || interactive) && !contains_explicit_print(&commands, true);
    let supports_streaming = can_use_streaming(&commands);

    let mut file_paths = Vec::new();
    for f in files {
        let path = PathBuf::from(f);
        path_policy::validate_operand(&path)?;
        if let Ok(p) = fs::canonicalize(&path) {
            file_paths.push(p);
        } else {
            file_paths.push(path);
        }
    }

    let mut diffs = Vec::new();
    let mut streaming_files = HashSet::new();
    let mut streaming_rewrites = HashSet::new();
    let mut prepared_rewrites = HashMap::new();

    let max_mem_bytes = config.processing.max_memory_mb.unwrap_or(100) as u64 * 1024 * 1024;
    let config_streaming = config.processing.streaming.unwrap_or(false);

    for file_path in &file_paths {
        let metadata = match fs::metadata(file_path) {
            Ok(metadata) => metadata,
            Err(err) => {
                eprintln!(
                    "{}",
                    error_helpers::file_error(file_path, "resolving", &err)
                );
                continue;
            }
        };
        let use_streaming = supports_streaming
            && !no_streaming
            && (streaming || config_streaming || metadata.len() >= max_mem_bytes);

        let diff = if use_streaming {
            if !streaming_files.insert(file_path) && quiet_rewrite {
                continue;
            }
            let mut sp =
                file_processor::StreamProcessor::with_regex_flavor(commands.clone(), regex_flavor)
                    .with_context_size(context)
                    .with_no_default_output(quiet)
                    .with_print_line_to_stdout(!json && (!can_modify_files || show_selection_diff))
                    .with_dry_run(true);
            if quiet_rewrite || quiet_read_preview {
                let preview = if quiet_rewrite && interactive && !dry_run {
                    (|| {
                        let mut json_changes = json.then(JsonChanges::new).transpose()?;
                        let mut text_changes = Vec::new();
                        let (mut diff, prepared) =
                            sp.prepare_file_rewrite(file_path, |change| {
                                if let Some(changes) = &mut json_changes {
                                    changes.push(&change)?;
                                } else {
                                    text_changes.push(change);
                                }
                                Ok(())
                            })?;
                        if let Some(changes) = &mut json_changes {
                            changes.finish()?;
                        }
                        diff.changes = text_changes;
                        let changed = prepared.is_some();
                        if let Some(prepared) = prepared {
                            prepared_rewrites.insert(file_path, prepared);
                        }
                        Ok((diff, changed, json_changes))
                    })()
                } else if json {
                    let mut changes =
                        JsonChanges::new().context("Failed to buffer JSON changes")?;
                    sp.visit_file_rewrite(file_path, |change| Ok(changes.push(&change)?))
                        .and_then(|(diff, changed)| {
                            changes.finish()?;
                            Ok((diff, changed, Some(changes)))
                        })
                } else {
                    sp.preview_file_rewrite(file_path)
                        .map(|(diff, changed)| (diff, changed, None))
                };
                preview.map(|(diff, changed, changes)| {
                    if changed && quiet_rewrite {
                        streaming_rewrites.insert(file_path);
                    }
                    (diff, changes)
                })
            } else {
                sp.process_streaming_forced(file_path)
                    .map(|diff| (diff, None))
            }
        } else {
            let mut fp =
                file_processor::FileProcessor::with_regex_flavor(commands.clone(), regex_flavor);
            fp.set_no_default_output(quiet);
            fp.set_dry_run(dry_run);
            fp.process_file_with_context(file_path)
                .map(|diff| (diff, None))
        };

        match diff {
            Ok(diff) => diffs.push(diff),
            Err(error) => {
                eprintln!("{}", format_processing_error(file_path, &error));
                if json {
                    DiffFormatter::write_json(io::stdout().lock(), &mut [], expression)?;
                }
                return Ok(ExitCode::FAILURE);
            }
        }
    }

    let has_changes = !quiet_read_preview
        && (!streaming_rewrites.is_empty()
            || diffs.iter().any(|(diff, _)| {
                !(quiet_rewrite && diff.is_streaming)
                    && diff
                        .changes
                        .iter()
                        .any(|line| line.change_type != ChangeType::Unchanged)
            }));

    if dry_run || !has_changes || interactive {
        if json {
            DiffFormatter::write_json(io::stdout().lock(), &mut diffs, expression)?;
        } else {
            if dry_run || interactive {
                println!(
                    "{}",
                    diff_formatter::DiffFormatter::format_dry_run_header(expression)
                );
            }
            for (diff, _) in &diffs {
                let formatted = if show_selection_diff && diff.is_streaming {
                    diff_formatter::DiffFormatter::format_file_changes(diff, context)
                } else {
                    diff_formatter::DiffFormatter::format_diff_with_context(
                        diff, context, expression,
                    )
                };
                print!("{formatted}");
            }
        }
    }

    if dry_run || !has_changes {
        if !has_changes && !dry_run && !json {
            println!("\nNo changes to apply.");
        }
        return Ok(ExitCode::SUCCESS);
    }

    let files_to_apply: Vec<_> = file_paths
        .iter()
        .filter(|path| {
            if quiet_rewrite && streaming_files.contains(path) {
                streaming_rewrites.remove(path)
            } else {
                can_modify_files || quiet_cycle && quiet_print
            }
        })
        .cloned()
        .collect();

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
            if quiet_rewrite {
                files_to_apply.len()
            } else {
                file_paths.len()
            }
        )?;
        prompt_output.flush()?;
        let mut input = String::new();
        io::stdin().read_line(&mut input)?;
        if !input.trim().eq_ignore_ascii_case("y") {
            writeln!(prompt_output, "Operation cancelled.")?;
            return Ok(ExitCode::SUCCESS);
        }
    }

    // Paths can change while the user is reviewing the preview. Check every
    // selected input before backing up or committing even the first rewrite.
    path_policy::validate_script(&commands)?;
    for path in &files_to_apply {
        path_policy::validate_operand(path)?
            .with_context(|| format!("Input file disappeared: {}", path.display()))?;
        if let Some(prepared) = prepared_rewrites.get_mut(path) {
            prepared.verify(path)?;
        }
    }

    let backup_id = if no_backup || files_to_apply.is_empty() {
        None
    } else {
        let mut bm = if let Some(dir) = backup_dir {
            backup_manager::BackupManager::with_directory(dir)?
        } else {
            backup_manager::BackupManager::new()?
        };
        Some(bm.create_backup(expression, &files_to_apply)?)
    };

    for file_path in &files_to_apply {
        if let Some(prepared) = prepared_rewrites.remove(file_path) {
            prepared.apply(file_path)?;
        } else if streaming_files.contains(file_path) {
            let sp =
                file_processor::StreamProcessor::with_regex_flavor(commands.clone(), regex_flavor)
                    .with_context_size(context)
                    .with_no_default_output(quiet)
                    .with_print_line_to_stdout(false)
                    .with_dry_run(false);
            sp.without_changes().process_streaming_forced(file_path)?;
        } else {
            let mut fp =
                file_processor::FileProcessor::with_regex_flavor(commands.clone(), regex_flavor);
            fp.set_no_default_output(quiet);
            fp.apply_to_file(file_path)?;
        }
    }

    if !interactive {
        if json {
            DiffFormatter::write_json(io::stdout().lock(), &mut diffs, expression)?;
        } else {
            for (diff, _) in &diffs {
                print!(
                    "{}",
                    diff_formatter::DiffFormatter::format_diff_with_context(
                        diff, context, expression
                    )
                );
            }
        }
    }

    if let Some(id) = backup_id
        && !json
    {
        println!("\nBackup ID: {}", id);
        println!("Rollback with: sedx rollback {}", id);
    }

    Ok(ExitCode::SUCCESS)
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
            | Command::Delete { .. }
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
            | Command::PrintLineNumber { .. }
            | Command::PrintFilename { .. }
            | Command::ClearPatternSpace { .. } => {}
            Command::Insert { .. } | Command::Append { .. } => {}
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

fn contains_explicit_print(commands: &[Command], substitutions_only: bool) -> bool {
    commands.iter().any(|command| match command {
        Command::Print { .. } | Command::PrintFirstLine { .. } => !substitutions_only,
        Command::Substitution { flags, .. } => flags.print,
        Command::Group { commands, .. } => contains_explicit_print(commands, substitutions_only),
        _ => false,
    })
}

fn contains_cycle_exit(commands: &[Command]) -> bool {
    commands.iter().any(|command| match command {
        Command::Delete { .. }
        | Command::Change { .. }
        | Command::Quit { .. }
        | Command::Next { .. }
        | Command::NextAppend { .. } => true,
        Command::Group { commands, .. } => contains_cycle_exit(commands),
        _ => false,
    })
}

fn contains_streaming_quit(commands: &[Command]) -> bool {
    commands.iter().any(|command| match command {
        Command::Quit { .. } => true,
        Command::Group { commands, .. } => contains_streaming_quit(commands),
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

fn rollback(id: Option<String>) -> Result<()> {
    let bm = backup_manager::BackupManager::new()?;
    let id = match id {
        Some(id) => id,
        None => bm.get_last_backup_id()?.context("No backups found")?,
    };
    bm.restore_backup(&id)?;
    println!("\n✅ Rollback complete");
    Ok(())
}

fn show_history() -> Result<()> {
    let bm = backup_manager::BackupManager::new()?;
    let backups = bm.list_backups()?;
    println!("{}", diff_formatter::DiffFormatter::format_history(backups));
    Ok(())
}

fn show_status() -> Result<()> {
    let bm = backup_manager::BackupManager::new()?;
    let backups = bm.list_backups()?;
    println!("Total backups: {}", backups.len());
    if let Some(last) = backups.last() {
        println!(
            "Last backup: {} ({})",
            last.id,
            last.timestamp.strftime("%Y-%m-%d %H:%M:%S%.f UTC")
        );
    }
    Ok(())
}

fn backup_list(verbose: bool) -> Result<()> {
    let bm = backup_manager::BackupManager::new()?;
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

fn backup_show(id: &str) -> Result<()> {
    let bm = backup_manager::BackupManager::new()?;
    let backups = bm.list_backups()?;
    let b = backups
        .iter()
        .find(|b| b.id.starts_with(id))
        .context("Backup not found")?;
    println!("{:?}", b);
    Ok(())
}

fn backup_restore(id: &str) -> Result<()> {
    let bm = backup_manager::BackupManager::new()?;
    bm.restore_backup(id)?;
    println!("Restore successful.");
    Ok(())
}

fn backup_remove(id: &str, force: bool) -> Result<()> {
    let bm = backup_manager::BackupManager::new()?;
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

fn backup_prune(keep: Option<usize>, keep_days: Option<usize>, _force: bool) -> Result<()> {
    let bm = backup_manager::BackupManager::new()?;
    let count = if let Some(days) = keep_days {
        let days = i64::try_from(days).context("Backup retention in days is out of range")?;
        bm.prune_backups_older_than(days)?
    } else {
        bm.prune_backups(keep.unwrap_or(10))?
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
