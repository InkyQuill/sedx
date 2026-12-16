use anyhow::Result;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::thread;

// Keep only one bounded window of unconsumed results. Jobs start in operand
// order within it, and failures prevent later windows from being dispatched.
pub(crate) fn prepare_in_order<'a, T: Send>(
    paths: &'a [PathBuf],
    sizes: &[u64],
    mut workers: usize,
    memory: u64,
    prepare: impl Fn(&Path, u64) -> Result<T> + Sync,
    mut consume: impl FnMut(usize, T) -> Result<()>,
) -> std::result::Result<(), (&'a PathBuf, anyhow::Error)> {
    let mut start = 0;
    while start < paths.len() {
        let mut end = start;
        let mut estimate = 0u64;
        for &size in sizes[start..].iter().take(workers) {
            // Processors and reports can expand the input. This estimates the
            // extra concurrency cost, while preserving the single-file path.
            estimate =
                estimate.saturating_add(size.saturating_mul(16).saturating_add(2 * 1024 * 1024));
            if end > start && estimate > memory {
                break;
            }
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
    use std::sync::{Mutex, mpsc};
    use std::time::Duration;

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
