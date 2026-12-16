#!/usr/bin/env python3
"""Run SedX with the stdin/stdout convention expected by GNU sed tests."""

import os
from pathlib import Path
import subprocess
import sys


def unsupported(option: str) -> int:
    print(f"sedx upstream shim: unsupported option {option}", file=sys.stderr)
    return 2


def main() -> int:
    sedx = os.environ.get("SEDX")
    if not sedx:
        print("sedx upstream shim: SEDX must name the SedX executable", file=sys.stderr)
        return 2

    args = [sedx]
    expressions: list[str] = []
    script_files: list[str] = []
    positional: list[str] = []
    extended = False
    options = True
    index = 1
    argv = sys.argv
    while index < len(argv):
        arg = argv[index]
        if options and arg == "--":
            options = False
        elif options and arg in ("-E", "-r", "--regexp-extended"):
            extended = True
        elif options and arg in ("-n", "--quiet", "--silent"):
            args.append("-n")
        elif options and arg in ("-u", "--unbuffered", "--sandbox"):
            pass
        elif options and arg in ("-e", "--expression", "-f", "--file", "-l", "--line-length"):
            index += 1
            if index == len(argv):
                print(f"sed: option {arg} requires an argument", file=sys.stderr)
                return 2
            value = argv[index]
            if arg in ("-e", "--expression"):
                expressions.append(value)
            elif arg in ("-f", "--file"):
                script_files.append(value)
            else:
                args.extend(("--line-length", value))
        elif options and arg.startswith("--expression="):
            expressions.append(arg.split("=", 1)[1])
        elif options and arg.startswith("--file="):
            script_files.append(arg.split("=", 1)[1])
        elif options and arg.startswith("--line-length="):
            args.extend(("--line-length", arg.split("=", 1)[1]))
        elif options and arg.startswith("-e") and len(arg) > 2:
            expressions.append(arg[2:])
        elif options and arg.startswith("-f") and len(arg) > 2:
            script_files.append(arg[2:])
        elif options and arg.startswith("-l") and len(arg) > 2:
            args.extend(("--line-length", arg[2:]))
        elif options and arg in ("-i", "--in-place", "-s", "--separate", "-z", "--null-data", "--posix", "--debug"):
            return unsupported(arg)
        elif options and arg.startswith("--in-place="):
            return unsupported("--in-place")
        elif options and arg.startswith("-") and arg != "-":
            return unsupported(arg)
        else:
            positional.append(arg)
        index += 1

    args.insert(1, "-E" if extended else "-B")
    for expression in expressions:
        args.extend(("-e", expression))
    for script_file in script_files:
        args.extend(("-f", script_file))
    if not expressions and not script_files:
        if not positional:
            print("sed: missing script", file=sys.stderr)
            return 2
        args.append(positional.pop(0))

    if not positional:
        return subprocess.run(args).returncode

    data = bytearray()
    for position, name in enumerate(positional):
        try:
            contents = sys.stdin.buffer.read() if name == "-" else Path(name).read_bytes()
        except OSError as error:
            print(f"sed: cannot read {name}: {error.strerror}", file=sys.stderr)
            return 2
        if position + 1 < len(positional) and not contents.endswith(b"\n"):
            print(
                "sedx upstream shim: unsupported multiple inputs when a non-final file lacks LF",
                file=sys.stderr,
            )
            return 2
        data.extend(contents)
    return subprocess.run(args, input=bytes(data)).returncode


if __name__ == "__main__":
    sys.exit(main())
