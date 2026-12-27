#!/usr/bin/env python3
"""Measure release CLI workloads and verify every result against GNU sed."""
import argparse
import os
from pathlib import Path
import statistics
import subprocess
import tempfile

from substitution_profile import measure

# Each fixture is a repeated record except for the single long line.
CASES = {
    "dense": ("s/a/b/g", b"a"),
    "short": ("s/z/b/g", b"abc\n"),
    "literal": ("s/a/b/g", b"abcdefg " * 10 + b"\n"),
    "groups": ("s/(ab)/X/g", b"abc abc abc abc\n"),
    "translate": ("y/abcdefghijklmnopqrstuvwxyz/ABCDEFGHIJKLMNOPQRSTUVWXYZ/", b"hello world 0123456789\n"),
    "history": ("/ab/s//X/g", b"abc abc\n"),
    "many": (";".join(f"s/absent{i}/X/" for i in range(100)), b"a" * 1023 + b"\n"),
    "patterns": ("s/x/1/;s/y/2/;s/z/3/", b"abc\n"),
}
MODES = {"modern": [], "bre": ["-B"], "ere": ["-E"]}


def benchmark(args, root):
    env = dict(os.environ, LC_ALL="C", SEDX_HOME=str(root / "home"), TMPDIR=str(root))
    version = subprocess.check_output(["sed", "--version"], env=env, timeout=5)
    if b"GNU sed" not in version.splitlines()[0]:
        raise RuntimeError("GNU sed required")
    print(version.splitlines()[0].decode(), flush=True)
    source, output = root / "input", root / "output"
    binaries = [args.binary] if not args.baseline else [args.baseline, args.binary]
    print("case mode binary median_ms MiB/s sampled_peak_MiB")
    for name in args.case or CASES:
        script, record = CASES[name]
        data = record * max(1, args.mib * 1024**2 // len(record))
        if name == "dense":
            data += b"\n"
        source.write_bytes(data)
        for mode in args.mode or MODES:
            flags = MODES[mode]
            expr = r"s/\(ab\)/X/g" if name == "groups" and mode == "bre" else script
            reference = ["sed", *([] if mode == "bre" else ["-E"]), expr]
            expected = subprocess.run(reference, env=env, input=data, capture_output=True,
                                      check=True, timeout=60)
            if expected.stderr:
                raise RuntimeError(expected.stderr)
            samples = {binary: [] for binary in binaries}
            for run in range(args.runs + 1):
                for binary in binaries[::1 if run % 2 == 0 else -1]:
                    with source.open("rb") as stdin, output.open("wb") as stdout:
                        elapsed, _, peak, errors = measure(
                            [binary, *flags, expr], env, stdin=stdin, stdout=stdout
                        )
                    if errors:
                        raise RuntimeError(f"{name} {mode} {binary}: {errors!r}")
                    if output.read_bytes() != expected.stdout:
                        raise RuntimeError(f"{name} {mode} {binary} differs from GNU sed")
                    if run:
                        samples[binary].append((elapsed, peak))
            for binary, results in samples.items():
                times, peaks = zip(*results)
                elapsed = statistics.median(times)
                rss = statistics.median(peaks)
                print(name, mode, binary, f"{elapsed * 1000:.1f}",
                      f"{len(data) / 1024**2 / elapsed:.1f}",
                      f"{rss / 1024:.1f}" if rss else "-", flush=True)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--binary", type=Path, default=Path("target/release/sedx"))
    parser.add_argument("--baseline", type=Path)
    parser.add_argument("--runs", type=int, default=5)
    parser.add_argument("--mib", type=int, default=2)
    parser.add_argument("--case", choices=CASES, action="append")
    parser.add_argument("--mode", choices=MODES, action="append")
    args = parser.parse_args()
    if args.runs < 1 or args.mib < 1:
        parser.error("--runs and --mib must be positive")
    args.binary = args.binary.resolve(strict=True)
    if args.baseline:
        args.baseline = args.baseline.resolve(strict=True)
        if args.binary == args.baseline:
            parser.error("choose two different binaries")
    with tempfile.TemporaryDirectory() as directory:
        benchmark(args, Path(directory))


if __name__ == "__main__":
    main()
