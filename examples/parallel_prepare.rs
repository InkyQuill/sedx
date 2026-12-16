//! Research driver. Uses generated, independent files and fixed substitution scripts.
use anyhow::{Context, Result, ensure};
use sedx::diff_formatter::DiffFormatter;
use sedx::file_processor::streaming::PreparedRewrite;
use sedx::{BackupManager, FileDiff, Parser, RegexFlavor, StreamProcessor};
use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::thread;
use std::time::Instant;

type Prepared = (FileDiff, Option<PreparedRewrite>);

fn main() -> Result<()> {
    let mut args = std::env::args().skip(1);
    let jobs: usize = args.next().context("missing worker count")?.parse()?;
    let mode = args.next().context("missing mode")?;
    let profile = args.next().context("missing substitution profile")?;
    let backup_dir = args.next().context("missing backup directory")?;
    let paths: Vec<_> = args.map(PathBuf::from).collect();
    ensure!(jobs > 0 && !paths.is_empty(), "provide workers and inputs");
    let dry_run = mode == "preview";
    ensure!(
        matches!(mode.as_str(), "preview" | "apply" | "backup"),
        "unknown mode"
    );
    let expression = match profile.as_str() {
        "literal" => "s/old_name/new_name/g",
        "regex" => "s/old_[a-z][a-z]*[0-9][0-9]*/new_name/g",
        _ => anyhow::bail!("unknown substitution profile"),
    };
    let flavor = RegexFlavor::BRE;
    let commands = Parser::new(flavor).parse(expression)?;

    let prepare = |path: &Path| -> Result<Prepared> {
        let mut processor = StreamProcessor::with_regex_flavor(commands.clone(), flavor)
            .with_context_size(0)
            .with_print_line_to_stdout(false)
            .with_dry_run(true);
        if dry_run {
            return Ok((processor.preview_file_rewrite(path)?.0, None));
        }
        let mut changes = Vec::new();
        let (mut diff, rewrite) = processor.prepare_file_rewrite(path, |change| {
            changes.push(change);
            Ok(())
        })?;
        diff.changes.extend(changes);
        Ok((diff, rewrite))
    };

    let start = Instant::now();
    let results: Vec<_> = if jobs == 1 {
        paths.iter().map(|path| prepare(path)).collect()
    } else {
        let next = AtomicUsize::new(0);
        let mut entries = thread::scope(|scope| {
            let workers: Vec<_> = (0..jobs.min(paths.len()))
                .map(|_| {
                    scope.spawn(|| {
                        let mut results = Vec::new();
                        loop {
                            let index = next.fetch_add(1, Ordering::Relaxed);
                            let Some(path) = paths.get(index) else { break };
                            results.push((index, prepare(path)));
                        }
                        results
                    })
                })
                .collect();
            workers
                .into_iter()
                .flat_map(|worker| worker.join().expect("benchmark worker panicked"))
                .collect::<Vec<_>>()
        });
        entries.sort_unstable_by_key(|(index, _)| *index);
        entries.into_iter().map(|(_, result)| result).collect()
    };
    let prepare_time = start.elapsed();

    let mut diffs = Vec::with_capacity(paths.len());
    let mut rewrites = Vec::new();
    for (path, result) in paths.into_iter().zip(results) {
        let (diff, rewrite) = result.with_context(|| format!("preparing {}", path.display()))?;
        diffs.push((diff, None));
        if let Some(rewrite) = rewrite {
            rewrites.push((path, rewrite));
        }
    }

    let start = Instant::now();
    for (path, rewrite) in &mut rewrites {
        rewrite.verify(path)?;
    }
    let verify_time = start.elapsed();

    let start = Instant::now();
    if mode == "backup" && !rewrites.is_empty() {
        let changed: Vec<_> = rewrites.iter().map(|(path, _)| path.clone()).collect();
        BackupManager::with_directory(backup_dir)?.create_backup(expression, &changed)?;
    }
    let backup_time = start.elapsed();

    let start = Instant::now();
    for (path, rewrite) in rewrites {
        rewrite.apply(&path)?;
    }
    let apply_time = start.elapsed();

    let start = Instant::now();
    DiffFormatter::write_json(io::stdout().lock(), &mut diffs, expression)?;
    eprintln!(
        "phases_ms {:.3} {:.3} {:.3} {:.3} {:.3}",
        prepare_time.as_secs_f64() * 1000.0,
        verify_time.as_secs_f64() * 1000.0,
        backup_time.as_secs_f64() * 1000.0,
        apply_time.as_secs_f64() * 1000.0,
        start.elapsed().as_secs_f64() * 1000.0,
    );
    Ok(())
}
