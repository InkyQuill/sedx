#!/usr/bin/env python3
"""Measure peak SedX RSS on generated Linux file workloads (manual only)."""

import argparse
import hashlib
import itertools
import json
import os
from pathlib import Path
import resource
import shutil
import signal
import stat
import subprocess
import sys
import tempfile
import time

# Decimal byte sizes. The last byte of every record is LF.
SCRIPTS = {
    "miss": "s/foo/bar/g",
    "rare": "s/foo/bar/g",
    "dense": "s/foo/bar/g",
    "delete": "/foo/d",
    "group": "{s/foo/bar/g; s/bar/baz/g;}",
    "long": "s/foo/bar/g",
    "print": "p",
    "long-match": "s/foo/bar/g",
    "long-bytes": "s/foo/bar/g",
}
PROCESSORS = {"streaming": ["--streaming"], "memory": ["--no-streaming"], "auto": []}
MODES = {"apply": ["--no-backup", "--force"], "backup": [], "preview": ["--dry-run"]}


def fixture(workload, size, width, path, short):
    lines = size // width
    # Lowercase markers occur only at the start of marked records.
    template = b"INFO 2026-01-01 READ COMPLETED OFFSET 1234567890 "
    if workload == "long-bytes":
        template = b"\x00\xff" + template
    filler = template * (width // len(template) + 1)
    keep = b"-\n" if short else b"--- " + filler[:width - 5] + b"\n"
    marker, changed = (b"a", b"c" if workload == "group" else b"b") if short else (
        b"foo", b"baz" if workload == "group" else b"bar",
    )
    hit = marker + keep[len(marker):]
    replacement = {
        "delete": b"",
        "print": hit,
    }.get(workload, changed + hit[len(marker):])
    interval = {
        "miss": 0, "rare": 100_000, "dense": 1, "delete": 8, "group": 8, "long": 0,
        "print": 1, "long-match": 1, "long-bytes": 1,
    }[workload]
    per_block = max(1, 1_000_000 // width)
    original, expected = hashlib.sha256(), hashlib.sha256()
    expected_size = hits = 0

    with path.open("wb") as stream:
        for index in range(0, lines, per_block):
            count = min(lines - index, per_block)
            if interval == 1:
                before, after, found = hit * count, replacement * count, count
            elif interval and (first := (-index) % interval) < count:
                found = (count - 1 - first) // interval + 1
                tail = count - first - (found - 1) * interval - 1
                unchanged = keep * (interval - 1) if found > 1 else b""
                prefix = keep * first
                suffix = keep * tail
                before = prefix + (hit + unchanged) * (found - 1) + hit + suffix
                after = prefix + (replacement + unchanged) * (found - 1) + replacement + suffix
            else:
                before = after = keep * count
                found = 0
            stream.write(before)
            original.update(before)
            expected.update(after)
            expected_size += len(after)
            hits += found
        stream.flush()
        os.fsync(stream.fileno())
    return original.hexdigest(), expected.hexdigest(), expected_size, hits


def digest(stream):
    return hashlib.file_digest(stream, "sha256").hexdigest()


def scratch_bytes(root, pid, excluded):
    # Include open unlinked spools, count hard links once, and exclude the input
    # inode even after it becomes a backup or gets replaced by the rewrite.
    paths = itertools.chain(root.rglob("*"), Path(f"/proc/{pid}/fd").glob("*"))
    blocks = {}
    for path in paths:
        try:
            info = path.stat()
        except FileNotFoundError:
            continue
        key = info.st_dev, info.st_ino
        if key not in excluded and stat.S_ISREG(info.st_mode):
            blocks[key] = (info.st_blocks * 512, info.st_size)
    return sum(block for block, _ in blocks.values()), sum(size for _, size in blocks.values())


def measure(command, env, root, source, max_as_mib, capture_report):
    info = source.stat()
    stderr = root / "stderr"
    report = root / "stdout" if capture_report else Path(os.devnull)
    excluded = {(info.st_dev, info.st_ino)}
    with stderr.open("wb") as errors, report.open("wb") as output:
        report_info = os.fstat(output.fileno())
        excluded.add((report_info.st_dev, report_info.st_ino))

        def set_limits():
            resource.setrlimit(resource.RLIMIT_CORE, (0, 0))
            if max_as_mib:
                limit = max_as_mib * 1024**2
                resource.setrlimit(resource.RLIMIT_AS, (limit, limit))

        start = time.monotonic()
        child = subprocess.Popen(
            command, env=env, stdin=subprocess.DEVNULL, stdout=output,
            stderr=errors, preexec_fn=set_limits, cwd=root,
        )
        peak = logical_peak = 0
        try:
            while True:
                blocks, logical = scratch_bytes(root, child.pid, excluded)
                peak = max(peak, blocks)
                logical_peak = max(logical_peak, logical)
                pid, status, usage = os.wait4(child.pid, os.WNOHANG)
                if pid:
                    child.returncode = os.waitstatus_to_exitcode(status)
                    break
                time.sleep(0.10)
        finally:
            if child.returncode is None:
                child.kill()
                child.wait()
        elapsed = time.monotonic() - start
    with stderr.open("rb") as errors:
        diagnostic = errors.read(4096).decode(errors="replace")
    blocks, logical = scratch_bytes(root, child.pid, excluded)
    return {
        "report_bytes": report.stat().st_size if capture_report else None,
        "exit": child.returncode,
        "max_rss_kib": usage.ru_maxrss,
        "elapsed_s": round(elapsed, 3),
        "input_mb_s": round(info.st_size / 1e6 / elapsed, 2),
        "cpu_s": round(usage.ru_utime + usage.ru_stime, 3),
        "inblock": usage.ru_inblock,
        "oublock": usage.ru_oublock,
        "sampled_extra_disk_bytes": max(peak, blocks),
        "sampled_extra_logical_bytes": max(logical_peak, logical),
        "stderr": diagnostic,
    }


def run_case(args, size, workload, processor, mode, report, repeat):
    long_records = workload.startswith("long")
    short = args.short and not long_records
    width = args.line_bytes if long_records else (2 if short else 1000)
    if size <= 0 or size % width:
        raise ValueError(f"{size} bytes must be a positive multiple of {width}")
    scratch = args.scratch
    required_space = size * {"preview": 2, "apply": 3, "backup": 4}[mode] + 1024**3
    if shutil.disk_usage(scratch).free < required_space:
        raise RuntimeError(f"{mode} on {size} bytes needs {required_space} free bytes in {scratch}")

    with tempfile.TemporaryDirectory(prefix="sedx-rss-", dir=scratch) as directory:
        root = Path(directory)
        source = root / "input.txt"
        env = dict(os.environ, LC_ALL="C", SEDX_HOME=str(root / "home"), TMPDIR=str(root))
        original, expected, output_size, matches = fixture(workload, size, width, source, short)
        script = SCRIPTS[workload]
        if short and workload != "print":
            script = script.replace("foo", "a").replace("bar", "b").replace("baz", "c")
        quiet = ["-n"] if workload == "print" else []
        sedx = [str(args.binary), "-B", *quiet, *PROCESSORS[processor]]
        if args.no_context:
            sedx.append("--no-context")
        if args.context is not None:
            sedx.extend(["--context", str(args.context)])
        if args.gnu:
            with subprocess.Popen(["sed", *quiet, script, str(source)], env=env, stdout=subprocess.PIPE) as ref:
                reference = digest(ref.stdout)
                if ref.wait() or reference != expected:
                    raise RuntimeError(f"GNU sed disagrees with generated expectation for {workload}")
        actual_processor = None
        if args.probe:
            # JSON is a separate, untimed preview with the same script and file size.
            probe = subprocess.check_output(
                [*sedx, "--dry-run", "--json", script, str(source)],
                env=env, stdin=subprocess.DEVNULL,
            )
            flags = [file["is_streaming"] for file in json.loads(probe)["files"]]
            if len(flags) != 1 or (processor != "auto" and flags[0] != (processor == "streaming")):
                raise RuntimeError(f"unexpected processor for {workload}: {flags}")
            actual_processor = "streaming" if flags[0] else "memory"

        report_flags = ["--json"] if report == "json" else []
        command = [*sedx, *MODES[mode], *report_flags, script, str(source)]
        result = measure(command, env, root, source, args.max_as_mib, args.capture_report)
        print_result = {
            "bytes": size, "line_bytes": width, "lines": size // width, "matches": matches,
            "workload": workload, "processor": processor, "observed_processor": actual_processor,
            "mode": mode, "report": report, "no_context": args.no_context, "context": args.context,
            "repeat": repeat, "max_as_mib": args.max_as_mib, **result,
        }

        want_size, want_hash = (size, original) if mode == "preview" else (output_size, expected)
        if result["exit"] == 0:
            with source.open("rb") as stream:
                actual_hash = digest(stream)
            print_result["verified"] = source.stat().st_size == want_size and actual_hash == want_hash
            if not print_result["verified"]:
                print_result.update(expected_sha256=want_hash, actual_sha256=actual_hash)
        else:
            print_result["verified"] = False
        print(json.dumps(print_result), flush=True)
        return print_result["verified"]


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--binary", type=Path, default=Path("target/release/sedx"))
    parser.add_argument("--scratch", type=Path, required=True, help="existing disk-backed directory")
    parser.add_argument("--bytes", type=int, nargs="+", required=True, help="exact sizes to generate")
    parser.add_argument("--workloads", choices=SCRIPTS, nargs="+", default=["miss", "rare"])
    parser.add_argument("--processors", choices=PROCESSORS, nargs="+", default=["streaming"])
    parser.add_argument("--modes", choices=MODES, nargs="+", default=["apply"])
    parser.add_argument("--capture-report", action="store_true", help="measure the output size by writing it to a file")
    parser.add_argument("--reports", choices=["text", "json"], nargs="+", default=["text"])
    context = parser.add_mutually_exclusive_group()
    context.add_argument("--no-context", action="store_true", help="omit unchanged report context")
    context.add_argument("--context", type=int, help="override the default context size")
    parser.add_argument("--short", action="store_true", help="use two-byte records outside long-record workloads")
    parser.add_argument("--line-bytes", type=int, default=100_000, help="record width for long-record workloads")
    parser.add_argument("--repeats", type=int, default=1)
    parser.add_argument("--max-as-mib", type=int, default=4096, help="child address-space cap; 0 disables")
    parser.add_argument("--gnu", action="store_true", help="compare generated expectation to GNU sed")
    parser.add_argument("--probe", action="store_true", help="check processor via separate JSON preview")
    args = parser.parse_args()
    args.binary = args.binary.resolve(strict=True)
    args.scratch = args.scratch.resolve(strict=True)
    if args.repeats < 1 or args.line_bytes < 5 or args.max_as_mib < 0:
        parser.error("repeats must be positive, line width >= 5 and address-space cap >= 0")
    if args.context is not None and args.context < 0:
        parser.error("context must be nonnegative")
    if args.probe and max(args.bytes) > 100_000_000:
        parser.error("--probe is for control sizes up to 100 MB (it loads the JSON report)")
    if args.gnu and "GNU sed" not in subprocess.check_output(["sed", "--version"], text=True):
        parser.error("--gnu requires GNU sed on PATH")

    failed = False
    cases = itertools.product(
        args.bytes, args.workloads, args.processors, args.modes, args.reports, range(1, args.repeats + 1)
    )
    for size, workload, processor, mode, report, repeat in cases:
        print(f"{size} {workload} {processor} {mode} {report} #{repeat}", file=sys.stderr, flush=True)
        try:
            failed |= not run_case(args, size, workload, processor, mode, report, repeat)
        except (OSError, RuntimeError, ValueError, subprocess.SubprocessError) as error:
            print(error, file=sys.stderr, flush=True)
            failed = True
    return int(failed)


def terminate(_signum, _frame):
    raise SystemExit(143)


if __name__ == "__main__":
    signal.signal(signal.SIGTERM, terminate)
    sys.exit(main())
