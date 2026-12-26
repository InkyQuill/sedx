#!/usr/bin/env python3
"""Compare sequential and parallel preparation in the release CLI."""
import argparse
import hashlib
import itertools
import json
import os
from pathlib import Path
import shutil
import stat
import subprocess
import tempfile
import threading
import time

KIB = 1024
MIB = KIB * KIB
SIZES = {
    "single": [MIB],
    "tiny": [512] * 256,
    "small": [4 * KIB] * 1000,
    "medium": [MIB] * 100,
    "large": [128 * MIB] * 8,
    "mixed": [4 * KIB, 128 * KIB, MIB, 8 * MIB] * 8,
}
SCRIPTS = {
    "literal": "s/old_name/new_name/g",
    "regex": "s/old_[a-z][a-z]*[0-9][0-9]*/new_name/g",
}
OCCURRENCE = {"none": 0, "rare": 128, "dense": 2}


def fixtures(directory, sizes, density, profile):
    directory.mkdir()
    def line(identifier):
        return b"let " + identifier.ljust(13) + b" = 42;" + b" " * 488 + b"\n"

    token = b"old_name" if profile == "literal" else b"old_name12345"
    interval = OCCURRENCE[density]
    unchanged = line(b"keep_this")
    changed = line(token)
    block = (
        (changed + unchanged * (interval - 1)) * (128 // interval)
        if interval else unchanged * 128
    )
    paths = []
    for index, size in enumerate(sizes):
        path = directory / f"source-{index:04d}.rs"
        with path.open("wb") as stream:
            if size == len(unchanged):
                stream.write(changed if interval and index % interval == 0 else unchanged)
            else:
                for _ in range(size // len(block)):
                    stream.write(block)
                stream.write(block[:size % len(block)])
        paths.append(path)
    return paths


def sample_resources(pid, root, inputs):
    descriptors = list(Path(f"/proc/{pid}/fd").iterdir())
    threads = len(list(Path(f"/proc/{pid}/task").iterdir()))
    scratch = {}

    def record(path):
        info = path.stat()
        if stat.S_ISREG(info.st_mode):
            scratch[info.st_dev, info.st_ino] = info.st_blocks * 512

    excluded = {*inputs, root / "out.json", root / "err"}
    for path in itertools.chain(root.rglob("*"), descriptors):
        try:
            if path in excluded:
                continue
            if path.parent == Path(f"/proc/{pid}/fd"):
                target = os.readlink(path).removesuffix(" (deleted)")
                if Path(target) in excluded or not target.startswith(str(root) + "/"):
                    continue
            record(path)
        except FileNotFoundError:
            continue
    return len(descriptors), sum(scratch.values()), threads


def measure(command, env, root, files):
    with (root / "out.json").open("wb") as stdout, (root / "err").open("wb") as stderr:
        start = time.perf_counter()
        proc = subprocess.Popen(command, env=env, stdout=stdout, stderr=stderr)
        done = threading.Event()
        outcome = []

        def collect():
            _, status, usage = os.wait4(proc.pid, 0)
            outcome.extend((os.waitstatus_to_exitcode(status), usage, time.perf_counter()))
            done.set()

        waiter = threading.Thread(target=collect)
        waiter.start()
        peak_fds = peak_scratch = peak_threads = 0
        while not done.is_set():
            try:
                fds, scratch, threads = sample_resources(proc.pid, root, files)
                peak_fds = max(peak_fds, fds)
                peak_scratch = max(peak_scratch, scratch)
                peak_threads = max(peak_threads, threads)
            except FileNotFoundError:
                pass
            done.wait(0.05)
        waiter.join()
        proc.returncode, usage, end = outcome
    errors = (root / "err").read_text()
    if proc.returncode:
        raise RuntimeError(f"{command[:8]} exited {proc.returncode}\n{errors}")
    with (root / "out.json").open("rb") as output:
        digest = hashlib.file_digest(output, "sha256").hexdigest()
    return {
        "elapsed_s": end - start,
        "cpu_s": usage.ru_utime + usage.ru_stime,
        "max_rss_kib": usage.ru_maxrss,
        "sampled_fds": peak_fds,
        "sampled_scratch_bytes": peak_scratch,
        "sampled_threads": peak_threads,
        "json_sha256": digest,
    }


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--target", type=Path, default=Path("target/release"))
    parser.add_argument("--baseline", type=Path, help="directory with the baseline sedx binary")
    parser.add_argument("--commands", type=int, default=1,
                        help="total script commands, padding with non-matching substitutions")
    parser.add_argument("--allocations", action="store_true",
                        help="count successful allocator calls and requested bytes in separate Linux/glibc trials")
    parser.add_argument("--scratch", type=Path, default=Path.cwd())
    parser.add_argument("--sets", nargs="+", choices=[*SIZES, "tree"], default=["medium"])
    parser.add_argument("--density", nargs="+", choices=OCCURRENCE, default=["dense"])
    parser.add_argument("--profile", nargs="+", choices=SCRIPTS, default=["literal"])
    modes = ["preview", "apply", "backup"]
    parser.add_argument("--modes", nargs="+", choices=modes, default=modes)
    parser.add_argument("--jobs", nargs="+", type=int, default=[1, 2, 4, 8])
    parser.add_argument("--repeats", type=int, default=3)
    processors = {"streaming": ["--streaming"], "memory": ["--no-streaming"], "auto": []}
    parser.add_argument("--processors", nargs="+", choices=processors, default=["streaming"])
    parser.add_argument("--tree", type=Path, default=Path("src"),
                        help="copy Rust sources from this directory for the tree dataset")
    args = parser.parse_args()
    if args.repeats < 1 or any(jobs < 1 for jobs in args.jobs):
        parser.error("repeats and jobs must be positive")

    if args.commands < 1:
        parser.error("commands must be positive")

    targets = [("candidate", args.target.resolve())]
    if args.baseline:
        targets.insert(0, ("baseline", args.baseline.resolve()))
    variants = [0, *args.jobs]
    with tempfile.TemporaryDirectory(prefix="sedx-bench-", dir=args.scratch.resolve()) as directory:
        root = Path(directory)
        env = dict(os.environ, LC_ALL="C", SEDX_HOME=str(root / "home"), TMPDIR=str(root))
        if args.allocations:
            probe = root / "allocations.so"
            source = Path(__file__).with_name("bench-allocations.c")
            subprocess.run(["cc", "-shared", "-fPIC", "-O2", "-o", probe, source], check=True)
        matrix = itertools.product(args.sets, args.density, args.profile, args.modes, args.processors)
        for dataset, density, profile, mode, processor in matrix:
            if dataset == "tree" and (density, profile) != ("dense", "literal"):
                continue
            expected = None
            for repeat in range(args.repeats):
                order = variants[repeat % len(variants):] + variants[:repeat % len(variants)]
                binaries = targets if repeat % 2 == 0 else targets[::-1]
                for jobs, (version, target), instrumented in itertools.product(
                    order, binaries, (False, True) if args.allocations else (False,)
                ):
                    run = root / "trial"
                    run.mkdir()
                    try:
                        if dataset == "tree":
                            source = args.tree.resolve()
                            files = []
                            for original in sorted(source.rglob("*.rs")):
                                if original.is_symlink() or not original.is_file():
                                    continue
                                path = run / "inputs" / original.relative_to(source)
                                path.parent.mkdir(parents=True, exist_ok=True)
                                shutil.copyfile(original, path)
                                files.append(path)
                            if not files:
                                raise RuntimeError(f"No Rust sources found in {source}")
                            script = "s/pattern/search_pattern/g"
                        else:
                            files = fixtures(run / "inputs", SIZES[dataset], density, profile)
                            script = SCRIPTS[profile]
                        # Equal lengths avoid triggering the batch growth limit.
                        script += "\ns/absent_identifier/unused_identifier/g" * (args.commands - 1)
                        script_path = run / "script.sed"
                        script_path.write_text(script + "\n", encoding="ascii")
                        input_bytes = sum(path.stat().st_size for path in files)
                        command = [target / "sedx", "-B", *processors[processor], "--json", "--context=0"]
                        if jobs:
                            command.extend(["--jobs", str(jobs)])
                        if mode == "preview":
                            command.append("--dry-run")
                        elif mode == "apply":
                            command.extend(["--no-backup", "--force"])
                        else:
                            command.extend(["--backup-dir", run / "backup"])
                        command.extend(["-f", script_path])
                        trial_env = dict(env, TMPDIR=str(run), SEDX_HOME=str(run / "home"))
                        if instrumented:
                            counts = run / "allocations"
                            trial_env.update(LD_PRELOAD=str(probe), SEDX_BENCH_ALLOCATIONS=str(counts))
                        result = measure(command + files, trial_env, run, files)
                        output_digest = hashlib.sha256()
                        for path in files:
                            output_digest.update(hashlib.sha256(path.read_bytes()).digest())
                        signature = (
                            result["json_sha256"], output_digest.hexdigest(),
                            (run / "err").read_bytes(),
                        )
                        if expected is None:
                            expected = signature
                        if signature != expected:
                            raise RuntimeError(
                                f"Output differs for {dataset}/{density}/{profile}/{mode} {version} jobs={jobs}"
                            )
                        if instrumented:
                            calls, requested = map(int, counts.read_text().split())
                            result = dict(allocations=calls, allocated_bytes=requested)
                        print(json.dumps(dict(dataset=dataset, density=density, profile=profile,
                                              mode=mode, processor=processor, jobs=jobs, repeat=repeat,
                                              version=version, commands=args.commands,
                                              input_bytes=input_bytes, output_sha256=signature[1],
                                              **result)), flush=True)
                    finally:
                        shutil.rmtree(run)


if __name__ == "__main__":
    main()
