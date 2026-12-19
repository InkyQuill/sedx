#!/usr/bin/env python3
"""Exercise abandoned SedX rewrites on Linux using only disposable files."""

import argparse
from contextlib import contextmanager
import os
from pathlib import Path
import signal
import stat
import subprocess
import tempfile
import time

SCRIPT = "s/old/new/"
BEFORE = b"old keep\n"


@contextmanager
def interactive(command, path, log, env):
    with log.open("wb") as stderr, subprocess.Popen(
        [*command, "-i", "--json", SCRIPT, path],
        env=env, stdin=subprocess.PIPE, stdout=subprocess.DEVNULL, stderr=stderr,
    ) as process:
        try:
            yield process
        finally:
            if process.poll() is None:
                process.kill()
            process.wait(timeout=10)


def await_state(process, observe, description):
    deadline = time.monotonic() + 20
    while time.monotonic() < deadline and process.poll() is None:
        if result := observe():
            return result
        time.sleep(0.005)
    raise AssertionError(f"Did not observe {description}, status {process.poll()}")


def populated_spools(process, parent):
    sizes = []
    for fd in Path(f"/proc/{process.pid}/fd").iterdir():
        try:
            target = fd.readlink()
            if target.parent != parent or not target.name.startswith(".sedx-spool-"):
                continue
            info = fd.stat()
        except FileNotFoundError:
            continue
        if stat.S_ISREG(info.st_mode) and info.st_nlink == 0:
            assert info.st_mode & 0o077 == 0
            sizes.append(info.st_size)
    return len(sizes) == 2 and any(sizes)


def stopped(process):
    _, status = os.waitpid(process.pid, os.WNOHANG | os.WUNTRACED)
    return os.WIFSTOPPED(status)


def identity(path):
    info = path.lstat()
    return info.st_dev, info.st_ino, info.st_mode, info.st_uid, info.st_nlink


def rewrite_dirs(root):
    return set(root.glob(".sedx-rewrite-*"))


def cleanup_verified(directory, directory_id, members):
    # The fixture root is private and the observed owner has been reaped.
    # Check every entry before unlinking the exact recorded paths.
    assert identity(directory) == directory_id
    assert stat.S_ISDIR(directory_id[2]) and directory_id[2] & 0o077 == 0
    assert {path: identity(path) for path in directory.iterdir()} == members
    for path, info in members.items():
        assert stat.S_ISREG(info[2]) and info[3] == os.getuid() and info[4] == 1
        assert info[2] & 0o077 == 0
    for path in members:
        path.unlink()
    directory.rmdir()


def check(binary, root):
    tmp = root / "tmp"
    tmp.mkdir()
    env = dict(os.environ, LC_ALL="C", TMPDIR=str(tmp), SEDX_HOME=str(root / "home"))
    subject, neighbor, backed = (root / name for name in ("subject", "neighbor", "backed"))
    large = BEFORE * 116_509
    subject.write_bytes(large)
    for path in (neighbor, backed):
        path.write_bytes(BEFORE)

    sentinels = [root / ".tmp-unrelated", root / ".sedx-scratch-unrelated", tmp / ".tmp-unrelated"]
    lookalike = root / ".sedx-rewrite-unrelated"
    lookalike.mkdir(mode=0o700)
    sentinels.append(lookalike / ".sedx-scratch-unrelated")
    for path in sentinels:
        path.write_bytes(b"keep")
    link = lookalike / "link"
    link.symlink_to(sentinels[0])

    expected = subprocess.run(
        ["sed", SCRIPT], input=BEFORE, capture_output=True, check=True, env=env,
    ).stdout
    assert expected == b"new keep\n"
    command = [binary, "-B", "--streaming"]
    subprocess.run([*command, SCRIPT, backed], env=env, check=True, capture_output=True)
    backup_home = root / "home"
    backups = {p: p.read_bytes() for p in backup_home.rglob("*") if p.is_file()}
    assert backups and backed.read_bytes() == expected

    neighbor_log = root / "neighbor.stderr"
    with interactive([*command, "--no-backup", "--force"], neighbor, neighbor_log, env) as live:
        await_state(live, lambda: b"Apply changes" in neighbor_log.read_bytes(), "neighbor prompt")
        active = rewrite_dirs(root)
        assert len(active) == 2 and lookalike in active
        active_entries = {p: identity(p) for d in active - {lookalike} for p in d.iterdir()}
        assert len(active_entries) == 2

        for processor in ("--streaming", "--no-streaming", "--streaming"):
            subject.write_bytes(large)
            editing = [binary, "-B", processor, "--no-backup", "--force"]
            killed_log = root / "killed.stderr"
            with interactive(editing, subject, killed_log, env) as killed:
                if processor == "--streaming":
                    await_state(killed, lambda: populated_spools(killed, root), "an active unlinked spool")
                else:
                    await_state(killed, lambda: b"Apply changes" in killed_log.read_bytes(), "apply prompt")
                killed.send_signal(signal.SIGSTOP)
                await_state(killed, lambda: stopped(killed), "SIGSTOP")
                (leftover,) = rewrite_dirs(root) - active
                directory_id = identity(leftover)
                members = {p: identity(p) for p in leftover.iterdir()}
                assert len(members) == 2
                assert sorted(p.stat().st_size for p in members)[-1] == len(large)
                killed.kill()
                assert killed.wait(timeout=10) == -signal.SIGKILL

            assert subject.read_bytes() == large
            assert list(root.glob(".sedx-scratch-*")) == [sentinels[1]]
            assert set(tmp.iterdir()) == {sentinels[2]}

            # A fresh run while both the remnants and the live rewrite exist.
            result = subprocess.run(
                [*editing, SCRIPT, subject],
                env=env, check=True, capture_output=True, timeout=20,
            )
            assert not result.stderr
            assert subject.read_bytes() == expected * 116_509
            assert rewrite_dirs(root) == active | {leftover}
            assert all(identity(p) == info for p, info in active_entries.items())
            unknown = leftover / "unknown"
            unknown.symlink_to(sentinels[0])
            try:
                cleanup_verified(leftover, directory_id, members)
            except AssertionError:
                assert unknown.is_symlink()
                assert all(identity(p) == info for p, info in members.items())
            else:
                raise AssertionError("Cleanup accepted an unrecognized entry")
            unknown.unlink()
            cleanup_verified(leftover, directory_id, members)
            assert rewrite_dirs(root) == active

        live.communicate(b"y\n", timeout=10)
        assert live.returncode == 0
    assert neighbor.read_bytes() == expected
    assert rewrite_dirs(root) == {lookalike}

    for processor in ("--streaming", "--no-streaming"):
        for initial, answer, result in ((BEFORE, b"n\n", BEFORE), (expected, b"y\n", expected)):
            neighbor.write_bytes(initial)
            subprocess.run(
                [binary, "-B", processor, "-i", "--no-backup", "--force", SCRIPT, neighbor],
                input=answer, env=env, check=True, capture_output=True, timeout=10,
            )
            assert neighbor.read_bytes() == result
            assert rewrite_dirs(root) == {lookalike}
            assert set(tmp.iterdir()) == {sentinels[2]}
        neighbor.write_bytes(BEFORE)
        refused = subprocess.run(
            [binary, "-B", processor, SCRIPT, root / "missing"],
            env=env, capture_output=True, timeout=10,
        )
        assert refused.returncode != 0 and b"missing" in refused.stderr
        assert neighbor.read_bytes() == BEFORE
        assert rewrite_dirs(root) == {lookalike}
        assert set(tmp.iterdir()) == {sentinels[2]}

    assert all(path.read_bytes() == contents for path, contents in backups.items())
    assert all(path.read_bytes() == b"keep" for path in sentinels)
    assert link.is_symlink() and link.readlink() == sentinels[0]
    subprocess.run([binary, "rollback"], env=env, check=True, capture_output=True, timeout=10)
    assert backed.read_bytes() == BEFORE


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("binary", type=Path)
    args = parser.parse_args()
    with tempfile.TemporaryDirectory(prefix="sedx-abandoned-") as directory:
        check(args.binary.resolve(), Path(directory).resolve())
    print("SIGKILL in both processors, concurrent apply, exact-path cleanup, sentinels and rollback passed")
