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
if input_file.name == "test_10mb.txt" and not os.environ.get("SKIP_REPORT_HOLD"):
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

CLEANUP_STUB = """
import os
from pathlib import Path
import sys
import time

gate = Path(os.environ["GATE"])
(gate / "ready").write_text(sys.argv[-1])
while not (gate / "release").exists():
    time.sleep(0.01)
os.execv(os.environ["REAL_RM"], ["rm", *sys.argv[1:]])
"""

SPAWN_HOOK = """
set -T
before_pid_assignment() {
    if [[ $BASH_COMMAND == 'child_pid=$!' && ! -e $GATE/release ]]; then
        while [[ ! -e $GATE/ready ]]; do sleep 0.01; done
        printf '%s\\n' "$!" > "$GATE/child"
        while [[ ! -e $GATE/release ]]; do sleep 0.01; done
    fi
}
trap before_pid_assignment DEBUG
"""

GENERATOR_STUB = """
import os
from pathlib import Path
import time

gate = Path(os.environ["GATE"])
(gate / "ready").write_text(os.environ["TMPDIR"])
while True:
    time.sleep(0.01)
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
        self, name, *, hold=False, fail=None, bad_root=False,
        hold_at="report", temp_root=None, lines="3",
    ):
        gate = self.root / name
        gate.mkdir()
        if not hold:
            (gate / "release").touch()
        env = dict(
            os.environ, BENCHMARK_LINES=lines, SEDX_HOME=str(self.caller_home),
            TMPDIR=str(self.scratch), GATE=str(gate), LC_ALL="C",
            FAIL_SEDX="1" if fail == "sedx" else "",
        )
        if bad_root:
            env["TMPDIR"] = str(self.scratch / "missing")
        if temp_root is not None:
            env["TMPDIR"] = temp_root
        if hold_at != "report" or (fail and fail != "sedx"):
            env["PATH"] = f"{gate}{os.pathsep}{env['PATH']}"
        if fail and fail != "sedx":
            stub = gate / fail
            stub.write_text("#!/bin/sh\nexit 42\n")
            stub.chmod(0o755)
        if hold_at == "allocation":
            env["REAL_MKTEMP"] = shutil.which("mktemp")
            stub = gate / "mktemp"
            stub.write_text(f"#!{sys.executable}\n{MKTEMP_STUB}")
            stub.chmod(0o755)
        if hold_at == "cleanup":
            env["REAL_RM"] = shutil.which("rm")
            env["SKIP_REPORT_HOLD"] = "1"
            stub = gate / "rm"
            stub.write_text(f"#!{sys.executable}\n{CLEANUP_STUB}")
            stub.chmod(0o755)
        if hold_at == "spawn":
            hook = gate / "bash-env"
            hook.write_text(SPAWN_HOOK)
            env["BASH_ENV"] = str(hook)
            stub = gate / "python3"
            stub.write_text(f"#!{sys.executable}\n{GENERATOR_STUB}")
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
        return Path(self.wait_for_marker(process, gate / "ready"))

    def wait_for_marker(self, process, marker):
        deadline = time.monotonic() + 5
        while process.poll() is None and time.monotonic() < deadline:
            if marker.exists() and (value := marker.read_text()):
                return value
            time.sleep(0.01)
        self.fail(f"{marker} was not written")

    def finish(self, process, status):
        stdout, stderr = process.communicate(timeout=5)
        self.assertEqual(process.returncode, status, stdout + stderr)
        self.assertEqual(SUCCESS in stdout, status == 0, stdout + stderr)
        return stderr

    def assert_clean(self):
        self.assertEqual(set(self.scratch.rglob("*")), self.original_entries)

    def check_overlap(self, interrupted=None, *, hold_at="report", group=False):
        case = f"{interrupted}-{hold_at}-{group}"
        first_run = self.launch(f"first-{case}", hold=True, hold_at=hold_at)
        with first_run as (first, gate1):
            with self.launch(f"second-{case}", hold=True) as (second, gate2):
                directory1 = self.ready_directory(first, gate1)
                directory2 = self.ready_directory(second, gate2)
                self.assertNotEqual(directory1, directory2)
                self.assertEqual(directory1.parent, self.scratch)
                self.assertEqual(directory2.parent, self.scratch)
                second_files = {p: p.read_bytes() for p in directory2.rglob("*") if p.is_file()}
                spool1 = directory1 / (".sedx-spool-" + gate1.name)
                if hold_at == "report":
                    self.assertEqual(spool1.read_bytes(), b"report data")
                if hold_at == "spawn":
                    child = int(self.wait_for_marker(first, gate1 / "child"))
                    self.assertEqual(
                        Path(f"/proc/{child}/fd/1").readlink(), directory1 / "test_10mb.txt"
                    )
                if interrupted is None:
                    (gate1 / "release").touch()
                else:
                    if group:
                        os.killpg(first.pid, interrupted)
                    else:
                        first.send_signal(interrupted)
                    if hold_at != "report":
                        (gate1 / "release").touch()
                self.finish(first, 0 if interrupted is None else 128 + interrupted)
                if hold_at == "spawn":
                    with self.assertRaises(ProcessLookupError):
                        os.kill(child, 0)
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
                self.check_overlap(interrupted, hold_at="allocation", group=True)

    def test_group_signals_during_report(self):
        for interrupted in (signal.SIGINT, signal.SIGTERM, signal.SIGHUP):
            with self.subTest(interrupted=interrupted):
                self.check_overlap(interrupted, group=True)

    def test_signals_during_cleanup(self):
        for interrupted in (signal.SIGINT, signal.SIGTERM, signal.SIGHUP):
            for group in (False, True):
                with self.subTest(interrupted=interrupted, group=group):
                    self.check_overlap(interrupted, hold_at="cleanup", group=group)

    @unittest.skipUnless(sys.platform == "linux", "requires /proc to inspect the open file")
    def test_signals_before_child_pid_assignment(self):
        for interrupted in (signal.SIGINT, signal.SIGTERM, signal.SIGHUP):
            with self.subTest(interrupted=interrupted):
                self.check_overlap(interrupted, hold_at="spawn")

    def test_relative_temporary_roots_starting_with_a_dash(self):
        scratch = self.root / "-temporary root"
        scratch.mkdir()
        sentinel = scratch / "test_10mb.txt"
        sentinel.write_bytes(b"neighbor in relative root\n")
        for index, temp_root in enumerate((scratch.name, f"./{scratch.name}")):
            with self.subTest(temp_root=temp_root):
                with self.launch(f"relative-{index}", temp_root=temp_root) as (process, gate):
                    self.assertEqual(self.ready_directory(process, gate).parent, scratch)
                    self.finish(process, 0)
                self.assertEqual(set(scratch.iterdir()), {sentinel})
                self.assertEqual(sentinel.read_bytes(), b"neighbor in relative root\n")
        self.assert_clean()

    def test_allocation_failure(self):
        with self.launch("bad-root", bad_root=True) as (process, _):
            self.assertIn("mktemp", self.finish(process, 1))
        self.assert_clean()

    def test_invalid_line_counts(self):
        for index, lines in enumerate(("0", "-1", "text")):
            with self.subTest(lines=lines):
                with self.launch(f"invalid-{index}", lines=lines) as (process, _):
                    self.assertIn("BENCHMARK_LINES", self.finish(process, 1))
                self.assert_clean()

    def test_command_failures(self):
        for command in ("mkdir", "python3", "sed", "sedx", "du", "cut"):
            with self.subTest(command=command):
                with self.launch(command, fail=command) as (process, _):
                    self.finish(process, 42)
                self.assert_clean()

    def test_missing_sedx(self):
        (self.root / "target/release/sedx").unlink()
        with self.launch("missing-sedx") as (process, _):
            self.finish(process, 127)
        self.assert_clean()

    def test_cleanup_failure(self):
        with self.launch("cleanup", fail="rm") as (process, gate):
            stderr = self.finish(process, 1)
            owned = Path((gate / "ready").read_text())
            self.assertIn(f"Could not remove benchmark directory: {owned}", stderr)
            self.assertEqual(set(self.scratch.iterdir()) - self.original_entries, {owned})


if __name__ == "__main__":
    unittest.main()
