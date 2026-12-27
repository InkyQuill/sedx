#!/usr/bin/env python3
"""Compare two Linux release binaries with GNU sed as the file-byte oracle."""

import argparse
import itertools
import json
import os
from pathlib import Path
import re
import signal
import statistics
import subprocess
import tempfile
import time


def measure(command, env, *, stdin=subprocess.DEVNULL, stdout=subprocess.DEVNULL):
    with tempfile.TemporaryFile() as diagnostic:
        start = time.perf_counter()
        with subprocess.Popen(
            command,
            env=env,
            stdin=stdin,
            stdout=stdout,
            stderr=diagnostic,
        ) as child:
            status_path = Path(f"/proc/{child.pid}/status")
            peak_rss = 0
            try:
                while True:
                    pid, status, usage = os.wait4(child.pid, os.WNOHANG)
                    if pid:
                        child.returncode = os.waitstatus_to_exitcode(status)
                        break
                    if time.perf_counter() - start > 30:
                        raise subprocess.TimeoutExpired(command, 30)
                    # Inherited RSS from the Python parent can dominate wait4's
                    # high-water mark. Sample the exec'd SedX process instead.
                    status_text = status_path.read_text(encoding="ascii")
                    high_water = re.search(r"^VmHWM:\s+(\d+)", status_text, re.MULTILINE)
                    if high_water:
                        peak_rss = max(peak_rss, int(high_water[1]))
                    time.sleep(0.001)
            finally:
                if child.returncode is None:
                    child.kill()
                    child.wait()
        elapsed = time.perf_counter() - start
        diagnostic.seek(0)
        stderr = diagnostic.read()
        if child.returncode != 0:
            raise RuntimeError(f"{command}: exit {child.returncode}: {stderr!r}")
    return elapsed, usage.ru_utime + usage.ru_stime, peak_rss, stderr


def fixture(width, density):
    lines = 64_000 if width == 32 else 16_000
    hit = b"abc abc abc ".ljust(width - 1, b"q") + b"\n"
    miss = b"q" * (width - 1) + b"\n"
    if density == "none":
        return miss * lines
    if density == "rare":
        return (hit + miss * 99) * (lines // 100)
    return hit * lines


def profile(args, root):
    home = root / "state"
    config_dir = home / ".sedx"
    config_dir.mkdir(mode=0o700, parents=True)
    config = config_dir / "config.toml"
    config.write_text("[compatibility]\nshow_warnings = false\n", encoding="utf-8")
    config.chmod(0o600)
    env = dict(os.environ, LC_ALL="C", SEDX_HOME=str(home), TMPDIR=str(root))
    path = root / "input.txt"
    dialects = {"modern": [], "BRE": ["-B"], "ERE": ["-E"]}
    for width, density, capture, dialect in itertools.product(
        (32, 512), ("none", "rare", "dense"), (False, True), dialects
    ):
        data = fixture(width, density)
        path.write_bytes(data)
        gnu_flags = [] if dialect == "BRE" else ["-E"]
        gnu_script = "s/abc/xyz/g"
        if capture:
            gnu_script = r"s/\(ab\)c/<\1>/g" if dialect == "BRE" else r"s/(ab)c/<\1>/g"
        script = "s/(ab)c/<${1}>/g" if capture and dialect == "modern" else gnu_script
        expected = subprocess.check_output(
            [args.gnu_sed, *gnu_flags, gnu_script, path], env=env, timeout=30
        )
        for mode in ("streaming", "no-streaming"):
            common = [*dialects[dialect], f"--{mode}", "--no-context", script, str(path)]
            samples = [[], []]
            malloc_calls = [None, None]
            for index, binary in enumerate((args.base, args.candidate)):
                path.write_bytes(data)
                result = subprocess.run(
                    [binary, "--dry-run", "--json", *common],
                    env=env, capture_output=True, check=True, timeout=30,
                )
                files = json.loads(result.stdout)["files"]
                if len(files) != 1 or files[0]["is_streaming"] != (mode == "streaming"):
                    raise RuntimeError(f"{binary} did not select {mode} for {script!r}")
            for iteration in range(args.repeats + 1 + args.malloc):
                order = (iteration % 2, 1 - iteration % 2)
                for index in order:
                    binary = (args.base, args.candidate)[index]
                    path.write_bytes(data)
                    instrumented = args.malloc and iteration == args.repeats + 1
                    run_env = dict(env, LD_PRELOAD="libmemusage.so") if instrumented else env
                    elapsed, cpu, rss, stderr = measure(
                        [binary, "--force", "--no-backup", *common], run_env
                    )
                    if path.read_bytes() != expected:
                        raise RuntimeError(f"{binary}: file bytes differ for {width=} {density=} {mode=} {script=}")
                    if instrumented:
                        plain = re.sub(rb"\x1b\[[0-9;]*m", b"", stderr)
                        match = re.search(rb"malloc\s*\|\s*(\d+)", plain)
                        if not match:
                            raise RuntimeError(f"libmemusage did not report malloc calls: {stderr!r}")
                        malloc_calls[index] = int(match[1])
                    else:
                        if stderr:
                            raise RuntimeError(f"{binary}: {stderr!r}")
                        if iteration:
                            samples[index].append((elapsed, cpu, rss))
            wall = [statistics.median(s[0] for s in group) for group in samples]
            print(json.dumps({
                "width": width, "bytes": len(data), "density": density, "capture": capture,
                "dialect": dialect, "mode": mode, "malloc": malloc_calls,
                "wall_s": wall,
                "input_mib_s": [len(data) / (1024 ** 2) / elapsed for elapsed in wall],
                "wall_range_s": [[min(s[0] for s in g), max(s[0] for s in g)] for g in samples],
                "cpu_s": [statistics.median(s[1] for s in group) for group in samples],
                "sampled_peak_rss_kib": [statistics.median(s[2] for s in group) for group in samples],
            }), flush=True)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("base", type=Path)
    parser.add_argument("candidate", type=Path)
    parser.add_argument("--scratch", type=Path, required=True)
    parser.add_argument("--gnu-sed", default="sed")
    parser.add_argument("--repeats", type=int, default=5)
    parser.add_argument("--malloc", action="store_true", help="profile allocations with glibc libmemusage")
    args = parser.parse_args()
    if args.repeats < 1:
        parser.error("--repeats must be positive")
    args.base = args.base.resolve(strict=True)
    args.candidate = args.candidate.resolve(strict=True)
    version = subprocess.check_output([args.gnu_sed, "--version"], text=True, timeout=5)
    if "GNU sed" not in version:
        parser.error("--gnu-sed must name a GNU sed executable")
    signal.signal(signal.SIGTERM, interrupt)
    with tempfile.TemporaryDirectory(prefix="sedx-substitution-", dir=args.scratch) as root:
        profile(args, Path(root))


def interrupt(signum, _frame):
    raise SystemExit(128 + signum)


if __name__ == "__main__":
    main()
