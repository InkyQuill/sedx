#!/usr/bin/env python3
"""Verify ordered batch preparation and rollback on Linux scratch files."""
import argparse
import json
import os
from pathlib import Path
import resource
import select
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


def check(target):
    with tempfile.TemporaryDirectory(prefix="sedx-parallel-check-") as directory:
        root = Path(directory).resolve()
        env = dict(os.environ, LC_ALL="C", SEDX_HOME=str(root / "home"), TMPDIR=str(root))
        inputs = [root / "a.rs", root / "sub/b.rs"]
        inputs[1].parent.mkdir()
        driver = target / "examples/parallel_prepare"
        cli = target / "sedx"
        backup = root / "home/.sedx/backups"

        def run(*command, reply=None, **kwargs):
            return subprocess.run(command, env=env, input=reply, capture_output=True,
                                  timeout=15, **kwargs)

        def put(contents=BEFORE):
            for path, data in zip(inputs, contents, strict=True):
                path.write_bytes(data)

        def expect(contents):
            assert [path.read_bytes() for path in inputs] == contents

        def paths(report):
            return [entry["path"] for entry in json.loads(report)["files"]]

        def published_backups():
            return set(backup.glob("*/operation.json"))

        def interactive(common, files, reply, *, options=(), before_reply=None):
            preview = run(*common, "--json", "--dry-run", SCRIPT, *files)
            assert preview.returncode == 0 and not preview.stderr
            assert paths(preview.stdout) == list(map(str, files))
            result = subprocess.Popen(
                [*common, "--json", "-i", *options, SCRIPT, *files], env=env,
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
            assert sedx.returncode == 2 and os.fsencode(missing) in sedx.stderr
            assert paths(sedx.stdout) == list(map(str, inputs))
            expect(AFTER)
            print(f"{processor}: missing middle operand GNU=2, SedX=2; both transform surviving files")

            put()
            invalid_script = "s/[z-a]/X/"
            gnu_bad = run("sed", invalid_script, *inputs)
            assert (gnu_bad.returncode, gnu_bad.stdout) == (1, b"") and gnu_bad.stderr
            invalid = run(*common, "--json", invalid_script, *inputs)
            assert invalid.returncode == 1 and invalid.stderr and paths(invalid.stdout) == []
            expect(BEFORE)
            bad_backup = run(*common, "--json", "--backup-dir", inputs[0], SCRIPT, *inputs)
            assert bad_backup.returncode == 1 and not bad_backup.stdout and bad_backup.stderr
            expect(BEFORE)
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
            denied = run(*common, "--json", "--dry-run", SCRIPT, inputs[0], symlink)
            assert denied.returncode == 1 and not denied.stdout and denied.stderr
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
                before_reply=lambda: next(root.glob(".sedx-rewrite-*/*")).unlink(),
            )
            assert code == 1 and b"Cannot reopen prepared data" in err
            expect(BEFORE)
            assert published_backups() == previous_backups
            assert not list(root.rglob(".sedx-rewrite-*"))
            print(f"{processor}: JSON before prompt reply; decline, backup failure, changed and missing input")

        short = root / "isolated"
        reports = {}
        for jobs in (1, 2, 4, 8):
            put()
            for mode in ("preview", "backup"):
                result = run(driver, str(jobs), mode, "literal", backup, *reversed(inputs))
                assert result.returncode == 0, result.stderr
                assert paths(result.stdout) == list(map(str, reversed(inputs)))
                assert result.stdout == reports.setdefault(mode, result.stdout)
                expect(BEFORE if mode == "preview" else AFTER)
            assert run(cli, "rollback").returncode == 0
            expect(BEFORE)
            previous_backups = sorted(backup.glob("*/operation.json"))
            failure = run(driver, str(jobs), "backup", "literal", backup, inputs[0], short, inputs[1])
            assert failure.returncode == 1 and not failure.stdout and os.fsencode(short) in failure.stderr
            assert sorted(backup.glob("*/operation.json")) == previous_backups
            expect(BEFORE)
        print("prototype: ordered JSON, exact edits and rollback, no writes on missing input (1/2/4/8)")

        last = root / "last.rs"
        last.write_bytes(BEFORE[0])
        if os.geteuid() != 0:
            put()
            previous_backups = published_backups()
            path = inputs[1].parent
            original_mode = path.stat().st_mode & 0o777
            try:
                code, err = interactive(
                    (cli, "-B", "--streaming"), [*inputs, last], b"y\n",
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
            assert os.fsencode(manifest.parent.name) in err
            assert run(cli, "rollback", manifest.parent.name).returncode == 0
            expect(BEFORE)
            print("--streaming: second write fails, third untouched, rollback restores originals")

        put()
        alias = root / "alias.rs"
        alias.hardlink_to(inputs[0])
        previous_backups = published_backups()
        code, err = interactive(
            (cli, "-B", "--no-streaming"), [inputs[0], alias, last], b"y\n",
        )
        assert code == 1 and b"changed after preview" in err and os.fsencode(alias) in err
        assert inputs[0].read_bytes() == alias.read_bytes() == AFTER[0]
        assert last.read_bytes() == BEFORE[0]
        manifest, = published_backups() - previous_backups
        assert os.fsencode(manifest.parent.name) in err
        assert run(cli, "rollback", manifest.parent.name).returncode == 0
        assert inputs[0].read_bytes() == alias.read_bytes() == BEFORE[0]
        assert last.read_bytes() == BEFORE[0]
        alias.unlink()
        print("--no-streaming: second snapshot becomes stale, third untouched, rollback restores originals")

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
            common = [target / "sedx", "-B", processor, "--json"]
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


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--target", type=Path, default=Path("target/release"))
    parser.add_argument("--low-space-only", action="store_true")
    args = parser.parse_args()
    (check_low_space if args.low_space_only else check)(args.target.resolve())
