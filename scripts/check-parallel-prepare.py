#!/usr/bin/env python3
"""Verify the research driver and observe current CLI behavior on Linux scratch files."""
import argparse
import json
import os
from pathlib import Path
import resource
import select
import subprocess
import tempfile

SCRIPT = "s/old_name/new_name/g"
BEFORE = [b"old_name old_name\n", b"keep\nold_name"]
AFTER = [b"new_name new_name\n", b"keep\nnew_name"]


def check(target):
    with tempfile.TemporaryDirectory(prefix="sedx-parallel-check-") as directory:
        root = Path(directory).resolve()
        env = dict(os.environ, LC_ALL="C", SEDX_HOME=str(root / "home"), TMPDIR=str(root))
        inputs = [root / "a.rs", root / "sub/b.rs"]
        inputs[1].parent.mkdir()
        driver = target / "examples/parallel_prepare"
        cli = target / "sedx"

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

        assert b"GNU sed) 4.10" in run("sed", "--version").stdout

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
            assert sedx.returncode == 0 and os.fsencode(missing) in sedx.stderr
            assert paths(sedx.stdout) == list(map(str, inputs))
            expect(AFTER)
            print(f"{processor}: missing middle operand GNU=2, SedX=0; both transform surviving files")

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

        short = root / "isolated"
        backup = root / "home/.sedx/backups"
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

        if os.geteuid() != 0:
            last = root / "last.rs"
            last.write_bytes(BEFORE[0])
            for processor, path in (("--streaming", inputs[1].parent), ("--no-streaming", inputs[1])):
                put()
                result = subprocess.Popen(
                    [cli, "-B", processor, "--json", "-i", SCRIPT, *inputs, last], env=env,
                    stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=subprocess.PIPE,
                )
                # stderr prompt has no final newline. A timeout also bounds a CLI regression.
                prompt = bytearray()
                original_mode = path.stat().st_mode & 0o777
                try:
                    while not prompt.endswith(b"[y/N] "):
                        assert select.select([result.stderr], [], [], 10)[0], prompt
                        byte = os.read(result.stderr.fileno(), 1)
                        assert byte, prompt
                        prompt.extend(byte)
                    path.chmod(0o555 if path.is_dir() else 0o444)
                    out, err = result.communicate(b"y\n", timeout=15)
                    assert result.returncode == 1 and err
                    assert paths(out) == list(map(str, [*inputs, last]))
                    expect([AFTER[0], BEFORE[1]])
                    assert last.read_bytes() == BEFORE[0]
                finally:
                    path.chmod(original_mode)
                    if result.poll() is None:
                        result.kill()
                        result.communicate()
                assert run(cli, "rollback").returncode == 0
                expect(BEFORE)
                assert last.read_bytes() == BEFORE[0]
                print(f"{processor}: second write fails, third untouched, rollback restores originals")

        many = []
        for index in range(40):
            path = root / f"many-{index}"
            path.write_bytes(BEFORE[0])
            many.append(path)

        def low_fd_limit():
            resource.setrlimit(resource.RLIMIT_NOFILE, (64, 64))

        for processor in ("--streaming", "--no-streaming"):
            result = run(cli, "-B", processor, SCRIPT, *many, preexec_fn=low_fd_limit)
            assert result.returncode != 0 and b"Too many open files" in result.stderr
            assert all(path.read_bytes() == BEFORE[0] for path in many)
            print(f"{processor}: RLIMIT_NOFILE=64 rejects 40 changed files before writes")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--target", type=Path, default=Path("target/release"))
    check(parser.parse_args().target.resolve())
