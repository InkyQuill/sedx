#!/usr/bin/env python3
"""Local regression checks for the manually maintained GitHub workflows."""

import hashlib
import importlib.util
import io
from pathlib import Path
import tarfile
import tempfile
import tomllib
import unittest
from unittest.mock import patch
import urllib.error
import zipfile

import yaml


ROOT = Path(__file__).resolve().parents[1]
SPEC = importlib.util.spec_from_file_location("install_cargo_dist", ROOT / "scripts/install-cargo-dist.py")
DIST = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(DIST)


def workflow(name):
    return yaml.load(
        (ROOT / f".github/workflows/{name}.yml").read_text(), Loader=yaml.BaseLoader
    )


class WorkflowTests(unittest.TestCase):
    def test_action_pins_and_permissions(self):
        for name in ("ci", "release", "release-please"):
            with self.subTest(workflow=name):
                config = workflow(name)
                self.assertEqual(config["permissions"], {"contents": "read"})
                for job_id, job in config["jobs"].items():
                    may_write = (name, job_id) in {
                        ("release", "upload-release-assets"),
                        ("release-please", "release-artifacts"),
                    }
                    expected = {"contents": "write"} if may_write else {"contents": "read"}
                    self.assertEqual(job.get("permissions", config["permissions"]), expected)
                    for step in job.get("steps", []):
                        if "uses" in step:
                            self.assertRegex(step["uses"], r"^[^@]+@[0-9a-f]{40}$")
                            self.assertNotRegex(step["uses"], r"(?i)cache")
                        inputs = step.get("with", {})
                        self.assertFalse(any("cache" in key for key in inputs))
                        if step.get("uses", "").startswith("actions/checkout@"):
                            self.assertEqual(inputs["persist-credentials"], "false")

    def test_release_gates_and_secret_scope(self):
        caller = workflow("release-please")
        release = workflow("release")
        self.assertEqual(caller["on"], {"push": {"branches": ["main"]}})
        self.assertEqual(set(release["on"]), {"pull_request", "workflow_call"})
        jobs = release["jobs"]
        call = caller["jobs"]["release-artifacts"]
        release_please = caller["jobs"]["release-please"]
        self.assertEqual(release_please["outputs"], {
            "release-created": "${{ steps.release.outputs.release_created }}",
            "tag": "${{ steps.release.outputs.tag_name }}",
            "sha": "${{ steps.release.outputs.sha }}",
        })
        self.assertEqual(call["needs"], "release-please")
        self.assertEqual(call["if"], "${{ needs.release-please.outputs.release-created == 'true' }}")
        self.assertEqual(call["uses"], "./.github/workflows/release.yml")
        self.assertEqual(call["with"], {
            key: "${{ needs.release-please.outputs." + key + " }}" for key in ("tag", "sha")
        })
        self.assertEqual(call["secrets"], {"CARGO_REGISTRY_TOKEN": "${{ secrets.CARGO_REGISTRY_TOKEN }}"})
        self.assertNotIn("if", jobs["plan"])
        self.assertEqual(jobs["build-local-artifacts"]["if"], "${{ inputs.tag != '' && inputs.sha != '' }}")
        self.assertEqual(jobs["publish-crates-io"]["if"],
                         "${{ inputs.tag != '' && !fromJSON(needs.plan.outputs.val).announcement_is_prerelease }}")
        self.assertNotIn("needs", jobs["plan"])
        expected_dependencies = {
            "build-local-artifacts": {"plan"},
            "build-global-artifacts": {"plan", "build-local-artifacts"},
            "upload-release-assets": {"build-global-artifacts"},
            "publish-crates-io": {"plan", "upload-release-assets"},
        }
        self.assertEqual(set(jobs), {"plan", *expected_dependencies})
        for job_id, expected in expected_dependencies.items():
            job = jobs[job_id]
            needs = job["needs"]
            self.assertEqual(set(needs if isinstance(needs, list) else [needs]), expected)
            self.assertNotIn("always()", job.get("if", ""))
        for name, secret, job_id in (
            ("release", "CARGO_REGISTRY_TOKEN", "publish-crates-io"),
            ("release-please", "RELEASE_PLZ_TOKEN", "release-please"),
        ):
            steps = [
                (job, step) for job, config in workflow(name)["jobs"].items()
                for step in config.get("steps", []) if f"secrets.{secret}" in str(step)
            ]
            self.assertEqual([job for job, _ in steps], [job_id])
            text = (ROOT / f".github/workflows/{name}.yml").read_text()
            self.assertEqual(text.count(f"secrets.{secret}"), 1)
        self.assertNotIn("secrets.", str(workflow("ci")))
        self.assertNotIn("RELEASE_PLZ_TOKEN", str(release))

    def test_every_dist_command_uses_verified_executable(self):
        release = workflow("release")
        config = tomllib.loads((ROOT / "Cargo.toml").read_text())
        self.assertEqual(config["workspace"]["metadata"]["dist"]["cargo-dist-version"], DIST.VERSION)
        for job_id in ("plan", "build-local-artifacts", "build-global-artifacts"):
            with self.subTest(job=job_id):
                steps = release["jobs"][job_id]["steps"]
                checkout = next(step for step in steps if step.get("uses", "").startswith("actions/checkout@"))
                self.assertEqual(checkout["with"]["ref"], "${{ inputs.sha || github.sha }}")
                installer = next(step for step in steps if step.get("id") == "install-dist")
                self.assertTrue(installer["run"].endswith(" scripts/install-cargo-dist.py"))
                dist = next(step for step in steps if '"$CARGO_DIST" dist ' in step.get("run", ""))
                self.assertLess(steps.index(checkout), steps.index(installer))
                self.assertLess(steps.index(installer), steps.index(dist))
                self.assertEqual(dist["env"]["CARGO_DIST"], "${{ steps.install-dist.outputs.executable }}")
        self.assertNotRegex(str(release), r"matrix\.(install_dist|packages_install)|cargo-dist-cache|curl.*\||\biex\b")
        self.assertIn("scripts/add-backup-schedule-to-installers.py", str(release))


class InstallerTests(unittest.TestCase):
    def check_archive(self, runner, make_archive):
        suffix, _ = DIST.ARCHIVES[runner]
        content = make_archive(suffix)
        digest = hashlib.sha256(content).hexdigest()
        cases = {
            "valid": (digest, content, None),
            "one byte changed": (digest, content[:-1] + bytes([content[-1] ^ 1]), "SHA-256 mismatch"),
            "truncated archive": (digest, content[:-20], "SHA-256 mismatch"),
            "wrong digest": ("0" * 64, content, "SHA-256 mismatch"),
            "missing digest": ("", content, "invalid SHA-256"),
            "failed download": (digest, None, "offline"),
        }
        for label, (expected, downloaded, error) in cases.items():
            with self.subTest(runner=runner, case=label), tempfile.TemporaryDirectory() as temporary:
                download = {"return_value": io.BytesIO(downloaded)} if downloaded else {
                    "side_effect": urllib.error.URLError("offline")
                }
                with patch.dict(DIST.ARCHIVES, {runner: (suffix, expected)}), patch.object(
                    DIST.urllib.request, "urlopen", **download
                ), patch.object(
                    DIST.subprocess, "check_output", return_value=f"cargo {DIST.VERSION}\n"
                ) as execute:
                    directory = Path(temporary)
                    if error:
                        with self.assertRaisesRegex((ValueError, OSError), error):
                            DIST.install(runner, directory)
                        execute.assert_not_called()
                        self.assertEqual(list(directory.iterdir()), [])
                    else:
                        executable = DIST.install(runner, directory)
                        self.assertEqual(executable.read_bytes(), b"fixture")
                        execute.assert_called_once()

    def test_tar_archive(self):
        def make_archive(suffix):
            buffer = io.BytesIO()
            with tarfile.open(fileobj=buffer, mode="w:xz") as archive:
                entry = tarfile.TarInfo(f"cargo-dist-{suffix.removesuffix('.tar.xz')}/cargo-dist")
                entry.size = len(b"fixture")
                archive.addfile(entry, io.BytesIO(b"fixture"))
            return buffer.getvalue()

        self.check_archive(("Linux", "X64"), make_archive)

    def test_zip_archive(self):
        def make_archive(_suffix):
            buffer = io.BytesIO()
            with zipfile.ZipFile(buffer, "w") as archive:
                archive.writestr("cargo-dist.exe", b"fixture")
            return buffer.getvalue()

        self.check_archive(("Windows", "X64"), make_archive)

    def test_unsupported_runner_fails_before_download(self):
        with patch.object(DIST.urllib.request, "urlopen") as download:
            with self.assertRaisesRegex(ValueError, "unsupported runner"):
                DIST.install(("Windows", "ARM64"), Path("."))
            download.assert_not_called()


if __name__ == "__main__":
    unittest.main()
