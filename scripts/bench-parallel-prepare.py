#!/usr/bin/env python3
"""Compare the release CLI and parallel_prepare example on fresh source fixtures."""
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
            for _ in range(size // len(block)):
                stream.write(block)
            stream.write(block[:size % len(block)])
        paths.append(path)
    return paths


def sample_descriptors(pid, inputs):
    descriptors = list(Path(f"/proc/{pid}/fd").iterdir())
    scratch = {}
    for descriptor in descriptors:
        try:
            target = os.readlink(descriptor)
            if not target.startswith(str(inputs) + "/") or target.endswith(".rs"):
                continue
            info = descriptor.stat()
            if stat.S_ISREG(info.st_mode):
                scratch[info.st_dev, info.st_ino] = info.st_blocks * 512
        except FileNotFoundError:
            continue
    return len(descriptors), sum(scratch.values())


def measure(command, env, root):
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
        peak_fds = peak_scratch = 0
        while not done.is_set():
            try:
                fds, scratch = sample_descriptors(proc.pid, root / "inputs")
                peak_fds = max(peak_fds, fds)
                peak_scratch = max(peak_scratch, scratch)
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
    phase_line = next((line for line in errors.splitlines() if line.startswith("phases_ms ")), "")
    return {
        "elapsed_s": end - start,
        "cpu_s": usage.ru_utime + usage.ru_stime,
        "max_rss_kib": usage.ru_maxrss,
        "sampled_fds": peak_fds,
        "sampled_scratch_bytes": peak_scratch,
        "phase_ms": list(map(float, phase_line.split()[1:])),
        "json_sha256": digest,
    }


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--target", type=Path, default=Path("target/release"))
    parser.add_argument("--scratch", type=Path, default=Path.cwd())
    parser.add_argument("--sets", nargs="+", choices=SIZES, default=["medium"])
    parser.add_argument("--density", nargs="+", choices=OCCURRENCE, default=["dense"])
    parser.add_argument("--profile", nargs="+", choices=SCRIPTS, default=["literal"])
    modes = ["preview", "apply", "backup"]
    parser.add_argument("--modes", nargs="+", choices=modes, default=modes)
    parser.add_argument("--jobs", nargs="+", type=int, default=[1, 2, 4, 8])
    parser.add_argument("--repeats", type=int, default=3)
    parser.add_argument("--in-memory-baseline", action="store_true",
                        help="measure only the CLI with --no-streaming (jobs=-1)")
    args = parser.parse_args()
    if args.repeats < 1 or any(jobs < 1 for jobs in args.jobs):
        parser.error("repeats and jobs must be positive")

    target = args.target.resolve()
    variants = [-1] if args.in_memory_baseline else [0, *args.jobs]
    with tempfile.TemporaryDirectory(prefix="sedx-bench-", dir=args.scratch.resolve()) as directory:
        root = Path(directory)
        env = dict(os.environ, LC_ALL="C", SEDX_HOME=str(root / "home"), TMPDIR=str(root))
        for dataset, density, profile, mode in itertools.product(args.sets, args.density, args.profile, args.modes):
            expected_digest = None
            for repeat in range(args.repeats):
                order = variants[repeat % len(variants):] + variants[:repeat % len(variants)]
                for jobs in order:
                    run = root / "trial"
                    run.mkdir()
                    try:
                        files = fixtures(run / "inputs", SIZES[dataset], density, profile)
                        backup = run / "backup"
                        if jobs <= 0:
                            processor = "--streaming" if jobs == 0 else "--no-streaming"
                            command = [target / "sedx", "-B", processor, "--json", "--context=0"]
                            if mode == "preview":
                                command.append("--dry-run")
                            elif mode == "apply":
                                command.extend(["--no-backup", "--force"])
                            else:
                                command.extend(["--backup-dir", backup])
                            command.append(SCRIPTS[profile])
                        else:
                            command = [target / "examples/parallel_prepare", str(jobs), mode, profile, backup]
                        result = measure(command + files, env, run)
                        digest = result["json_sha256"]
                        if expected_digest is None:
                            expected_digest = digest
                        if digest != expected_digest:
                            raise RuntimeError(f"JSON differs for {dataset}/{density}/{profile}/{mode} jobs={jobs}")
                        print(json.dumps(dict(dataset=dataset, density=density, profile=profile,
                                              mode=mode, jobs=jobs, repeat=repeat,
                                              input_bytes=sum(SIZES[dataset]), **result)), flush=True)
                    finally:
                        shutil.rmtree(run)


if __name__ == "__main__":
    main()
