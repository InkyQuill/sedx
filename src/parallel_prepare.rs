use crate::{command::Command, path_policy};
use anyhow::Result;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::thread;

pub(crate) struct ReplacementGrowth {
    multiplier: u64,
    extra: u64,
    copies: u64,
}

impl ReplacementGrowth {
    pub(crate) fn for_commands(commands: &[Command]) -> Self {
        let mut growth = Self {
            multiplier: 1,
            extra: 0,
            copies: 1,
        };
        for command in commands {
            let Command::Substitution {
                pattern,
                replacement,
                flags,
                ..
            } = command
            else {
                growth.multiplier = u64::MAX;
                break;
            };
            if replacement.contains(['&', '$', '\\']) {
                // Captures can copy arbitrary input, including outside a match
                // in lookarounds. Serialize it rather than estimate by length.
                growth.multiplier = u64::MAX;
                break;
            }
            let replacement = replacement.len() as u64;
            let plain_literal = !flags.case_insensitive
                && !pattern.is_empty()
                && pattern
                    .bytes()
                    .all(|byte| byte.is_ascii_alphanumeric() || byte == b'_');
            let (factor, extra) = if plain_literal {
                (replacement.div_ceil(pattern.len() as u64).max(1), 0)
            } else {
                // Allow a zero-width match at each byte boundary.
                (replacement.saturating_add(1), replacement)
            };
            growth.multiplier = growth.multiplier.saturating_mul(factor);
            growth.extra = growth.extra.saturating_mul(factor).saturating_add(extra);
            if flags.print {
                growth.copies += 1;
            }
        }
        growth
    }

    pub(crate) fn working_set(
        &self,
        path: &Path,
        binding: Option<path_policy::OperandBinding>,
        input: u64,
        budget: u64,
    ) -> u64 {
        // Allow for vectors and allocations of input records, edits, emitted
        // records, line changes, context and finished previews. Each explicit
        // print can retain another record per source line.
        const RECORD_BYTES: u64 = 1024;
        let payload = self.payload_memory(input);
        let per_line = RECORD_BYTES.saturating_mul(self.copies);
        let line_limit = budget.saturating_sub(payload) / per_line;
        if line_limit == 0 {
            return u64::MAX;
        }
        let lines = if input < line_limit {
            // At most one line per byte, plus a possible final record.
            input + 1
        } else {
            // Read only enough to decide whether this file must run alone.
            // Let the processor report any I/O failure in operand order.
            match count_lines(path, binding, input, line_limit) {
                Some(lines) => lines,
                None => return u64::MAX,
            }
        };
        payload.saturating_add(lines.saturating_mul(per_line))
    }

    fn payload_memory(&self, input: u64) -> u64 {
        if self.multiplier == u64::MAX {
            return u64::MAX;
        }
        // Include processor buffers and finished previews awaiting collection.
        // Size+1 also covers the final line without a delimiter.
        input
            .saturating_add(1)
            .saturating_mul(self.multiplier)
            .saturating_add(self.extra)
            .saturating_mul(16)
            .saturating_mul(self.copies)
            .saturating_add(2 * 1024 * 1024)
    }
}

fn count_lines(
    path: &Path,
    binding: Option<path_policy::OperandBinding>,
    size: u64,
    limit: u64,
) -> Option<u64> {
    let mut reader = path_policy::open_bound_input(path, binding)
        .ok()?
        .take(size.saturating_add(1));
    let mut buffer = [0; 32 * 1024];
    let mut lines = 1u64;
    let mut read = 0u64;
    loop {
        let bytes = reader.read(&mut buffer).ok()?;
        if bytes == 0 {
            return (read == size).then_some(lines);
        }
        lines = lines.saturating_add(
            buffer[..bytes]
                .iter()
                .filter(|&&byte| byte == b'\n')
                .count() as u64,
        );
        if lines > limit {
            return None;
        }
        read += bytes as u64;
    }
}

// Keep only one bounded window of unconsumed results. Jobs start in operand
// order within it, and failures prevent later windows from being dispatched.
pub(crate) fn prepare_in_order<'a, T: Send>(
    paths: &'a [PathBuf],
    sizes: &[u64],
    mut workers: usize,
    memory: u64,
    mut working_set: impl FnMut(usize) -> u64,
    prepare: impl Fn(&Path, u64) -> Result<T> + Sync,
    mut consume: impl FnMut(usize, T) -> Result<()>,
) -> std::result::Result<(), (&'a PathBuf, anyhow::Error)> {
    let mut start = 0;
    while start < paths.len() {
        let mut end = start;
        let mut estimate = 0u64;
        for index in start..paths.len().min(start.saturating_add(workers)) {
            let required = if workers == 1 { 0 } else { working_set(index) };
            if end > start && required > memory.saturating_sub(estimate) {
                break;
            }
            estimate = estimate.saturating_add(required);
            end += 1;
        }
        if end == start + 1 {
            let path = &paths[start];
            let preview = prepare(path, sizes[start]).map_err(|error| (path, error))?;
            consume(start, preview).map_err(|error| (path, error))?;
        } else {
            let failed_at = AtomicUsize::new(end);
            end = thread::scope(|scope| {
                let mut pending = Vec::with_capacity(end - start);
                for index in start..end {
                    if index >= failed_at.load(Ordering::Acquire) {
                        break;
                    }
                    let path = &paths[index];
                    let prepare = &prepare;
                    let failed_at = &failed_at;
                    let worker = thread::Builder::new().spawn_scoped(scope, move || {
                        if index >= failed_at.load(Ordering::Acquire) {
                            return None;
                        }
                        let result = prepare(path, sizes[index]);
                        if result.is_err() {
                            failed_at.fetch_min(index, Ordering::AcqRel);
                        }
                        Some(result)
                    });
                    match worker {
                        Ok(worker) => pending.push((index, path, worker)),
                        Err(_) => {
                            // Continue with the workers the OS could start.
                            // The unstarted operand remains in the next window.
                            workers = pending.len().max(1);
                            break;
                        }
                    }
                }
                let dispatched = pending.len();
                let mut outcome = Ok(());
                for (index, path, worker) in pending {
                    let result = worker
                        .join()
                        .map_err(|_| anyhow::anyhow!("File preparation worker panicked"));
                    if outcome.is_ok()
                        && let Err(error) = result.and_then(|preview| {
                            if let Some(preview) = preview {
                                consume(index, preview?)?;
                            }
                            Ok(())
                        })
                    {
                        failed_at.fetch_min(index, Ordering::AcqRel);
                        outcome = Err((path, error));
                    }
                }
                outcome.map(|()| start + dispatched)
            })?;
        }
        start = end;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{cli::RegexFlavor, parser::Parser};
    use std::sync::{Mutex, mpsc};
    use std::time::Duration;

    #[test]
    fn estimates_composed_replacements_and_serializes_captures() {
        let parser = Parser::new(RegexFlavor::BRE);
        let estimate = |script: &str| {
            ReplacementGrowth::for_commands(&parser.parse(script).unwrap()).payload_memory(8192)
        };
        assert!(estimate("s/old_name/new_name/g") < 3 * 1024 * 1024);
        assert!(estimate("s/x/xxxx/g;s/x/xxxxxxxx/g") > estimate("s/x/xxxx/g"));
        assert!(estimate("s/x/yyyy/p") > estimate("s/x/yyyy/"));
        assert!(estimate("s/^/yyyy/g") > estimate("s/x/yyyy/g"));
        assert!(estimate(&format!("s/x/{}/g", "y".repeat(1024))) > 16 * 1024 * 1024);
        assert_eq!(estimate("s/x/&&/g"), u64::MAX);
    }

    #[test]
    fn joins_in_flight_work_and_returns_first_operand_error() {
        let paths = ["first", "second", "third"].map(PathBuf::from);
        let (second_finishing, second_finished) = mpsc::channel();
        let second_finished = Mutex::new(second_finished);
        let result = prepare_in_order(
            &paths,
            &[0; 3],
            2,
            u64::MAX,
            |_| 1,
            |path, _| -> Result<()> {
                match path.to_str().unwrap() {
                    "first" => {
                        second_finished
                            .lock()
                            .unwrap()
                            .recv_timeout(Duration::from_secs(5))?;
                        anyhow::bail!("first failure");
                    }
                    "second" => {
                        second_finishing.send(())?;
                        anyhow::bail!("second failure");
                    }
                    "third" => panic!("a new window started after an error"),
                    _ => unreachable!(),
                }
            },
            |_, ()| panic!("an error cannot be consumed"),
        );
        let (path, error) = result.unwrap_err();
        assert_eq!(path, &paths[0]);
        assert_eq!(error.to_string(), "first failure");
    }

    #[test]
    fn large_estimates_use_the_calling_thread() {
        let paths = ["first", "second"].map(PathBuf::from);
        let coordinator = thread::current().id();
        prepare_in_order(
            &paths,
            &[1024 * 1024; 2],
            8,
            10 * 1024 * 1024,
            |index| [1024 * 1024; 2][index] * 16,
            |_, _| {
                assert_eq!(thread::current().id(), coordinator);
                Ok(())
            },
            |_, ()| Ok(()),
        )
        .unwrap();
    }

    #[test]
    fn consumes_results_in_operand_order() {
        let paths = ["first", "second", "third"].map(PathBuf::from);
        let mut order = Vec::new();
        prepare_in_order(
            &paths,
            &[0; 3],
            2,
            u64::MAX,
            |_| 1,
            |path, _| Ok(path.to_path_buf()),
            |index, path| {
                assert_eq!(paths[index], path);
                order.push(path);
                Ok(())
            },
        )
        .unwrap();
        assert_eq!(order, paths);
    }
}
