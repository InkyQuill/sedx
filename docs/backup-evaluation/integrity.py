"""Exercise real sedx restore/prune against linked gzip test fixtures on Linux."""
from datetime import datetime, timedelta, timezone
import gzip
import json
import os
from pathlib import Path
import subprocess
import sys
import tempfile
import time
import uuid


def check(sedx, creator, home, scenario):
    home.mkdir()
    stable = home / "stable.txt"
    changing = home / "changing.txt"
    stable.write_bytes(b"unchanged\n")
    backups = home / ".sedx" / "backups"
    env = {**os.environ, "SEDX_HOME": str(home)}

    def invoke(*args):
        return subprocess.check_output(args, env=env, text=True)

    def store(version):
        changing.write_bytes(f"version {version}\n".encode())
        return backups / invoke(creator, stable, changing).strip()

    def age(folder, days):
        path = folder / "operation.json"
        metadata = json.loads(path.read_text())
        metadata["timestamp"] = (datetime.now(timezone.utc) - timedelta(days=days)).isoformat()
        path.write_text(json.dumps(metadata))

    first, middle, last = [store(n) for n in range(3)]
    payload = "stable.txt.gz"
    for folder in (middle, last):
        (folder / payload).unlink()
        (folder / payload).hardlink_to(first / payload)
    assert (first / payload).stat().st_nlink == 3

    if scenario == "remove":
        invoke(sedx, "backup", "remove", first.name, "--force")
    elif scenario == "count":
        invoke(sedx, "backup", "prune", "--keep=2")
    elif scenario == "auto":
        age(first, 9)
        for version in range(3, 51):
            store(version)
        assert len(list(backups.iterdir())) == 50
    elif scenario == "timer":
        age(first, 9)
        unit = f"sedx-backup-eval-{uuid.uuid4().hex}"
        timer = unit + ".timer"
        service = unit + ".service"
        try:
            subprocess.run(
                ["systemd-run", "--user", f"--unit={unit}", "--on-active=2s",
                 "--timer-property=AccuracySec=100ms", f"--setenv=SEDX_HOME={home}",
                 "--remain-after-exit", sedx, "backup", "prune", "--keep-days=7"],
                check=True,
            )
            for _ in range(100):
                if not first.exists():
                    break
                time.sleep(0.1)
            assert not first.exists()
            result = invoke("systemctl", "--user", "show", service, "-p", "Result",
                            "-p", "ExecMainStatus")
            assert "Result=success\n" in result and "ExecMainStatus=0\n" in result
        finally:
            subprocess.run(["systemctl", "--user", "stop", timer, service], check=True)

    assert not first.exists()
    assert (middle / payload).stat().st_nlink == 2
    invoke(sedx, "rollback", middle.name)
    assert not middle.exists()
    assert stable.read_bytes() == b"unchanged\n"
    assert changing.read_bytes() == b"version 1\n"
    stable.write_bytes(b"edited after restore\n")
    assert gzip.decompress((last / payload).read_bytes()) == b"unchanged\n"
    invoke(sedx, "backup", "restore", last.name)
    assert stable.read_bytes() == b"unchanged\n"
    assert changing.read_bytes() == b"version 2\n"

    if scenario == "timer":
        only = store(9)
        age(only, 9)
        invoke(sedx, "backup", "prune", "--keep-days=7")
        assert not list(backups.iterdir())
    print(f"{scenario}: OK", flush=True)


def check_damaged_store(sedx, creator, home):
    home.mkdir()
    original = home / "original.txt"
    original.write_bytes(b"snapshot\n")
    env = {**os.environ, "SEDX_HOME": str(home)}
    backups = home / ".sedx" / "backups"

    def snapshot():
        return backups / subprocess.check_output([creator, original], env=env, text=True).strip()

    first, second = snapshot(), snapshot()
    payload = "original.txt.gz"
    (second / payload).unlink()
    (second / payload).hardlink_to(first / payload)
    (first / payload).write_bytes(b"invalid gzip")
    for folder in (first, second):
        original.write_bytes(b"current\n")
        result = subprocess.run([sedx, "rollback", folder.name], env=env, capture_output=True)
        assert result.returncode != 0
        assert folder.exists()
        assert original.read_bytes() != b"current\n"
    missing = snapshot()
    (missing / payload).unlink()
    original.write_bytes(b"current\n")
    result = subprocess.run([sedx, "rollback", missing.name], env=env, capture_output=True)
    assert result.returncode == 0
    assert b"Backup file missing" in result.stderr
    assert not missing.exists()
    assert original.read_bytes() == b"current\n"
    print("damaged-store: shared corruption and current restore behavior reproduced", flush=True)


def check_incomplete_store(sedx, creator, home):
    home.mkdir()
    original = home / "original.txt"
    original.write_bytes(b"snapshot\n")
    env = {**os.environ, "SEDX_HOME": str(home)}
    backups = home / ".sedx" / "backups"
    committed = backups / subprocess.check_output([creator, original], env=env, text=True).strip()

    # Simulate interruption after writing part of a payload and before metadata.
    partial = backups / "20000101-000000000-e1bf1243"
    partial.mkdir()
    (partial / "original.txt.gz").write_bytes(b"partial payload")
    result = subprocess.check_output([sedx, "backup", "list"], env=env, text=True)
    assert committed.name in result and partial.name not in result
    subprocess.run([sedx, "backup", "prune", "--keep-days=7"], env=env, check=True,
                   stdout=subprocess.DEVNULL)
    assert partial.exists() and committed.exists()

    # Force a link creation error without touching the committed payload.
    target = partial / "occupied.gz"
    target.write_bytes(b"occupied")
    try:
        target.hardlink_to(committed / "original.txt.gz")
    except FileExistsError:
        pass
    else:
        raise AssertionError("link silently overwrote an occupied entry")
    assert target.read_bytes() == b"occupied"
    fallback = backups / subprocess.check_output([creator, original], env=env, text=True).strip()
    assert gzip.decompress((fallback / "original.txt.gz").read_bytes()) == b"snapshot\n"
    assert (fallback / "original.txt.gz").stat().st_nlink == 1
    print("incomplete-store: invisible partial operation and independent fallback verified", flush=True)


if __name__ == "__main__":
    sedx, creator, temp_parent = map(Path, sys.argv[1:])
    with tempfile.TemporaryDirectory(prefix="sedx-integrity-", dir=temp_parent.resolve()) as tmp:
        for scenario in ("remove", "count", "auto", "timer"):
            check(sedx.resolve(), creator.resolve(), Path(tmp) / scenario, scenario)
        check_damaged_store(sedx.resolve(), creator.resolve(), Path(tmp) / "damaged")
        check_incomplete_store(sedx.resolve(), creator.resolve(), Path(tmp) / "incomplete")
