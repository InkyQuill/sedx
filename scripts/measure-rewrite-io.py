#!/usr/bin/env python3
"""Compare Linux SedX data-file I/O for two local binaries."""

import argparse
from collections import Counter
import os
from pathlib import Path
import re
import subprocess
import tempfile

# Count bytes returned by libc read/write regardless of the filesystem cache.
# Log via a direct syscall so the probe's output cannot count itself.
PROBE = r"""
#define _GNU_SOURCE
#include <dirent.h>
#include <ftw.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <unistd.h>
#include <sys/syscall.h>

static unsigned long long staged_bytes;
static unsigned long long staged_blocks;

static int sample_path(const char *path, const struct stat *info, int type,
                       struct FTW *walk) {
    if (type == FTW_F && (strstr(path, "/.sedx-scratch-") ||
                          strstr(path, "/.sedx-restore-") ||
                          strstr(path, "/.backup-"))) {
        staged_bytes += info->st_size;
        staged_blocks += info->st_blocks;
    }
    return 0;
}

static void sample(void) {
    staged_bytes = 0;
    staged_blocks = 0;
    nftw(getenv("SEDX_MEASURE_ROOT"), sample_path, 8, FTW_PHYS);

    // Stream spools are unlinked immediately and only visible via open handles.
    DIR *fds = opendir("/proc/self/fd");
    if (!fds) return;
    unsigned descriptors = 0;
    struct dirent *entry;
    while ((entry = readdir(fds))) {
        char *end;
        long fd = strtol(entry->d_name, &end, 10);
        if (*end || fd == dirfd(fds)) continue;
        descriptors++;
        char target[4096];
        ssize_t size = readlinkat(dirfd(fds), entry->d_name, target, sizeof target - 1);
        if (size < 1) continue;
        target[size] = 0;
        struct stat info;
        if (strstr(target, "/.sedx-spool-") && fstat((int)fd, &info) == 0) {
            staged_bytes += info.st_size;
            staged_blocks += info.st_blocks;
        }
    }
    closedir(fds);
    char line[128];
    int size = snprintf(line, sizeof line, "P %llu %llu %u\n",
                        staged_bytes, staged_blocks * 512, descriptors);
    syscall(SYS_write, 2, line, size);
}

static void record(char operation, int fd, ssize_t count) {
    if (fd < 3 || count <= 0) return;
    char link[64], path[4096], line[4200];
    snprintf(link, sizeof link, "/proc/self/fd/%d", fd);
    ssize_t length = readlink(link, path, sizeof path - 1);
    if (length < 1 || path[0] != '/') return;
    path[length] = 0;
    int size = snprintf(line, sizeof line, "%c %zd %s\n", operation, count, path);
    syscall(SYS_write, 2, line, size);
    sample();
}

ssize_t read(int fd, void *buffer, size_t size) {
    ssize_t count = syscall(SYS_read, fd, buffer, size);
    record('R', fd, count);
    return count;
}

ssize_t write(int fd, const void *buffer, size_t size) {
    ssize_t count = syscall(SYS_write, fd, buffer, size);
    record('W', fd, count);
    return count;
}
"""

OPERATIONS = {
    "preview": ["--dry-run"],
    "unbacked": ["--no-backup", "--force"],
    "backed": [],
}


def measure(binary, mode, operation, root, probe, original, expected):
    target = root / "input"
    target.write_bytes(original)
    env = dict(
        os.environ, LC_ALL="C", SEDX_HOME=str(root / "home"), SEDX_MEASURE_ROOT=str(root)
    )

    def run(label, *args):
        result = subprocess.run(
            [binary, *args], env=dict(env, LD_PRELOAD=str(probe)), cwd=root,
            stdout=subprocess.DEVNULL, stderr=subprocess.PIPE, timeout=120,
        )
        result.check_returncode()
        counts = Counter()
        for direction, count, filename in re.findall(
            rb"^([RW]) (\d+) (.+)$", result.stderr, re.MULTILINE
        ):
            path = Path(os.fsdecode(filename))
            if path == target:
                category = "target"
            elif path.name.startswith(".sedx-spool-"):
                category = "spool"
            elif path.name.startswith(".sedx-scratch-"):
                category = "scratch"
            elif path.name.startswith(".sedx-restore-"):
                category = "restore stage"
            elif path.suffix == ".zst":
                category = "archive payload"
            else:
                continue
            counts[f"{direction.decode()} {category}"] += int(count)
        peaks = [0, 0, 0]
        for sample in re.findall(rb"^P (\d+) (\d+) (\d+)$", result.stderr, re.MULTILINE):
            peaks = [max(before, int(after)) for before, after in zip(peaks, sample)]
        counts.update(dict(zip(("peak staged", "peak allocated", "peak observed fds"), peaks)))
        print(f"{mode} {label}: {dict(sorted(counts.items()))}")

    run(operation, "-B", mode, *OPERATIONS[operation], "s/alpha/omega/", str(target))
    assert target.read_bytes() == (original if operation == "preview" else expected)
    if operation == "backed":
        archive, = (root / "home").glob("**/operation.json")
        run("rollback", "rollback", archive.parent.name)
        assert target.read_bytes() == original


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("baseline", type=Path)
    parser.add_argument("candidate", type=Path)
    parser.add_argument("--lines", type=int, default=10000)
    parser.add_argument("--stride", type=int, default=1, help="Change every Nth line")
    args = parser.parse_args()
    if args.lines < 1 or args.stride < 1:
        parser.error("--lines and --stride must be positive")

    original = b"".join(
        b"alpha\n" if line % args.stride == 0 else b"other\n"
        for line in range(args.lines)
    ) + b"alpha"
    expected = subprocess.check_output(
        ["sed", "s/alpha/omega/"], input=original, env=dict(os.environ, LC_ALL="C"),
        timeout=120,
    )
    with tempfile.TemporaryDirectory(prefix="sedx-measure-io-") as directory:
        root = Path(directory).resolve()
        source = root / "probe.c"
        probe = root / "probe.so"
        source.write_text(PROBE)
        subprocess.run(["cc", "-shared", "-fPIC", "-o", probe, source], check=True)
        for binary in (args.baseline.resolve(), args.candidate.resolve()):
            print(binary)
            for mode in ("--streaming", "--no-streaming"):
                for operation in OPERATIONS:
                    with tempfile.TemporaryDirectory(dir=root) as fixture:
                        measure(binary, mode, operation, Path(fixture), probe, original, expected)


if __name__ == "__main__":
    main()
