#!/usr/bin/env python3
"""Install the pinned cargo-dist executable for the current GitHub runner."""

import hashlib
import os
from pathlib import Path
import shutil
import subprocess
import sys
import tarfile
import tempfile
import urllib.request
import zipfile


VERSION = "0.22.1"
# Reviewed against the corresponding upstream release assets and .sha256 files.
ARCHIVES = {
    ("Linux", "X64"): (
        "x86_64-unknown-linux-gnu.tar.xz",
        "772bd100cb51335462cee66fc336252e6b12123cde8e761c07bbc410ada43ad7",
    ),
    ("Linux", "ARM64"): (
        "aarch64-unknown-linux-gnu.tar.xz",
        "0a4f8c6f6a3be621bd9af689c3f503c6a99e7615ae20b49698e0c6da13e17134",
    ),
    ("macOS", "X64"): (
        "x86_64-apple-darwin.tar.xz",
        "e9ccae8d88103d2e42f2b6378df7cecb9466f2d6159da38bd32f31da41b6da05",
    ),
    ("macOS", "ARM64"): (
        "aarch64-apple-darwin.tar.xz",
        "a1a76d7c2e93af7380e00a3662c463f5c70b3e8f0e8e9be30194843ee5920cb7",
    ),
    ("Windows", "X64"): (
        "x86_64-pc-windows-msvc.zip",
        "f51b918e97a6bf21fc858934191977ded0a15ca93244a19334521a833fa8dfdd",
    ),
}


def install(runner, runner_temp):
    if runner not in ARCHIVES:
        raise ValueError(f"unsupported runner OS and architecture: {runner}")
    suffix, expected = ARCHIVES[runner]
    if len(expected) != 64:
        raise ValueError(f"missing or invalid SHA-256 for {suffix}")

    archive_name = f"cargo-dist-{suffix}"
    url = f"https://github.com/axodotdev/cargo-dist/releases/download/v{VERSION}/{archive_name}"
    with tempfile.TemporaryDirectory(dir=runner_temp) as temporary:
        temporary = Path(temporary)
        archive = temporary / archive_name
        with urllib.request.urlopen(url, timeout=60) as response, archive.open("wb") as target:
            shutil.copyfileobj(response, target)
        actual = hashlib.sha256(archive.read_bytes()).hexdigest()
        if actual != expected:
            raise ValueError(f"SHA-256 mismatch for {archive_name}: expected {expected}, got {actual}")

        if archive.suffix == ".zip":
            executable = temporary / "cargo-dist.exe"
            with zipfile.ZipFile(archive) as package, package.open(executable.name) as source:
                with executable.open("wb") as target:
                    shutil.copyfileobj(source, target)
        else:
            executable = temporary / "cargo-dist"
            member_name = f"{archive_name.removesuffix('.tar.xz')}/{executable.name}"
            with tarfile.open(archive, "r:xz") as package:
                member = package.getmember(member_name)
                if not member.isfile():
                    raise ValueError(f"expected a regular file for {member_name}")
                with package.extractfile(member) as source, executable.open("wb") as target:
                    shutil.copyfileobj(source, target)
            executable.chmod(0o755)

        version = subprocess.check_output([executable, "--version"], text=True, timeout=30).strip()
        if version != f"cargo {VERSION}":
            raise ValueError(f"expected cargo-dist {VERSION}, got {version!r}")

        destination = runner_temp / "sedx-cargo-dist" / executable.name
        destination.parent.mkdir(exist_ok=True)
        return executable.replace(destination)


def main():
    output = Path(os.environ["GITHUB_OUTPUT"])
    executable = install(
        (os.environ["RUNNER_OS"], os.environ["RUNNER_ARCH"]), Path(os.environ["RUNNER_TEMP"])
    )
    with output.open("a", encoding="utf-8") as target:
        target.write(f"executable={executable.as_posix()}\n")
    print(f"Verified cargo-dist {VERSION} at {executable}")


if __name__ == "__main__":
    try:
        main()
    except (
        OSError, ValueError, KeyError, tarfile.TarError, zipfile.BadZipFile,
        subprocess.SubprocessError,
    ) as error:
        sys.exit(f"cargo-dist installation failed: {error}")
