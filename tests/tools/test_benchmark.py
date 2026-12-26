"""Check benchmark isolation with small inputs and controlled failures."""

from contextlib import contextmanager, suppress
import os
from pathlib import Path
import shutil
import signal
import subprocess
import sys
import tempfile
import time
import unittest


BENCHMARK = Path(__file__).with_name("benchmark.sh").resolve()
SUCCESS = "✓ Benchmark completed"
SEDX_STUB = """
import os
from pathlib import Path
import sys
import time

if os.environ.get("FAIL_SEDX"):
    sys.exit(42)

input_file = Path(sys.argv[-1])
home = Path(os.environ["SEDX_HOME"])
assert home.is_dir() and home.parent == input_file.parent
assert input_file.parent.stat().st_mode & 0o777 == 0o700
assert len(input_file.read_bytes().splitlines()) == 3
(home / "backup").write_bytes(input_file.read_bytes())
gate = Path(os.environ["GATE"])
if input_file.name == "test_10mb.txt":
    # Model interruption after SedX creates its report spool, before unlinking it.
    spool = Path(os.environ["TMPDIR"]) / (".sedx-spool-" + gate.name)
    spool.write_bytes(b"report data")
    ready = gate / "ready"
    ready.write_text(str(input_file.parent))
    while not (gate / "release").exists():
        time.sleep(0.01)
    spool.unlink()
"""

MKTEMP_STUB = """
import os
from pathlib import Path
import subprocess
import sys
import time

directory = subprocess.check_output(
    [os.environ["REAL_MKTEMP"], *sys.argv[1:]], text=True
)
gate = Path(os.environ["GATE"])
(gate / "ready").write_text(directory.rstrip("\\n"))
while not (gate / "release").exists():
    time.sleep(0.01)
sys.stdout.write(directory)
"""


class BenchmarkIsolation(unittest.TestCase):
    def setUp(self):
        directory = tempfile.TemporaryDirectory()
        self.addCleanup(directory.cleanup)
        self.root = Path(directory.name)
        self.scratch = self.root / "temporary root"
        self.caller_home = self.root / "caller home"
        old_shared = self.scratch / "sedx_benchmarks"
        old_shared.mkdir(parents=True)
        self.caller_home.mkdir()
        self.sentinels = {
            old_shared / "test_10mb.txt": b"old shared file\n",
            self.scratch / "test_10mb.txt": b"neighbor\n",
            self.caller_home / "backup": b"caller backup\n",
        }
        for path, data in self.sentinels.items():
            path.write_bytes(data)
        self.original_entries = set(self.scratch.rglob("*"))
        sedx = self.root / "target/release/sedx"
        sedx.parent.mkdir(parents=True)
        sedx.write_text(f"#!{sys.executable}\n{SEDX_STUB}")
        sedx.chmod(0o755)
        self.addCleanup(self.check_sentinels)

    def check_sentinels(self):
        for path, data in self.sentinels.items():
            self.assertEqual(path.read_bytes(), data)
        self.assertEqual(set(self.caller_home.iterdir()), {self.caller_home / "backup"})

    @contextmanager
    def launch(
        self, name, *, hold=False, fail=None, bad_root=False, hold_allocation=False
    ):
        gate = self.root / name
        gate.mkdir()
        if not hold:
            (gate / "release").touch()
        env = dict(
            os.environ, BENCHMARK_LINES="3", SEDX_HOME=str(self.caller_home),
            TMPDIR=str(self.scratch), GATE=str(gate), LC_ALL="C",
            FAIL_SEDX="1" if fail == "sedx" else "",
        )
        if bad_root:
            env["TMPDIR"] = str(self.scratch / "missing")
        if fail and fail != "sedx":
            stub = gate / fail
            env["PATH"] = f"{gate}{os.pathsep}{env['PATH']}"
            stub.write_text("#!/bin/sh\nexit 42\n")
            stub.chmod(0o755)
        if hold_allocation:
            env["REAL_MKTEMP"] = shutil.which("mktemp")
            env["PATH"] = f"{gate}{os.pathsep}{env['PATH']}"
            stub = gate / "mktemp"
            stub.write_text(f"#!{sys.executable}\n{MKTEMP_STUB}")
            stub.chmod(0o755)
        with subprocess.Popen(
            ["bash", str(BENCHMARK)], cwd=self.root, env=env, text=True,
            stdout=subprocess.PIPE, stderr=subprocess.PIPE, start_new_session=True,
        ) as process:
            try:
                yield process, gate
            finally:
                with suppress(ProcessLookupError):
                    os.killpg(process.pid, signal.SIGKILL)
                process.wait(timeout=5)

    def ready_directory(self, process, gate):
        deadline = time.monotonic() + 5
        while process.poll() is None and time.monotonic() < deadline:
            ready = gate / "ready"
            if ready.exists() and (directory := ready.read_text()):
                return Path(directory)
            time.sleep(0.01)
        self.fail(f"{gate.name} did not reach its hold point")

    def finish(self, process, status):
        stdout, stderr = process.communicate(timeout=5)
        self.assertEqual(process.returncode, status, stdout + stderr)
        self.assertEqual(SUCCESS in stdout, status == 0, stdout + stderr)
        return stderr

    def assert_clean(self):
        self.assertEqual(set(self.scratch.rglob("*")), self.original_entries)

    def check_overlap(self, interrupted=None, *, allocation=False):
        case = f"{interrupted}-{allocation}"
        first_run = self.launch(f"first-{case}", hold=True, hold_allocation=allocation)
        with first_run as (first, gate1):
            with self.launch(f"second-{case}", hold=True) as (second, gate2):
                directory1 = self.ready_directory(first, gate1)
                directory2 = self.ready_directory(second, gate2)
                self.assertNotEqual(directory1, directory2)
                self.assertEqual(directory1.parent, self.scratch)
                self.assertEqual(directory2.parent, self.scratch)
                second_files = {p: p.read_bytes() for p in directory2.rglob("*") if p.is_file()}
                spool1 = directory1 / (".sedx-spool-" + gate1.name)
                if not allocation:
                    self.assertEqual(spool1.read_bytes(), b"report data")
                if interrupted is None:
                    (gate1 / "release").touch()
                elif allocation:
                    os.killpg(first.pid, interrupted)
                    (gate1 / "release").touch()
                else:
                    first.send_signal(interrupted)
                self.finish(first, 0 if interrupted is None else 128 + interrupted)
                self.assertFalse(directory1.exists())
                self.assertIsNone(second.poll())
                self.assertEqual(
                    {p: p.read_bytes() for p in directory2.rglob("*") if p.is_file()},
                    second_files,
                )
                (gate2 / "release").touch()
                self.finish(second, 0)
        self.assert_clean()

    def test_concurrent_success(self):
        self.check_overlap()

    def test_interrupt(self):
        self.check_overlap(signal.SIGINT)

    def test_terminate(self):
        self.check_overlap(signal.SIGTERM)

    def test_hangup(self):
        self.check_overlap(signal.SIGHUP)

    def test_group_signals_during_allocation(self):
        for interrupted in (signal.SIGINT, signal.SIGTERM, signal.SIGHUP):
            with self.subTest(interrupted=interrupted):
                self.check_overlap(interrupted, allocation=True)

    def test_allocation_failure(self):
        with self.launch("bad-root", bad_root=True) as (process, _):
            self.assertIn("mktemp", self.finish(process, 1))
        self.assert_clean()

    def test_command_failures(self):
        for command in ("python3", "sed", "sedx", "du"):
            with self.subTest(command=command):
                with self.launch(command, fail=command) as (process, _):
                    self.finish(process, 42)
                self.assert_clean()

    def test_cleanup_failure(self):
        with self.launch("cleanup", fail="rm") as (process, gate):
            stderr = self.finish(process, 1)
            owned = Path((gate / "ready").read_text())
            self.assertIn(f"Could not remove benchmark directory: {owned}", stderr)
            self.assertEqual(set(self.scratch.iterdir()) - self.original_entries, {owned})


if __name__ == "__main__":
    unittest.main()
