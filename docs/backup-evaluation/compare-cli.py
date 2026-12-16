"""Compare complete streaming edits on Linux with gzip and zstd SedX builds."""

import argparse
import csv
import ctypes
import mmap
import os
from pathlib import Path
import selectors
import signal
import shutil
import struct
import subprocess
import sys
import tempfile
import time

from benchmark import allocated

IN_MOVED_TO = 0x80
EVENT_HEADER = struct.Struct("iIII")


def resident_percent(path):
    size = path.stat().st_size
    pages = (size + mmap.PAGESIZE - 1) // mmap.PAGESIZE
    with path.open("rb") as stream, mmap.mmap(stream.fileno(), 0, access=mmap.ACCESS_COPY) as mapping:
        pointer = ctypes.c_char.from_buffer(mapping)
        bits = (ctypes.c_ubyte * pages)()
        result = ctypes.CDLL(None, use_errno=True).mincore(
            ctypes.byref(pointer), ctypes.c_size_t(size), ctypes.byref(bits)
        )
        del pointer
    if result:
        raise OSError(ctypes.get_errno(), "mincore")
    return 100 * sum(bit & 1 for bit in bits) / pages


def measure(binary, corpus, cache, directory, timer):
    file = directory / "input.txt"
    shutil.copyfile(corpus, file)
    with file.open("rb") as stream:
        os.fsync(stream.fileno())
        if cache == "cold":
            os.posix_fadvise(stream.fileno(), 0, 0, os.POSIX_FADV_DONTNEED)
        else:
            while stream.read(1024 * 1024):
                pass
    resident = resident_percent(file)
    libc = ctypes.CDLL(None, use_errno=True)
    inotify = libc.inotify_init1(os.O_CLOEXEC)
    if inotify < 0:
        raise OSError(ctypes.get_errno(), "inotify_init1")
    try:
        if libc.inotify_add_watch(inotify, os.fsencode(directory), IN_MOVED_TO) < 0:
            raise OSError(ctypes.get_errno(), "inotify_add_watch")
        with selectors.DefaultSelector() as selector:
            selector.register(inotify, selectors.EVENT_READ)
            start = time.perf_counter()
            rss_file = directory / "rss-kib"
            child = subprocess.Popen(
                [timer, "-f", "%M", "-o", rss_file,
                 binary, "--streaming", "-B", "1s/^/X/", file],
                stdout=subprocess.DEVNULL,
                env={**os.environ, "SEDX_HOME": str(directory), "LC_ALL": "C"},
                start_new_session=True,
            )
            try:
                delay = None
                while delay is None and time.perf_counter() - start < 180:
                    if not selector.select(0.1):
                        pid, status = os.waitpid(child.pid, os.WNOHANG)
                        if pid:
                            child.returncode = os.waitstatus_to_exitcode(status)
                            raise RuntimeError(f"No source rename observed (exit {child.returncode})")
                        continue
                    data = os.read(inotify, 4096)
                    offset = 0
                    while offset < len(data):
                        _, _, _, length = EVENT_HEADER.unpack_from(data, offset)
                        offset += EVENT_HEADER.size
                        if data[offset:offset + length].rstrip(b"\0") == os.fsencode(file.name):
                            delay = time.perf_counter() - start
                        offset += length
                if delay is None:
                    raise TimeoutError("No edit observed within 180 seconds")
                _, status = os.waitpid(child.pid, 0)
                total = time.perf_counter() - start
                child.returncode = os.waitstatus_to_exitcode(status)
                if child.returncode:
                    raise RuntimeError(f"SedX exited {child.returncode}")
            finally:
                if child.returncode is None:
                    os.killpg(child.pid, signal.SIGKILL)
                    child.wait()
    finally:
        os.close(inotify)
    with file.open("rb") as edited:
        assert edited.read(1) == b"X"
    store = directory / ".sedx" / "backups"
    snapshot = next(path for path in store.iterdir() if path.is_dir())
    logical = sum(path.stat().st_size for path in snapshot.rglob("*") if path.is_file())
    peak_rss = int(rss_file.read_text().strip()) / 1024
    return delay, total, peak_rss, logical, allocated(snapshot), resident


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("work", type=Path)
    parser.add_argument("gzip", type=Path)
    parser.add_argument("zstd", type=Path)
    parser.add_argument("corpora", type=Path, nargs="+")
    parser.add_argument("--repeats", type=int, default=3)
    parser.add_argument("--time", default=shutil.which("time"), help="Path to GNU time")
    parser.add_argument("--cache", choices=("cold", "warm"), nargs="+", default=("cold", "warm"))
    args = parser.parse_args()
    if args.time is None:
        parser.error("GNU time is required; pass its path with --time")
    args.work.mkdir(exist_ok=True, parents=True)
    binaries = [("gzip", args.gzip.resolve()), ("zstd", args.zstd.resolve())]
    writer = csv.writer(sys.stdout, lineterminator="\n")
    writer.writerow(("corpus", "input_bytes", "cache", "trial", "codec", "before_edit_s",
                     "total_s", "peak_MiB", "logical_bytes", "allocated_bytes", "resident_pct"))
    for corpus in args.corpora:
        for cache in args.cache:
            for trial in range(1, args.repeats + 1):
                order = binaries if trial % 2 else reversed(binaries)
                for codec, binary in order:
                    with tempfile.TemporaryDirectory(dir=args.work.resolve()) as directory:
                        delay, total, rss, logical, disk, resident = measure(
                            binary, corpus, cache, Path(directory), args.time
                        )
                    writer.writerow((corpus.name, corpus.stat().st_size, cache, trial, codec,
                                     f"{delay:.3f}", f"{total:.3f}", f"{rss:.3f}", logical,
                                     disk, f"{resident:.3f}"))
                    sys.stdout.flush()


if __name__ == "__main__":
    main()
