#!/usr/bin/env python3
"""Verify ordered batch preparation and rollback on Linux scratch files."""
import argparse
from contextlib import contextmanager
import fcntl
import json
import os
from pathlib import Path
import resource
import re
import select
import shlex
import shutil
import subprocess
import tempfile
import time

SCRIPT = "s/old_name/new_name/g"
BEFORE = [b"old_name old_name\n", b"keep\nold_name"]
AFTER = [b"new_name new_name\n", b"keep\nnew_name"]


def check_setgid_parents(root, cli, run, published_backups):
    first_group = os.getegid()
    second_group = next((gid for gid in os.getgroups() if gid != first_group), None)
    if second_group is None and os.geteuid() == 0:
        second_group = 1 if first_group == 0 else 0
    if second_group is None:
        print("SKIP setgid regression: account needs two groups")
        return

    groups = [first_group, second_group]
    files = []
    for name, group in zip(("group-a", "group-b"), groups, strict=True):
        parent = root / name
        parent.mkdir()
        os.chown(parent, -1, group)
        parent.chmod(0o2770)
        files.append(parent / "input")

    def fresh_inputs():
        for path in files:
            path.unlink(missing_ok=True)
            path.write_bytes(b"x\n")
            path.chmod(0o640)
        expect(b"x\n")

    def expect(data):
        for path, group in zip(files, groups, strict=True):
            metadata = path.stat()
            assert (path.read_bytes(), metadata.st_mode & 0o7777, metadata.st_gid) == (
                data, 0o640, group,
            ), (path, metadata)

    for order in (files, files[::-1]):
        fresh_inputs()
        script = "s/x/y/"
        gnu = run("sed", "-i", script, *order)
        assert (gnu.returncode, gnu.stdout, gnu.stderr) == (0, b"", b"")
        expect(b"y\n")

        for processor in ("--streaming", "--no-streaming"):
            for options, reply in ((["-i"], b"y\n"), (["--no-backup", "--force"], None)):
                fresh_inputs()
                old_backups = published_backups()
                result = run(cli, "-B", processor, "--json", *options, script, *order, reply=reply)
                assert result.returncode == 0, result.stderr
                assert [entry["path"] for entry in json.loads(result.stdout)["files"]] == list(map(str, order))
                expect(b"y\n")
                if reply is not None:
                    manifest, = published_backups() - old_backups
                    restored = run(cli, "rollback", manifest.parent.name)
                    assert restored.returncode == 0, restored.stderr
                    expect(b"x\n")
                else:
                    assert published_backups() == old_backups
                assert not list(root.rglob(".sedx-rewrite-*"))
    print(f"setgid parents ({first_group}/{second_group}): GNU sed, both processors/orders, backup/no backup and rollback")


def check(target, jobs):
    with tempfile.TemporaryDirectory(prefix="sedx-parallel-check-") as directory:
        root = Path(directory).resolve()
        env = dict(os.environ, LC_ALL="C", SEDX_HOME=str(root / "home"), TMPDIR=str(root))
        inputs = [root / "a.rs", root / "sub/b.rs"]
        inputs[1].parent.mkdir()
        cli = target / "sedx"
        backup = root / "home/.sedx/backups"

        def with_jobs(command):
            if jobs and command[0] == cli and command[1] in ("-B", "-E"):
                return (cli, "--jobs", str(jobs), *command[1:])
            return command

        def run(*command, reply=None, **kwargs):
            return subprocess.run(with_jobs(command), env=env, input=reply, capture_output=True,
                                  timeout=120, **kwargs)

        def put(contents=BEFORE):
            for path, data in zip(inputs, contents, strict=True):
                path.write_bytes(data)

        def expect(contents):
            assert [path.read_bytes() for path in inputs] == contents

        def paths(report):
            return [entry["path"] for entry in json.loads(report)["files"]]

        def published_backups():
            return set(backup.glob("*/operation.json"))

        def interactive(common, files, reply, *, options=(), before_reply=None, script=SCRIPT):
            preview = run(*common, "--json", "--dry-run", script, *files)
            assert preview.returncode == 0 and not preview.stderr
            assert paths(preview.stdout) == list(map(str, files))
            result = subprocess.Popen(
                with_jobs([*common, "--json", "-i", *options, script, *files]), env=env,
                stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=subprocess.PIPE,
            )
            output, prompt = bytearray(), bytearray()
            deadline = time.monotonic() + 10
            try:
                while len(output) < len(preview.stdout) or not prompt.endswith(b"[y/N] "):
                    ready, _, _ = select.select(
                        [result.stdout, result.stderr], [], [], max(0, deadline - time.monotonic())
                    )
                    assert ready and time.monotonic() < deadline, (output, prompt)
                    for stream in ready:
                        chunk = os.read(stream.fileno(), 4096)
                        assert chunk, (result.args, output, prompt)
                        (output if stream is result.stdout else prompt).extend(chunk)
                assert output == preview.stdout
                assert prompt.count(b"[y/N] ") == 1
                if before_reply is not None:
                    before_reply()
                late_stdout, late_stderr = result.communicate(reply, timeout=15)
                assert not late_stdout and b"[y/N]" not in late_stderr
                return result.returncode, late_stderr
            finally:
                if result.poll() is None:
                    result.kill()
                    result.communicate()

        assert b"GNU sed) 4.10" in run("sed", "--version").stdout

        check_setgid_parents(root, cli, run, published_backups)

        for original, expected in zip(BEFORE, AFTER, strict=True):
            for dialect in ([], ["-E"]):
                gnu = run("sed", *dialect, SCRIPT, reply=original)
                assert (gnu.returncode, gnu.stdout, gnu.stderr) == (0, expected, b"")

        regex = "s/old_[a-z][a-z]*[0-9][0-9]*/new_name/g"
        regex_input = b"old_name12345 old_123 old_name\n"
        regex_expected = b"new_name old_123 old_name\n"
        gnu_regex = run("sed", regex, reply=regex_input)
        assert (gnu_regex.returncode, gnu_regex.stdout, gnu_regex.stderr) == (0, regex_expected, b"")

        for processor in ("--streaming", "--no-streaming"):
            put([regex_input, BEFORE[1]])
            sedx_regex = run(cli, "-B", processor, "--no-backup", "--force", regex, *inputs)
            assert sedx_regex.returncode == 0
            expect([regex_expected, BEFORE[1]])
            for dialect in ("-B", "-E"):
                put()
                ordered = [inputs[1], inputs[0], f"{root}/./a.rs"]
                common = (cli, dialect, processor, "--context=0")
                for options in (["--json"], []):
                    dry = run(*common, *options, "--dry-run", SCRIPT, *ordered)
                    assert dry.returncode == 0 and not dry.stderr
                    if options:
                        assert paths(dry.stdout) == list(map(str, ordered[:2]))
                    else:
                        assert 0 <= dry.stdout.find(os.fsencode(inputs[1])) < dry.stdout.find(os.fsencode(inputs[0]))
                    expect(BEFORE)
                before_decline = run(cli, "backup", "list")
                decline = run(*common, "--json", "-i", SCRIPT, *ordered, reply=b"n\n")
                assert decline.returncode == 0 and paths(decline.stdout) == list(map(str, ordered[:2]))
                assert decline.stderr.count(b"[y/N]") == 1 and b"cancelled" in decline.stderr
                assert run(cli, "backup", "list").stdout == before_decline.stdout
                expect(BEFORE)
                apply = run(*common, "--json", "-i", SCRIPT, *ordered, reply=b"y\n")
                assert apply.returncode == 0 and apply.stdout == decline.stdout
                assert apply.stderr.count(b"[y/N]") == 1
                expect(AFTER)
                history = run(cli, "backup", "list")
                assert history.returncode == 0 and history.stdout.strip()
                assert run(cli, "rollback").returncode == 0
                expect(BEFORE)
            print(f"{processor}: BRE/ERE preview, text/JSON order, duplicate, confirmation, backup, rollback")

            common = (cli, "-B", processor, "--context=0")
            put([b"A\n", b"B\n"])
            prints = "p;P;=;F"
            gnu = run("sed", "-s", "-n", prints, *inputs)
            expected = [[label, label, "1", str(path)]
                        for label, path in zip(("A", "B"), inputs, strict=True)]
            gnu_prints = "\n".join(item for group in expected for item in group) + "\n"
            assert (gnu.returncode, gnu.stdout) == (0, gnu_prints.encode())
            sedx = run(*common, "--dry-run", "--json", "-n", prints, *inputs)
            assert sedx.returncode == 0
            assert [entry["printed_lines"] for entry in json.loads(sedx.stdout)["files"]] == expected
            expect([b"A\n", b"B\n"])

            put()
            missing = root / "missing"
            gnu = run("sed", "-s", SCRIPT, inputs[0], missing, inputs[1])
            assert (gnu.returncode, gnu.stdout) == (2, b"".join(AFTER)) and gnu.stderr
            sedx = run(*common, "--json", "--no-backup", "--force", SCRIPT, inputs[0], missing, inputs[1])
            assert sedx.returncode == (1 if jobs else 2) and os.fsencode(missing) in sedx.stderr
            assert paths(sedx.stdout) == ([] if jobs else list(map(str, inputs)))
            expect(BEFORE if jobs else AFTER)
            print(f"{processor}: missing operand GNU=2, SedX={sedx.returncode}")

            put()
            invalid_script = "s/[z-a]/X/"
            gnu_bad = run("sed", invalid_script, *inputs)
            assert (gnu_bad.returncode, gnu_bad.stdout) == (1, b"") and gnu_bad.stderr
            invalid = run(*common, "--json", invalid_script, *inputs)
            assert invalid.returncode == 1 and invalid.stderr and paths(invalid.stdout) == []
            expect(BEFORE)
            backup_entries = set(backup.rglob("*"))
            bad_backup = run(*common, "--json", "--backup-dir", inputs[0], SCRIPT, *inputs)
            assert bad_backup.returncode == 1, bad_backup
            assert b"Expected a directory" in bad_backup.stderr, bad_backup
            assert os.fsencode(inputs[0]) in bad_backup.stderr, bad_backup
            assert json.loads(bad_backup.stdout) == {"expression": SCRIPT, "files": []}, bad_backup
            expect(BEFORE)
            assert set(backup.rglob("*")) == backup_entries
            if os.geteuid() != 0:
                try:
                    inputs[1].chmod(0)
                    unreadable = run(*common, "--json", SCRIPT, *inputs)
                    assert unreadable.returncode == 1 and unreadable.stderr and paths(unreadable.stdout) == []
                finally:
                    inputs[1].chmod(0o644)
                expect(BEFORE)

            dependent = "2s/old_name/old_name/;$!b;s//new_name/"
            data = [b"keep\nold_name\n", b"old_name\n"]
            expected = [b"keep\nnew_name\n", b"new_name\n"]
            put(data)
            gnu = run("sed", "-s", dependent, *inputs)
            assert (gnu.returncode, gnu.stdout) == (0, b"".join(expected))
            isolated = run("sed", "-s", dependent, inputs[1])
            assert isolated.returncode != 0 and b"no previous regular expression" in isolated.stderr
            sedx = run(cli, "-B", processor, "--no-backup", "--force", dependent, *inputs)
            assert sedx.returncode == 0
            expect(expected)
            symlink = root / "symlink"
            hardlink = root / "hardlink"
            symlink.symlink_to(inputs[0])
            hardlink.hardlink_to(inputs[0])
            backup_entries = set(backup.rglob("*"))
            denied = run(*common, "--json", "--dry-run", SCRIPT, inputs[0], symlink)
            assert denied.returncode == 1, denied
            assert b"Cannot open input: " + os.fsencode(symlink) in denied.stderr, denied
            assert json.loads(denied.stdout) == {"expression": SCRIPT, "files": []}, denied
            expect(expected)
            assert symlink.readlink() == inputs[0]
            assert set(backup.rglob("*")) == backup_entries
            allowed = run(*common, "--json", "--dry-run", SCRIPT, inputs[0], hardlink)
            assert allowed.returncode == 0 and paths(allowed.stdout) == list(map(str, (inputs[0], hardlink)))
            expect(expected)
            assert hardlink.read_bytes() == expected[0]
            symlink.unlink()
            hardlink.unlink()
            print(f"{processor}: invalid expression, failed backup, regex history, print order, link policy")

            put()
            previous_backups = published_backups()
            code, err = interactive(common, inputs, b"n\n")
            assert code == 0 and b"Operation cancelled" in err
            expect(BEFORE)
            assert published_backups() == previous_backups

            code, err = interactive(common, inputs, b"y\n", options=("--backup-dir", inputs[0]))
            assert code == 1 and b"Expected a directory" in err and os.fsencode(inputs[0]) in err
            expect(BEFORE)
            assert published_backups() == previous_backups

            external_edit = b"keep\nalt_name"
            code, err = interactive(
                common, inputs, b"y\n", before_reply=lambda: inputs[1].write_bytes(external_edit)
            )
            assert code == 1 and b"changed after preview" in err and os.fsencode(inputs[1]) in err
            expect([BEFORE[0], external_edit])
            assert published_backups() == previous_backups

            put()
            code, err = interactive(common, inputs, b"y\n", before_reply=inputs[1].unlink)
            assert code == 1 and b"Input file disappeared" in err and os.fsencode(inputs[1]) in err
            assert inputs[0].read_bytes() == BEFORE[0] and not inputs[1].exists()
            assert published_backups() == previous_backups
            put()
            replacement = root / "replacement"
            replacement.write_bytes(BEFORE[1])
            code, err = interactive(
                common, inputs, b"y\n", before_reply=lambda: replacement.replace(inputs[1])
            )
            assert code == 1 and b"changed after preview" in err
            expect(BEFORE)
            assert published_backups() == previous_backups

            put()
            code, err = interactive(
                common, inputs, b"y\n",
                before_reply=lambda: next(root.rglob(".sedx-rewrite-*/*")).unlink(),
            )
            assert code == 1 and b"Cannot reopen prepared data" in err
            expect(BEFORE)
            assert published_backups() == previous_backups
            assert not list(root.rglob(".sedx-rewrite-*"))
            print(f"{processor}: JSON before prompt reply; decline, backup failure, changed and missing input")

        last = root / "last.rs"
        last.write_bytes(BEFORE[0])
        for processor in ("--streaming", "--no-streaming"):
            if os.geteuid() != 0:
                put()
                previous_backups = published_backups()
                path = inputs[1].parent
                original_mode = path.stat().st_mode & 0o777
                try:
                    code, err = interactive(
                        (cli, "-B", processor), [*inputs, last], b"y\n",
                        before_reply=lambda: path.chmod(0o555),
                    )
                    assert code == 1 and b"Permission denied" in err
                    expect([AFTER[0], BEFORE[1]])
                    assert last.read_bytes() == BEFORE[0]
                finally:
                    path.chmod(original_mode)
                # Revoking write access to the parent can leave an empty scratch directory.
                for scratch in path.glob(".sedx-rewrite-*"):
                    scratch.rmdir()
                manifest, = published_backups() - previous_backups
                assert b"sedx rollback " + os.fsencode(manifest.parent.name) in err
                assert all(os.fsencode(file) in err for file in (*inputs, last))
                assert run(cli, "rollback", manifest.parent.name).returncode == 0
                expect(BEFORE)
                print(f"{processor}: second write fails, third untouched, rollback restores originals")

            put()
            alias = root / "alias.rs"
            alias.hardlink_to(inputs[0])
            untouched = root / "untouched.rs"
            untouched.hardlink_to(inputs[0])
            inode = untouched.stat().st_ino
            previous_backups = published_backups()
            side = root / "side"
            side.write_bytes(b"keep\n")
            script = SCRIPT + f"\nw {side}" if jobs else SCRIPT
            code, err = interactive(
                (cli, "-B", processor), [inputs[0], alias, last], b"y\n",
                script=script,
            )
            assert code == 0 and b"changed after preview" not in err, (code, err)
            assert inputs[0].read_bytes() == alias.read_bytes() == last.read_bytes() == AFTER[0]
            assert untouched.read_bytes() == BEFORE[0] and untouched.stat().st_ino == inode
            assert len({path.stat().st_ino for path in (inputs[0], alias, untouched)}) == 3
            if jobs:
                assert side.read_bytes() == AFTER[0] * 3
            manifest, = published_backups() - previous_backups
            assert run(cli, "rollback", manifest.parent.name).returncode == 0
            assert inputs[0].read_bytes() == alias.read_bytes() == last.read_bytes() == BEFORE[0]
            assert untouched.read_bytes() == BEFORE[0] and untouched.stat().st_ino == inode
            alias.unlink()
            untouched.unlink()
            print(f"{processor}: distinct hard-link operands, untouched alias, rollback")

        def fd_limit(limit):
            def lower():
                resource.setrlimit(resource.RLIMIT_NOFILE, (limit, limit))
            return lower

        for count in (40, 1000):
            directories = [root / f"batch-{count}-{i}" for i in range(40)]
            for directory in directories:
                directory.mkdir()
            many = [directories[i % len(directories)] / f"many-{i}" for i in range(count)]
            data = [b"old_name old_name\n" if count == 40 or i % 10 else b"old_name keep\n" * 2048
                    for i in range(count)]
            data[-1] = BEFORE[1]
            if count == 1000:
                data[1] = b"unchanged\n"

            def expect_many(expected):
                assert [path.read_bytes() for path in many] == expected

            for path, contents in zip(many, data, strict=True):
                path.write_bytes(contents)
            transformed = [contents.replace(b"old_name", b"new_name") for contents in data]
            gnu = run("sed", "-s", SCRIPT, *many)
            assert (gnu.returncode, gnu.stdout, gnu.stderr) == (0, b"".join(transformed), b"")
            for processor in ("--streaming", "--no-streaming"):
                common = (cli, "-B", processor, "--json")
                limit = dict(preexec_fn=fd_limit(64))
                operands = [*many, f"{many[0].parent}/./{many[0].name}"]
                preview = run(*common, "--dry-run", SCRIPT, *operands, **limit)
                assert preview.returncode == 0 and not preview.stderr
                assert paths(preview.stdout) == list(map(str, many))
                expect_many(data)
                previous_backups = published_backups()
                result = run(*common, SCRIPT, *operands, **limit)
                assert (result.returncode, result.stdout, result.stderr) == (0, preview.stdout, b"")
                expect_many(transformed)
                manifest, = published_backups() - previous_backups
                restored = run(cli, "rollback", manifest.parent.name, **limit)
                assert restored.returncode == 0, restored.stderr
                expect_many(data)
                assert not list(root.rglob(".sedx-rewrite-*"))
                print(f"{processor}: RLIMIT_NOFILE=64, {count} files, preview/apply/rollback")

        tiny_limit = run(cli, "-B", "--json", SCRIPT, *many[:1], preexec_fn=fd_limit(14))
        assert tiny_limit.returncode == 1 and b"open descriptors" in tiny_limit.stderr
        assert paths(tiny_limit.stdout) == []
        assert many[0].read_bytes() == data[0]

        for processor in ("--streaming", "--no-streaming"):
            common = (cli, "-B", processor, "--json", "-n")
            selected = "s/old_name/new_name/gp"
            result = run(*common, "--dry-run", selected, *many[:40], preexec_fn=fd_limit(64))
            assert result.returncode == 0 and paths(result.stdout) == list(map(str, many[:40]))
            assert not result.stderr


def check_rewrite_sync(target):
    with tempfile.TemporaryDirectory(prefix="sedx-rewrite-sync-") as directory:
        root = Path(directory).resolve()
        source = root / "sync.c"
        shim = root / "sync.so"
        # Inject a concurrent write at the prepared file's sync boundary.
        source.write_text(r"""
#include <dlfcn.h>
#include <errno.h>
#include <fcntl.h>
#include <limits.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <unistd.h>

int fsync(int fd) {
    int (*real_sync)(int) = dlsym(RTLD_NEXT, "fsync");
    char fd_path[64], file_path[PATH_MAX];
    snprintf(fd_path, sizeof(fd_path), "/proc/self/fd/%d", fd);
    ssize_t len = readlink(fd_path, file_path, sizeof(file_path) - 1);
    if (len < 0)
        return real_sync(fd);
    file_path[len] = '\0';
    const char *name = strrchr(file_path, '/');
    if (!name || strncmp(name, "/.sedx-scratch-", sizeof("/.sedx-scratch-") - 1))
        return real_sync(fd);

    const char *write_path = getenv("SEDX_TEST_SYNC_WRITE");
    if (!write_path) {
        errno = EIO;
        return -1;
    }
    int input = open(write_path, O_WRONLY);
    if (input < 0 || pwrite(input, "cc", 2, 0) != 2 || close(input) != 0)
        _exit(125);
    return real_sync(fd);
}
""", encoding="ascii")
        subprocess.run(["cc", "-shared", "-fPIC", "-o", shim, source, "-ldl"],
                       check=True, timeout=30)
        for processor in ("--streaming", "--no-streaming"):
            for backup in (False, True):
                for action in ("named", "alias", "sync-error", "normal"):
                    with tempfile.TemporaryDirectory(dir=root) as fixture:
                        case = Path(fixture)
                        named, alias = case / "f", case / "alias"
                        named.write_bytes(b"aa\nbb\n")
                        alias.hardlink_to(named)
                        inode = named.stat().st_ino
                        env = dict(os.environ, LC_ALL="C", TMPDIR=fixture,
                                   SEDX_HOME=str(case / "home"))
                        if action != "normal":
                            env["LD_PRELOAD"] = str(shim)
                        if action == "named":
                            env["SEDX_TEST_SYNC_WRITE"] = str(named)
                        if action == "alias":
                            env["SEDX_TEST_SYNC_WRITE"] = str(alias)
                        options = ("-i",) if backup else ("--no-backup", "--force")
                        result = subprocess.run(
                            [target / "sedx", "-B", processor, *options, "s/a/b/", named],
                            input=b"y\n" if backup else None, env=env,
                            capture_output=True, timeout=30,
                        )
                        if action == "normal":
                            assert (result.returncode, result.stderr) == (0, b""), result
                            assert named.read_bytes() == b"ba\nbb\n"
                            assert named.stat().st_ino != inode
                            assert alias.read_bytes() == b"aa\nbb\n"
                        else:
                            if action == "sync-error":
                                diagnostic, expected = b"Cannot sync prepared rewrite", b"aa\nbb\n"
                            else:
                                diagnostic, expected = b"changed after preview", b"cc\nbb\n"
                            assert result.returncode == 1 and diagnostic in result.stderr, result
                            assert named.read_bytes() == alias.read_bytes() == expected
                            assert named.stat().st_ino == inode
                        assert alias.stat().st_ino == inode
                        assert not list(case.rglob(".sedx-rewrite-*"))
        print("Rewrite sync: concurrent writes, sync failure, and success in both processors with/without backup")


def check_matrix(target):
    cli = target / "sedx"
    with tempfile.TemporaryDirectory(prefix="sedx-jobs-matrix-") as directory:
        root = Path(directory).resolve()
        env = dict(os.environ, LC_ALL="C", SEDX_HOME=str(root / "home"), TMPDIR=str(root))
        inputs = [root / name for name in ("slow", "fast", "unchanged")]
        original = [BEFORE[0] * 12000, BEFORE[1], b"unchanged\n"]

        def run(*args, reply=None):
            return subprocess.run([cli, *args], input=reply, env=env, capture_output=True, timeout=30)

        def fresh():
            for path, data in zip(inputs, original, strict=True):
                path.write_bytes(data)

        fresh()
        for value in ("0", "-1", "x", "2.5", str(2**128)):
            invalid = run("--jobs", value, "-B", SCRIPT, *inputs)
            assert invalid.returncode == 2 and b"--jobs" in invalid.stderr
        assert run("--jobs").returncode == 2
        jobs_options = [(), *(("--jobs", str(count)) for count in (1, 2, 4, 8))]
        for dialect in ("-B", "-E"):
            gnu_flags = [] if dialect == "-B" else ["-E"]
            expected = []
            for source in original:
                gnu = subprocess.run(["sed", *gnu_flags, SCRIPT], input=source, env=env,
                                     capture_output=True, check=True, timeout=10)
                expected.append(gnu.stdout)
            for processor in ((), ("--streaming",), ("--no-streaming",)):
                common = (dialect, *processor, "--context=0")
                for order in (inputs, inputs[::-1]):
                    operands = (*order, order[0])
                    for report in ((), ("--json",)):
                        reports = []
                        for option in jobs_options:
                            fresh()
                            result = run(*common, *option, *report, "-i", SCRIPT, *operands, reply=b"n\n")
                            assert result.returncode == 0, result.stderr
                            reports.append((result.stdout, result.stderr))
                            assert [path.read_bytes() for path in inputs] == original
                            applied = run(*common, *option, *report, "--no-backup", "--force", SCRIPT, *operands)
                            assert applied.returncode == 0, applied.stderr
                            assert [path.read_bytes() for path in inputs] == expected
                        assert all(report == reports[0] for report in reports)

        fresh()
        for option in jobs_options[1:]:
            first, second = root / "missing-first", root / "missing-second"
            rejected = run("-B", *option, "--json", SCRIPT, inputs[0], first, second)
            assert rejected.returncode == 1 and os.fsencode(first) in rejected.stderr
            assert os.fsencode(second) not in rejected.stderr
            assert json.loads(rejected.stdout)["files"] == []
            assert [path.read_bytes() for path in inputs] == original

        if os.geteuid() != 0:
            try:
                for path in inputs[1:]:
                    path.chmod(0)
                rejected = run("-B", "--jobs", "8", "--json", SCRIPT, *inputs)
                assert rejected.returncode == 1 and os.fsencode(inputs[1]) in rejected.stderr
                assert os.fsencode(inputs[2]) not in rejected.stderr
                assert json.loads(rejected.stdout)["files"] == []
            finally:
                for path in inputs[1:]:
                    path.chmod(0o644)
            assert [path.read_bytes() for path in inputs] == original

        script_file = root / "second.sed"
        script_file.write_text("s/new_name/final_name/gp\n")
        for processor in ((), ("--streaming",), ("--no-streaming",)):
            common = ("-B", *processor, "--dry-run", "--json", "-e", SCRIPT, "-f", script_file)
            sequential = run(*common, *inputs)
            parallel = run("--jobs", "8", *common, *inputs)
            assert (parallel.returncode, parallel.stdout, parallel.stderr) == (0, sequential.stdout, b"")
            files = json.loads(parallel.stdout)["files"]
            assert files[0]["printed_lines"] == ["final_name final_name"] * 12000
            assert files[1]["printed_lines"] == ["final_name"]
            assert files[2]["printed_lines"] == []

        # A file-writing command always uses the sequential route. The
        # destination must contain one copy per input, in operand order.
        output = root / "effect"
        selected = inputs[:2]
        script = f"w {output}"
        result = run("-B", "--jobs", "8", "--no-backup", "--force", script, *selected)
        assert result.returncode == 0, result.stderr
        assert output.read_bytes() == original[0] + original[1]
        sentinel = b"existing output"
        output.write_bytes(sentinel)
        failed = run("-B", "--jobs", "8", "--json", script, selected[0], root / "missing")
        assert failed.returncode == 1 and json.loads(failed.stdout)["files"] == []
        assert output.read_bytes() == sentinel
        baseline = run("-B", SCRIPT, reply=original[0])
        parallel = run("-B", "--jobs", "8", SCRIPT, reply=original[0])
        assert (baseline.returncode, baseline.stdout, baseline.stderr) == (
            parallel.returncode, parallel.stdout, parallel.stderr,
        )
        assert not list(root.rglob(".sedx-rewrite-*"))
        print("CLI jobs 1/2/4/8: auto/memory/streaming, GNU BRE/ERE, text/JSON, order, effects, and validation")


def check_source_tree(target):
    cli = target / "sedx"
    source = Path(__file__).resolve().parents[1] / "src"
    script = "s/pattern/search_pattern/g"
    with tempfile.TemporaryDirectory(prefix="sedx-source-tree-") as directory:
        root = Path(directory).resolve()
        tree = root / "src"
        shutil.copytree(source, tree)
        files = sorted(tree.rglob("*.rs"))
        env = dict(os.environ, LC_ALL="C", SEDX_HOME=str(root / "home"), TMPDIR=str(root))
        backups = root / "home" / ".sedx" / "backups"

        def run(*command, reply=None):
            return subprocess.run(command, env=env, input=reply, capture_output=True,
                                  check=True, timeout=120).stdout

        def state():
            return [(file.read_bytes(), file.stat().st_mode) for file in files]

        before = state()
        expected = [(run("sed", script, reply=data), mode) for data, mode in before]
        changed = [file for file, old, new in zip(files, before, expected, strict=True) if old != new]
        assert changed
        common = ("-B", "--json", "--context=0")
        for processor in ((), ("--streaming",), ("--no-streaming",)):
            previous = set(backups.glob("*/operation.json"))
            baseline = run(cli, *common, *processor, "--dry-run", script, *files)
            parallel = (cli, *common, *processor, "--jobs", "4")
            assert run(*parallel, "--dry-run", script, *files) == baseline
            assert run(*parallel, "-i", script, *files, reply=b"n\n") == baseline
            assert state() == before
            assert set(backups.glob("*/operation.json")) == previous
            assert run(*parallel, "-i", script, *files, reply=b"y\n") == baseline
            assert state() == expected
            manifest, = set(backups.glob("*/operation.json")) - previous
            operation = json.loads(manifest.read_text())
            assert operation["format_version"] == 2
            assert [entry["original_path"] for entry in operation["files"]] == list(map(str, changed))
            assert all(entry["codec"] == "zstd" for entry in operation["files"])
            run(cli, "rollback", operation["id"])
            assert state() == before
        assert not list(tree.rglob(".sedx-rewrite-*"))
        print(f"Source tree: {len(files)} Rust files, {len(changed)} changed, GNU bytes and zstd rollback")


def check_preparation_errors(target):
    with tempfile.TemporaryDirectory(prefix="sedx-preparation-errors-") as directory:
        root = Path(directory)
        env = dict(os.environ, LC_ALL="C", SEDX_HOME=str(root / "home"), TMPDIR=str(root))
        cli = target / "sedx"
        unreadable = root / "unreadable"
        valid = root / "valid"
        invalid = root / "utf16"
        for path in (unreadable, valid):
            path.write_bytes(b"x\n")
        unreadable.chmod(0)
        invalid.write_bytes(b"\xff\xfex\0\n\0")
        missing = root / "missing"
        folder = root / "folder"
        folder.mkdir()
        link = root / "symlink"
        link.symlink_to(valid)
        side = root / "side"
        sentinel = b"keep\n"
        side.write_bytes(sentinel)

        def fail(*args, dialect=("-B",)):
            result = subprocess.run([cli, *dialect, "--json", *args], env=env,
                                    capture_output=True, timeout=15)
            assert result.returncode == 1, (args, result.stderr)
            assert json.loads(result.stdout)["files"] == [], (args, result.stdout)
            assert valid.read_bytes() == b"x\n"
            assert side.read_bytes() == sentinel
            assert not list(root.rglob(".sedx-rewrite-*"))
            assert not list(root.rglob("operation.json"))
            return result.stderr

        processors = ((), ("--streaming",), ("--no-streaming",))
        for jobs in (1, 2, 4, 8):
            for mode in processors:
                options = ("--jobs", str(jobs), *mode)
                for later in (missing, folder, link):
                    first_files = (invalid,) if os.geteuid() == 0 else (unreadable, invalid)
                    for first in first_files:
                        for pair in ((first, later), (later, first)):
                            dialect = () if first == invalid else ("-B",)
                            error = fail(*options, "s/x/y/", *pair, valid, dialect=dialect)
                            assert os.fsencode(pair[0]) in error, (pair, error)

        if os.geteuid() != 0:
            protected = root / "protected"
            protected.mkdir()
            first = protected / "first"
            first.write_bytes(b"x\n")
            protected.chmod(0o555)
            scripts = (
                "s/x/y/", "1s/x/y/", "s/x/y/;p",
                f"s/x/y/\nw {side}", f"s/x/y/\nW {side}",
                f"s/x/y/\n1{{\nW {side}\n}}",
            )
            try:
                for dialect in (("-B",), ("-E",)):
                    for jobs in (1, 2, 4, 8):
                        for mode in processors:
                            for script in scripts:
                                options = ("--jobs", str(jobs), *mode, "--no-backup", "--force", script)
                                for bad in (missing, folder, link):
                                    for pair in ((first, bad), (bad, first)):
                                        # A writable prefix would actually execute the write.
                                        error = fail(*options, valid, *pair, dialect=dialect)
                                        assert os.fsencode(pair[0]) in error, (pair, error)
                                        assert os.fsencode(pair[1]) not in error, (pair, error)
                assert first.read_bytes() == b"x\n"
            finally:
                protected.chmod(0o755)

        first = root / "write-first"
        for sed_flags, dialect in (((), "-B"), (("-E",), "-E")):
            for command in (f"w {side}", f"W {side}", f"1{{\nW {side}\n}}"):
                expression = f"s/x/y/\n{command}"
                first.write_bytes(b"x first\n")
                valid.write_bytes(b"x\n")
                reference = subprocess.run(
                    ["sed", *sed_flags, "-s", expression, first, valid],
                    env=env, capture_output=True, check=True, timeout=15,
                )
                assert reference.stdout == side.read_bytes() == b"y first\ny\n"
                for mode in processors:
                    for jobs in (1, 2, 4, 8):
                        first.write_bytes(b"x first\n")
                        valid.write_bytes(b"x\n")
                        side.write_bytes(sentinel)
                        result = subprocess.run(
                            [cli, dialect, "--jobs", str(jobs), *mode, "--json",
                             "--no-backup", "--force", expression, first, valid],
                            env=env, capture_output=True, timeout=15,
                        )
                        assert result.returncode == 0 and not result.stderr, result.stderr
                        assert len(json.loads(result.stdout)["files"]) == 2
                        assert first.read_bytes() + valid.read_bytes() == reference.stdout
                        assert side.read_bytes() == reference.stdout
        valid.write_bytes(b"x\n")
        side.write_bytes(sentinel)

        script = root / "script.sed"
        for jobs in (1, 8):
            options = ("--jobs", str(jobs))
            script.unlink(missing_ok=True)
            assert b"Failed to read script file" in fail(*options, "-f", script, valid)
            script.write_bytes(b"\xff")
            assert b"Failed to read script file" in fail(*options, "-f", script, valid)
            if os.geteuid() != 0:
                script.write_bytes(b"s/x/y/")
                script.chmod(0)
                assert b"Failed to read script file" in fail(*options, "-f", script, valid)
            assert b"Failed to parse expression" in fail(*options, "s/x", valid)

        config = root / "home/.sedx/config.toml"
        config.parent.mkdir(parents=True, exist_ok=True)
        config.write_text("[processing\n")
        for jobs in (1, 8):
            assert b"config.toml" in fail("--jobs", str(jobs), "s/x/y/", valid)
        print("Preparation errors: first invalid operand, one JSON on script and config errors")


def check_staged_script_outputs(target):
    with tempfile.TemporaryDirectory(prefix="sedx-staged-outputs-") as directory:
        root = Path(directory).resolve()
        (root / "tmp").mkdir()
        protected = root / "protected"
        protected.mkdir()
        (protected / "second").write_bytes(b"x\n")
        protected.chmod(0o555)
        (root / "folder").mkdir()
        (root / "link").symlink_to("first")
        env = dict(os.environ, LC_ALL="C", SEDX_HOME=str(root / "home"), TMPDIR=str(root / "tmp"))
        cli = target / "sedx"

        def run(*args, reply=None):
            return subprocess.run(args, cwd=root, env=env, input=reply,
                                  capture_output=True, timeout=15)

        def assert_inputs_untouched():
            assert (root / "first").read_bytes() == b"x\n"
            assert (protected / "second").read_bytes() == b"x\n"
            assert (root / "side").read_bytes() == b"keep\n"
            assert not (protected / "side").exists()
            assert not list((root / "tmp").iterdir())
            assert not list(root.rglob(".sedx-rewrite-*"))

        def check_failure(result, path):
            assert result.returncode == 1, result
            assert json.loads(result.stdout)["files"] == [], result
            assert os.fsencode(path) in result.stderr, result
            assert_inputs_untouched()
            return result.stderr

        try:
            for dialect, flags in (("-B", ()), ("-E", ("-E",))):
                for command in ("w {path}", "W {path}", "1{{\nW {path}\n}}"):
                    for mode in ((), ("--streaming",), ("--no-streaming",)):
                        for jobs in (1, 2, 4, 8):
                            (root / "first").write_bytes(b"x\n")
                            (root / "side").write_bytes(b"keep\n")
                            opts = (cli, dialect, *mode, "--jobs", str(jobs), "--json", "--no-backup", "--force")
                            script = "s/x/y/\n" + command.format(path="side")
                            bad_output = "s/x/y/\n" + command.format(path="protected/side")
                            if os.geteuid() != 0:
                                for bad in ("missing", "folder", "link"):
                                    early = check_failure(
                                        run(*opts, bad_output, "first", bad), "protected/side",
                                    )
                                    assert b"Permission denied" in early and os.fsencode(bad) not in early, early
                                    check_failure(run(*opts, bad_output, bad, "first"), bad)
                                check_failure(run(*opts, script, "first", "protected/second"),
                                              "protected/second")
                            cancelled = run(*opts, "--interactive", script, "first", reply=b"n\n")
                            assert cancelled.returncode == 0 and b"cancelled" in cancelled.stderr, cancelled
                            assert len(json.loads(cancelled.stdout)["files"]) == 1
                            assert_inputs_untouched()
                            gnu = run("sed", *flags, "-s", script, "first")
                            assert gnu.returncode == 0 and gnu.stdout == b"y\n", gnu
                            expected_side = (root / "side").read_bytes()
                            (root / "side").write_bytes(b"keep\n")
                            accepted = run(*opts, "--interactive", script, "first", reply=b"y\n")
                            assert accepted.returncode == 0, accepted
                            assert len(json.loads(accepted.stdout)["files"]) == 1
                            assert (root / "first").read_bytes() == gnu.stdout
                            assert (root / "side").read_bytes() == expected_side == b"y\n"

            # A large first record makes stdio flush before the script reads its own output.
            data = b"x" * 10_000 + b"\nlast"
            for script in (
                "1w side\n1r alias", "1R side\n1w side", "1w side\n1R side",
                "2w side\n2s/last/final/\n2w alias",
            ):
                (root / "side").write_bytes(b"keep\n")
                alias = root / "alias"
                alias.unlink(missing_ok=True)
                os.link(root / "side", alias)
                (root / "first").write_bytes(data)
                reference = run("sed", "-s", script, "first")
                assert reference.returncode == 0, reference
                expected_side = (root / "side").read_bytes()
                (root / "side").write_bytes(b"keep\n")
                result = run(cli, "-B", "--jobs", "8", "--force", "--no-backup", script, "first")
                assert result.returncode == 0, result
                assert (root / "first").read_bytes() == reference.stdout, script
                assert alias.read_bytes() == (root / "side").read_bytes() == expected_side, script

            (root / "side").unlink()
            (root / "first").write_bytes(b"x\n")
            def check_changed_output(opts, script, change, diagnostic_text):
                pending = subprocess.Popen(
                    [*opts, "--interactive", script, "first"],
                    cwd=root, env=env, stdin=subprocess.PIPE, stdout=subprocess.PIPE,
                    stderr=subprocess.PIPE,
                )
                try:
                    prompt = bytearray()
                    deadline = time.monotonic() + 10
                    while not prompt.endswith(b"[y/N] "):
                        ready, _, _ = select.select(
                            [pending.stderr], [], [], max(0, deadline - time.monotonic())
                        )
                        assert ready, prompt
                        chunk = os.read(pending.stderr.fileno(), 4096)
                        assert chunk, prompt
                        prompt.extend(chunk)
                    change()
                    expected_side = (root / "side").read_bytes()
                    report, diagnostic = pending.communicate(b"y\n", timeout=15)
                    assert pending.returncode == 1, (script, opts, diagnostic)
                    assert diagnostic_text in diagnostic and b"side" in diagnostic, diagnostic
                    assert len(json.loads(report)["files"]) == 1
                    assert (root / "first").read_bytes() == b"x\n"
                    assert (root / "side").read_bytes() == expected_side
                    assert not list((root / "home").rglob("operation.json"))
                    assert not list((root / "tmp").iterdir())
                    assert not list(root.rglob(".sedx-rewrite-*"))
                finally:
                    if pending.poll() is None:
                        pending.kill()
                        pending.communicate()

            side = root / "side"

            def appear():
                assert not side.exists()
                side.write_bytes(b"new destination\n")

            def edit_in_place():
                before = side.stat()
                side.write_bytes(b"edit\n")
                # Keep size and mtime identical. Linux ctime still records the edit.
                os.utime(side, ns=(before.st_atime_ns, before.st_mtime_ns))
                after = side.stat()
                assert after.st_ino == before.st_ino
                assert after.st_size == before.st_size
                assert after.st_mtime_ns == before.st_mtime_ns

            def replace():
                replacement = root / "replacement"
                replacement.write_bytes(b"new inode\n")
                replacement.replace(side)

            check_changed_output(
                (cli, "-B", "--jobs", "8", "--json"),
                "s/x/y/\nw side", appear, b"appeared",
            )
            for dialect in ("-B", "-E"):
                for command in ("w side", "W side", "1{\nW side\n}"):
                    for mode in ((), ("--streaming",), ("--no-streaming",)):
                        for jobs in (1, 2, 4, 8):
                            opts = (cli, dialect, *mode, "--jobs", str(jobs), "--json")
                            for script in (command, "s/x/y/\n" + command):
                                for change in (edit_in_place, replace):
                                    side.write_bytes(b"keep\n")
                                    check_changed_output(opts, script, change, b"changed")

            (root / "side").write_bytes(b"keep\n")
            side_only = run(cli, "-B", "--jobs", "1", "--interactive", "--json",
                            "w side", "first", reply=b"n\n")
            assert side_only.returncode == 0 and b"cancelled" in side_only.stderr, side_only
            assert (root / "side").read_bytes() == b"keep\n"
            assert not list((root / "tmp").iterdir())
        finally:
            protected.chmod(0o755)
        print("Script outputs: operand order, preparation failure, decline/accept, destination snapshots, one JSON and GNU sed bytes")


@contextmanager
def at_jobs_prompt(args, root, env):
    child = subprocess.Popen(
        args, cwd=root, env=env, stdin=subprocess.PIPE, stdout=subprocess.PIPE,
        stderr=subprocess.PIPE,
    )
    try:
        prompt = bytearray()
        deadline = time.monotonic() + 10
        while not prompt.endswith(b"[y/N] "):
            assert select.select([child.stderr], [], [], max(0, deadline - time.monotonic()))[0], prompt
            chunk = os.read(child.stderr.fileno(), 4096)
            assert chunk, prompt
            prompt.extend(chunk)
        yield child
    finally:
        if child.poll() is None:
            child.kill()
            child.communicate()


def check_new_output_parents_and_late_errors(target):
    cli = target / "sedx"
    for dialect, gnu_flags in (("-B", ()), ("-E", ("-E",))):
        for mode in ((), ("--streaming",), ("--no-streaming",)):
            for jobs in (1, 2, 4, 8):
                args = [cli, dialect, *mode, "--jobs", str(jobs), "--json", "--interactive"]
                for command in ("w {path}", "W {path}", "1{{\nW {path}\n}}"):
                    for transform in ("", "s/x/y/\n"):
                        script = transform + command.format(path="box/side")
                        for change in ("replace", "remove", "symlink", "accept"):
                            with tempfile.TemporaryDirectory(prefix="sedx-output-parent-") as directory:
                                root = Path(directory).resolve()
                                (root / "box").mkdir()
                                (root / "tmp").mkdir()
                                first = root / "first"
                                first.write_bytes(b"x\n")
                                env = dict(os.environ, LC_ALL="C", SEDX_HOME=str(root / "home"),
                                           TMPDIR=str(root / "tmp"))
                                if change == "accept":
                                    reference = subprocess.run(
                                        ["sed", *gnu_flags, "-s", script, "first"],
                                        cwd=root, env=env, capture_output=True, timeout=10,
                                        check=True,
                                    )
                                    expected = b"y\n" if transform else b"x\n"
                                    assert reference.stdout == (root / "box/side").read_bytes() == expected
                                    (root / "box/side").unlink()
                                with at_jobs_prompt([*args, script, "first"], root, env) as child:
                                    if change != "accept":
                                        (root / "box").rename(root / "original")
                                    if change == "replace":
                                        (root / "box").mkdir()
                                    elif change == "symlink":
                                        (root / "box").symlink_to("original", target_is_directory=True)
                                    report, diagnostic = child.communicate(b"y\n", timeout=10)
                                files = json.loads(report)["files"]
                                assert len(files) == 1 and bool(files[0]["changes"]) == bool(transform), report
                                assert not list((root / "tmp").iterdir())
                                assert not list(root.rglob(".sedx-rewrite-*"))
                                if change == "accept":
                                    assert child.returncode == 0, diagnostic
                                    assert first.read_bytes() == (root / "box/side").read_bytes() == expected
                                else:
                                    assert child.returncode == 1 and b"box" in diagnostic, diagnostic
                                    assert first.read_bytes() == b"x\n"
                                    assert not (root / "box/side").exists()
                                    assert not (root / "original/side").exists()
                                    assert not list((root / "home").rglob("operation.json"))

                for command in ("w", "W"):
                    with tempfile.TemporaryDirectory(prefix="sedx-late-output-") as directory:
                        root = Path(directory).resolve()
                        store = root / "backup's store"
                        store.mkdir()
                        (root / "tmp").mkdir()
                        first, side, tail = (root / name for name in ("first", "side", "tail"))
                        first.write_bytes(b"x\n")
                        side.write_bytes(b"old\n")
                        tail.write_bytes(b"keep\n")
                        env = dict(os.environ, LC_ALL="C", SEDX_HOME=str(root / "home"),
                                   TMPDIR=str(root / "tmp"))
                        script = f"s/x/y/\n{command} side\n{command} tail"
                        backup_args = ["--backup-dir", str(store)]
                        with (store / ".lock").open("wb") as lock:
                            fcntl.flock(lock, fcntl.LOCK_EX)
                            with at_jobs_prompt([*args, *backup_args, script, "first"], root, env) as child:
                                child.stdin.write(b"y\n")
                                child.stdin.flush()
                                deadline = time.monotonic() + 10
                                while child.poll() is None and time.monotonic() < deadline:
                                    if "lock" in Path(f"/proc/{child.pid}/wchan").read_text():
                                        break
                                    time.sleep(0.005)
                                else:
                                    raise AssertionError("SedX did not block on the backup lock")
                                side.write_bytes(b"edit\n")
                                fcntl.flock(lock, fcntl.LOCK_UN)
                                report, diagnostic = child.communicate(timeout=10)
                        assert child.returncode == 1 and len(json.loads(report)["files"]) == 1
                        assert [path.read_bytes() for path in (first, side, tail)] == [b"y\n", b"edit\n", b"keep\n"]
                        assert b"Already applied input edits to:" in diagnostic and b"first" in diagnostic
                        assert b"Cannot publish script output side. Published: []. Untouched: [tail]." in diagnostic
                        match = re.search(rb"Rollback with: (sedx rollback .+)", diagnostic)
                        assert match, diagnostic
                        recovery = shlex.split(os.fsdecode(match[1]))
                        assert recovery[3:] == backup_args and b"Backup ID: " + os.fsencode(recovery[2]) in diagnostic
                        rollback = subprocess.run(
                            [cli, *recovery[1:]], cwd=root,
                            env=env, capture_output=True, timeout=10,
                        )
                        assert rollback.returncode == 0, rollback
                        assert [path.read_bytes() for path in (first, side, tail)] == [b"x\n", b"edit\n", b"keep\n"]
                        assert not list((root / "tmp").iterdir())
                        assert not list(root.rglob(".sedx-rewrite-*"))
    print("New output directories: 288 confirmation cases. Late output failures: 48 cases with rollback")


def check_script_output_paths(target):
    cli = target / "sedx"
    for dialect, gnu_flags in (("-B", ()), ("-E", ("-E",))):
        for mode in ((), ("--streaming",), ("--no-streaming",)):
            for jobs in (1, 2, 4, 8):
                for command in ("w", "W"):
                    for destination, output in (
                        ("box/side/", None),
                        ("box/side/.", None),
                        ("missing/../side", None),
                        ("first/.", None),
                        ("box/../side", "side"),
                        ("link/../side", "nested/side"),
                    ):
                        with tempfile.TemporaryDirectory(prefix="sedx-output-path-") as directory:
                            root = Path(directory).resolve()
                            (root / "box").mkdir()
                            (root / "nested/box").mkdir(parents=True)
                            (root / "link").symlink_to("nested/box", target_is_directory=True)
                            first = root / "first"
                            first.write_bytes(b"x\n")
                            env = dict(os.environ, LC_ALL="C", SEDX_HOME=str(root / "home"))
                            script = f"s/x/y/\n{command} {destination}"
                            reference = subprocess.run(
                                ["sed", *gnu_flags, "-s", script, "first"],
                                cwd=root, env=env, capture_output=True, timeout=10,
                            )
                            if output:
                                assert reference.returncode == 0 and reference.stdout == b"y\n", reference
                                assert (root / output).read_bytes() == reference.stdout
                                (root / output).unlink()
                            else:
                                assert reference.returncode == 4 and not reference.stdout and reference.stderr, reference
                            assert first.read_bytes() == b"x\n"
                            args = [cli, dialect, *mode, "--jobs", str(jobs), "--json",
                                    "--interactive", script, "first"]
                            if output == "side":
                                with at_jobs_prompt(args, root, env) as child:
                                    report, diagnostic = child.communicate(b"y\n", timeout=10)
                                assert child.returncode == 0 and len(json.loads(report)["files"]) == 1, diagnostic
                                assert first.read_bytes() == (root / output).read_bytes() == reference.stdout
                                manifests = list((root / "home").rglob("operation.json"))
                                assert len(manifests) == 1
                                rollback = subprocess.run(
                                    [cli, "rollback", manifests[0].parent.name],
                                    cwd=root, env=env, capture_output=True, timeout=10,
                                )
                                assert rollback.returncode == 0 and first.read_bytes() == b"x\n", rollback
                            else:
                                result = subprocess.run(
                                    args, cwd=root, env=env, input=b"y\n", capture_output=True, timeout=10,
                                )
                                problem = b"without symlinks: link" if output else os.fsencode(destination)
                                assert result.returncode == 1 and problem in result.stderr, result
                                assert b"Apply changes to " not in result.stderr
                                assert json.loads(result.stdout)["files"] == []
                                assert first.read_bytes() == b"x\n"
                                assert not list(root.rglob("side"))
                                assert not list((root / "home").rglob("operation.json"))
    print("Script output paths: 288 GNU reference and SedX checks, including confirmation and rollback")


def check_expanding_replacement(target):
    with tempfile.TemporaryDirectory(prefix="sedx-expanding-") as directory:
        root = Path(directory)
        home = root / "home"
        config = home / ".sedx/config.toml"
        config.parent.mkdir(parents=True)
        config.write_text("[processing]\nmax_memory_mb=16\n")
        env = dict(os.environ, LC_ALL="C", SEDX_HOME=str(home), TMPDIR=str(root))
        cli = target / "sedx"
        inputs = [root / f"input-{i}" for i in range(8)]
        before = b"x" * 8192 + b"\n"
        script = "s/x/" + "y" * 1024 + "/g"
        reference = subprocess.run(["sed", script], input=before, env=env,
                                   capture_output=True, check=True, timeout=15)
        expected = b"y" * (8192 * 1024) + b"\n"
        assert reference.stdout == expected and not reference.stderr

        for mode, megabytes in (((), 150), (("--streaming",), 150), (("--no-streaming",), 220)):
            def limit_memory():
                limit = megabytes * 1024 * 1024
                resource.setrlimit(resource.RLIMIT_AS, (limit, limit))

            for options, final in ((("--dry-run",), before), (("--no-backup", "--force"), expected)):
                baseline = None
                for jobs in ((), ("--jobs", "1"), ("--jobs", "8")):
                    for path in inputs:
                        path.write_bytes(before)
                    result = subprocess.run(
                        [cli, "-B", "--json", "--context=0", *mode, *options, *jobs, script, *inputs],
                        env=env, capture_output=True, preexec_fn=limit_memory, timeout=120,
                    )
                    assert result.returncode == 0, (mode, jobs, result.returncode, result.stderr)
                    if baseline is None:
                        baseline = result.stdout
                        assert len(json.loads(baseline)["files"]) == len(inputs)
                    assert result.stdout == baseline
                    assert all(path.read_bytes() == final for path in inputs)
                    assert not list(root.rglob(".sedx-rewrite-*"))
        print("Expanding replacement: GNU bytes, preview and apply under RLIMIT_AS in all processors")


def check_short_line_memory(target):
    with tempfile.TemporaryDirectory(prefix="sedx-short-lines-") as directory:
        root = Path(directory)
        tmp = root / "tmp"
        tmp.mkdir()
        env = dict(os.environ, LC_ALL="C", SEDX_HOME=str(root / "home"), TMPDIR=str(tmp))
        inputs = [root / f"input-{i}" for i in range(9)]
        before = [b"x\n"] + [b"x\n" * 65536] * 8
        script = "s/x/y/g"
        after = [data.replace(b"x", b"y") for data in before]
        reference = subprocess.run(["sed", script], input=b"".join(before), env=env,
                                   capture_output=True, check=True, timeout=15)
        assert reference.stdout == b"".join(after) and not reference.stderr

        def limit_memory():
            limit = 220 * 1024 * 1024
            resource.setrlimit(resource.RLIMIT_AS, (limit, limit))
            resource.setrlimit(resource.RLIMIT_CORE, (0, 0))

        for mode in ((), ("--no-streaming",), ("--streaming",)):
            for options, final in ((("--dry-run",), before), (("--no-backup", "--force"), after)):
                baseline = None
                for jobs in ((), ("--jobs", "1"), ("--jobs", "2"), ("--jobs", "4"), ("--jobs", "8")):
                    for path, data in zip(inputs, before):
                        path.write_bytes(data)
                    result = subprocess.run(
                        [target / "sedx", "-B", "--json", "--context=0", *mode, *options,
                         *jobs, script, *inputs],
                        env=env, capture_output=True, preexec_fn=limit_memory, timeout=120,
                    )
                    assert result.returncode == 0, (mode, jobs, result.returncode, result.stderr)
                    if baseline is None:
                        baseline = result.stdout
                        assert len(json.loads(baseline)["files"]) == len(inputs)
                    assert result.stdout == baseline
                    assert [path.read_bytes() for path in inputs] == final
                    assert not list(root.rglob(".sedx-rewrite-*"))
                    assert not list(tmp.iterdir())
        print("Short lines: GNU bytes, preview and apply under RLIMIT_AS in all processors")


def check_low_space(target):
    """Run on a new 1 MiB scratch filesystem for each processor."""
    with tempfile.TemporaryDirectory(prefix="sedx-batch-space-") as directory:
        root = Path(directory)
        env = dict(os.environ, LC_ALL="C", SEDX_HOME=str(root / "home"), TMPDIR=str(root))
        inputs = [root / f"parent-{i}" / "input" for i in range(3)]
        data = b"old_name" * 6144 + b"\n"
        for path in inputs:
            path.parent.mkdir()
            path.write_bytes(data)
        for processor in ("--streaming", "--no-streaming"):
            common = [target / "sedx", "-B", processor, "--json", "--jobs", "8"]
            one = subprocess.run([*common, "--dry-run", SCRIPT, inputs[0]],
                                 env=env, capture_output=True, timeout=15)
            assert one.returncode == 0, one.stderr
            result = subprocess.run([*common, SCRIPT, *inputs],
                                    env=env, capture_output=True, timeout=15)
            assert result.returncode == 1, (processor, result.stderr)
            assert json.loads(result.stdout)["files"] == []
            assert b"Insufficient temporary space" in result.stderr
            assert b"bytes available" in result.stderr
            assert all(path.read_bytes() == data for path in inputs)
            assert not list(root.rglob(".sedx-rewrite-*"))
            assert not list(root.rglob("operation.json"))
            print(f"{processor}: cumulative scratch shortage leaves all inputs intact")

        scratch = root / "scratch"
        scratch.mkdir()
        source = root / "source"
        data = b"x" * (300 * 1024) + b"\n"
        source.write_bytes(data)
        (root / "side").write_bytes(b"keep\n")
        result = subprocess.run(
            [target / "sedx", "-B", "--jobs", "8", "--json",
             "w side\nw other\nW third", "source"],
            cwd=root, env=dict(env, TMPDIR=str(scratch)), capture_output=True, timeout=15,
        )
        assert result.returncode == 1 and b"Insufficient temporary space" in result.stderr, result
        assert json.loads(result.stdout)["files"] == []
        assert source.read_bytes() == data and (root / "side").read_bytes() == b"keep\n"
        assert not (root / "other").exists() and not (root / "third").exists()
        assert not list(scratch.iterdir())
        print("Script outputs: shared scratch shortage leaves all destinations intact")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--target", type=Path, default=Path("target/release"))
    parser.add_argument("--low-space-only", action="store_true")
    args = parser.parse_args()
    target = args.target.resolve()
    if args.low_space_only:
        check_low_space(target)
    else:
        check(target, jobs=0)
        check(target, jobs=8)
        check_rewrite_sync(target)
        check_matrix(target)
        check_source_tree(target)
        check_preparation_errors(target)
        check_staged_script_outputs(target)
        check_new_output_parents_and_late_errors(target)
        check_script_output_paths(target)
        check_expanding_replacement(target)
        check_short_line_memory(target)
