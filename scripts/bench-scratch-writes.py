#!/usr/bin/env python3
"""Compare Linux scratch writes at a Git baseline and in the current worktree.

Use the task's base commit. The benchmark substitutes only batch_resources.rs
in a snapshot of HEAD. Contention counters come from instrumented runs, while
separate runs omit try_lock and timing of individual waits.
"""

import argparse
import io
import os
from pathlib import Path
import signal
import subprocess
import tarfile
import tempfile

PROBE = r"""
mod scratch_write_measurement {
    use super::*;
    use std::{cell::Cell, time::Instant};
    #[cfg(test)]
    use std::sync::Barrier;

    thread_local! {
        static COUNTS: Cell<Option<[u64; 7]>> = const { Cell::new(None) };
    }

    pub(super) fn count(index: usize, amount: u64) {
        COUNTS.with(|counts| {
            if let Some(mut sample) = counts.get() {
                sample[index] += amount;
                counts.set(Some(sample));
            }
        });
    }

    pub(super) fn lock(volumes: &Volumes) -> std::sync::MutexGuard<'_, HashMap<PathBuf, Volume>> {
        if COUNTS.with(|counts| counts.get().is_none()) {
            return volumes.lock().unwrap();
        }
        count(4, 1);
        match volumes.try_lock() {
            Ok(guard) => guard,
            Err(std::sync::TryLockError::WouldBlock) => {
                count(5, 1);
                let start = Instant::now();
                let guard = volumes.lock().unwrap();
                count(6, start.elapsed().as_nanos() as u64);
                guard
            }
            Err(error) => panic!("{error}"),
        }
    }

    #[test]
    fn measure() -> Result<()> {
        let root = tempfile::tempdir()?;
        let second = std::env::var_os("SEDX_BENCH_SECOND_VOLUME").map(PathBuf::from);
        let budget = ScratchBudget::default();
        let probe = ScratchSpool::spool(root.path(), &budget, None)?;
        let block = probe.block as usize;
        drop(probe);
        if let Some(second) = &second {
            assert_ne!(volume_key(root.path())?, volume_key(second)?);
        }
        println!("block={block}");
        for workers in [1, 4] {
            for separate_volumes in [false, true] {
                if separate_volumes && (workers == 1 || second.is_none()) {
                    continue;
                }
                for overwrite in [false, true] {
                    for size in [1, 64, 512, block - 1, block, block + 1, 65536, 1048576] {
                        let (bytes_per_worker, repeats) = if size >= 65536 {
                            (32 * 1024 * 1024, 7)
                        } else {
                            (4 * 1024 * 1024, 3)
                        };
                        let writes_per_worker = (bytes_per_worker / size).clamp(4, 262144);
                        for instrumented in [false, true] {
                            for _ in 0..repeats {
                                let barrier = Barrier::new(workers);
                                let (elapsed, counters) = std::thread::scope(|scope| {
                                    let mut threads = Vec::new();
                                    for worker in 0..workers {
                                        let parent = if separate_volumes && worker % 2 == 1 {
                                            second.as_deref().unwrap()
                                        } else {
                                            root.path()
                                        };
                                        let mut file = ScratchSpool::spool(parent, &budget, None).unwrap();
                                        let bytes = vec![42; size];
                                        let writes = writes_per_worker;
                                        if overwrite {
                                            file.write_all(&vec![42; writes * size]).unwrap();
                                            file.rewind().unwrap();
                                        }
                                        let barrier = &barrier;
                                        threads.push(scope.spawn(move || {
                                            barrier.wait();
                                            COUNTS.with(|counts| counts.set(instrumented.then_some([0; 7])));
                                            let start = Instant::now();
                                            for _ in 0..writes {
                                                assert_eq!(file.write(&bytes).unwrap(), size);
                                            }
                                            let elapsed = start.elapsed();
                                            let counters = COUNTS.with(|counts| counts.replace(None));
                                            (elapsed, counters.unwrap_or_default())
                                        }));
                                    }
                                    let mut elapsed = std::time::Duration::ZERO;
                                    let mut counters = [0; 7];
                                    for thread in threads {
                                        let (duration, sample) = thread.join().unwrap();
                                        elapsed = elapsed.max(duration);
                                        for (total, count) in counters.iter_mut().zip(sample) {
                                            *total += count;
                                        }
                                    }
                                    (elapsed, counters)
                                });
                                let writes = writes_per_worker * workers;
                                let mib = (writes * size) as f64 / (1024.0 * 1024.0);
                                println!("{workers},{separate_volumes},{overwrite},{size},{writes},{instrumented},{:.3},{:.2},{counters:?}",
                                    elapsed.as_secs_f64() * 1000.0, mib / elapsed.as_secs_f64());
                            }
                        }
                    }
                }
            }
        }
        Ok(())
    }
}
"""


def instrument(source):
    for method, call, zero in [("grow", 1, 3), ("release", 2, 3)]:
        start = source.index("\n", source.index(f"    fn {method}(&mut self, amount: u64)")) + 1
        lock = 'self.volumes.lock().expect("scratch budget lock")'
        end = source.index(lock, start)
        source = (
            source[:start]
            + f"        scratch_write_measurement::count({call}, 1);\n"
            + f"        scratch_write_measurement::count({zero}, u64::from(amount == 0));\n"
            + source[start:end]
            + "scratch_write_measurement::lock(&self.volumes)"
            + source[end + len(lock):]
        )
    for statement in [
        "let position = self.file.stream_position()?;",
        "let result = self.file.stream_position();",
    ]:
        if statement in source:
            source = source.replace(
                statement, f"scratch_write_measurement::count(0, 1);\n        {statement}", 1
            )
            return source + PROBE
    raise ValueError("could not locate the position query")


def run(command, *, cwd, env):
    # Stop Cargo and its children before the temporary source tree is removed.
    with subprocess.Popen(command, cwd=cwd, env=env, start_new_session=True) as process:
        try:
            status = process.wait()
        except KeyboardInterrupt:
            try:
                os.killpg(process.pid, signal.SIGTERM)
                process.wait(timeout=5)
            except (ProcessLookupError, subprocess.TimeoutExpired):
                pass
            finally:
                try:
                    os.killpg(process.pid, signal.SIGKILL)
                except ProcessLookupError:
                    pass
                process.wait()
            raise
        if status:
            raise subprocess.CalledProcessError(status, command)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("baseline", help="compatible Git revision for src/batch_resources.rs")
    parser.add_argument("--second-volume", type=Path)
    parser.add_argument("--cli", action="store_true", help="also benchmark release CLI previews")
    args = parser.parse_args()
    root = Path(__file__).resolve().parents[1]
    module = Path("src/batch_resources.rs")
    baseline = subprocess.check_output(
        ["git", "show", f"{args.baseline}:{module}"], cwd=root, text=True
    )
    current = (root / module).read_text()
    zero_only = baseline
    for method, result in [("grow", "Ok(())"), ("release", "")]:
        start = zero_only.index("\n", zero_only.index(f"    fn {method}(&mut self, amount: u64)"))
        zero_only = zero_only[:start] + f"\n        if amount == 0 {{ return {result}; }}" + zero_only[start:]
    scratch = Path.home() / ".cache/kandev-scratch"
    scratch.mkdir(parents=True, exist_ok=True)
    with tempfile.TemporaryDirectory(prefix="scratch-writes-", dir=scratch) as name:
        work = Path(name)
        archive = subprocess.check_output(["git", "archive", "HEAD"], cwd=root)
        with tarfile.open(fileobj=io.BytesIO(archive)) as files:
            files.extractall(work, filter="data")
        env = dict(os.environ, TMPDIR=name, CARGO_TARGET_DIR=str(work / "target"))
        if args.second_volume:
            env["SEDX_BENCH_SECOND_VOLUME"] = str(args.second_volume.resolve())
        print("workers,separate_volumes,overwrite,bytes_per_write,writes,instrumented,"
              "ms,MiB/s,[position queries,grows,releases,zero deltas,locks,waits,wait ns]",
              flush=True)
        for label, source in [("baseline", baseline), ("zero-only", zero_only), ("current", current)]:
            print(label, flush=True)
            (work / module).write_text(instrument(source))
            run(
                ["cargo", "test", "--release", "--locked", "--bin", "sedx", "-j", "2",
                 "scratch_write_measurement::measure", "--", "--nocapture"],
                cwd=work, env=env,
            )
            if args.cli and label != "zero-only":
                (work / module).write_text(source)
                run(
                    ["cargo", "build", "--release", "--locked", "--bin", "sedx", "-j", "2"],
                    cwd=work, env=env,
                )
                print(f"{label} CLI", flush=True)
                run(
                    ["python3", str(work / "scripts/bench-parallel-prepare.py"),
                     "--target", str(work / "target/release"), "--scratch", name,
                     "--sets", "small", "medium", "--modes", "preview", "--jobs", "1", "4",
                     "--processors", "streaming", "memory"],
                    cwd=work, env=env,
                )


if __name__ == "__main__":
    signal.signal(signal.SIGTERM, lambda *_: signal.raise_signal(signal.SIGINT))
    main()
