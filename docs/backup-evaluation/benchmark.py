"""Run on Linux with an empty benchmark work directory. See README.md."""
import argparse
import gzip
import os
from pathlib import Path
import random
import shutil
import struct
import subprocess
import sys
import time

MIB = 1024 * 1024
EXPR = "1s/^alpha/ALPHA/"


def run(argv, home):
    start = time.perf_counter()
    with open(os.devnull, "wb") as sink:
        child = subprocess.Popen(argv, stdout=sink, env={**os.environ, "SEDX_HOME": str(home)})
        _, status, usage = os.wait4(child.pid, 0)
        child.returncode = os.waitstatus_to_exitcode(status)
    return child.returncode, time.perf_counter() - start, usage.ru_maxrss / 1024


def fixture(path, mib, seed):
    rng = random.Random(seed)
    with path.open("wb") as dest:
        for index in range(mib * 1024):
            prefix = f"alpha {index:012d} ".encode() + rng.randbytes(112).hex().encode()
            dest.write(prefix.ljust(1023, b"x") + b"\n")


def link(source, previous, output):
    with source.open("rb") as current, gzip.open(previous, "rb") as saved:
        while True:
            data = current.read(MIB)
            if data != saved.read(MIB):
                return 42
            if not data:
                os.link(previous, output)
                return 0


def delta(source, base, output):
    with source.open("rb") as current, base.open("rb") as saved, output.open("wb") as patch:
        patch.write(struct.pack("<Q", source.stat().st_size))
        for index, data in enumerate(iter(lambda: current.read(MIB), b"")):
            if data != saved.read(MIB):
                patch.write(struct.pack("<QI", index, len(data)))
                patch.write(data)
    return 0


def allocated(root):
    for path in root.rglob("*"):
        if path.is_file():
            with path.open("rb") as stream:
                os.fsync(stream.fileno())
    inodes = {}
    for path in [root, *root.rglob("*")]:
        st = path.stat()
        inodes[st.st_dev, st.st_ino] = st.st_blocks * 512
    return sum(inodes.values())


def measure(args, source, home, method):
    output = home / "payload"
    gzip_command = [args.creator, source]
    commands = {
        "gzip": gzip_command,
        "reuse": [sys.executable, __file__, "link", source,
                  next((home / "prior").glob("**/*.gz"), output), output],
        "delta": [sys.executable, __file__, "delta", source, home / "base", output],
        "zstd": ["zstd", "-q", "-1", "-T1", source, "-o", output],
        "copy": ["cp", "--reflink=never", "--sparse=never", source, output],
        "reflink": ["cp", "--reflink=always", source, output],
    }
    start = time.perf_counter()
    code, _, rss = run(commands[method], home)
    if method == "reuse" and code == 42:
        code, _, gzip_rss = run(gzip_command, home)
        rss = max(rss, gzip_rss)
    if method == "reflink" and code:
        return None
    assert code == 0, (method, code)
    delay = time.perf_counter() - start
    code, edit_seconds, edit_rss = run(
        [args.sedx, "--streaming", "--force", "--no-backup", EXPR, source], home)
    assert code == 0
    with source.open("rb") as edited:
        assert edited.read(5) == b"ALPHA"
    return delay, delay + edit_seconds, max(rss, edit_rss)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("work", type=Path)
    parser.add_argument("sedx", type=Path)
    parser.add_argument("creator", type=Path)
    parser.add_argument("--mib", type=int, nargs="+", default=[100, 1024])
    args = parser.parse_args()
    args.work = args.work.resolve()
    args.work.mkdir()
    print("MiB,version,method,before_edit_s,total_s,peak_MiB,added_payload_MiB", flush=True)
    for mib in args.mib:
        base = args.work / "base.txt"
        other = args.work / "other.txt"
        fixture(base, mib, 752)
        fixture(other, mib, 753)
        prior = args.work / "prior"
        assert run([args.creator, base], prior)[0] == 0
        for version in ("same", "patch", "new"):
            for method in ("gzip", "zstd", "copy", "reflink", "reuse", "delta"):
                source = args.work / "input.txt"
                subprocess.run(["cp", "--reflink=never", "--sparse=never",
                                other if version == "new" else base, source], check=True)
                if version == "patch":
                    with source.open("r+b") as candidate:
                        candidate.seek((mib // 2) * MIB + 20)
                        candidate.write(b"0123456789")
                home = args.work / "candidate"
                home.mkdir()
                if method == "reuse":
                    shutil.copytree(prior / ".sedx", home / "prior", copy_function=os.link)
                if method == "delta":
                    shutil.copyfile(base, home / "base")
                initial = allocated(home)
                try:
                    values = measure(args, source, home, method)
                    added = (allocated(home) - initial) / MIB
                    if method == "reflink" and values is not None:
                        report = subprocess.check_output(
                            ["btrfs", "filesystem", "du", "-s", "--raw", home / "payload"],
                            text=True,
                        )
                        added = int(report.splitlines()[1].split()[1]) / MIB
                    row = ("unavailable", "", "", "") if values is None else (
                        f"{value:.3f}" for value in (*values, added))
                    print(f"{mib},{version},{method}," + ",".join(row), flush=True)
                finally:
                    shutil.rmtree(home)
                    source.unlink()
        shutil.rmtree(prior)
        base.unlink()
        other.unlink()


if __name__ == "__main__":
    if len(sys.argv) > 1 and sys.argv[1] in ("link", "delta"):
        worker = {"link": link, "delta": delta}[sys.argv[1]]
        sys.exit(worker(*map(Path, sys.argv[2:])))
    main()
