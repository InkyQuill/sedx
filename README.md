# SedX

SedX is a Rust implementation of sed for modern editing and automation. Its goal is to support every GNU sed command with its familiar meaning. SedX adds previews, interactive confirmation, recoverable file edits and JSON reporting around the script.

Use `-B` for traditional sed regular expressions or `-E` for extended expressions. The default uses modern, PCRE-style syntax backed by Rust's regex engine. When given filenames, SedX edits files by default. Use stdin for transformed text on stdout. Check the [migration guide](docs/MIGRATION_GUIDE.md) and [current command coverage](docs/SPECIFICATION.md) before moving existing scripts.

## Product direction

- Process large files efficiently while preserving the same script behavior in memory and in streaming mode.
- Keep backups recoverable and account for available disk space and retention limits before edits.
- Explain errors in terms of the user's script. The planned Explain mode should describe a script without applying it. Today's `--dry-run` previews changes to specific files.
- Support reliable automation through predictable exit codes, clean stdout and machine-readable results.
- Work toward full Unicode support, including emoji and UTF-16 input and output. Full encoding support and complete GNU sed compatibility remain goals.

These features must preserve the meaning of sed commands, addresses and flags.

## Installation

```bash
cargo install --locked sedx
```

Prebuilt binaries and installers are available from [GitHub Releases](https://github.com/InkyQuill/sedx/releases). See the [user guide](docs/USER_GUIDE.md#installation) for building from source.

## Quick Start

Run this example in a scratch directory with default backup settings.

```bash
printf 'foo\n' > sample.txt
sedx --dry-run 's/foo/bar/' sample.txt
sedx 's/foo/bar/' sample.txt
sedx backup list
```

The preview shows the diff and leaves the file and backups untouched for this substitution. The next command saves a backup and writes `bar` to the file. Copy the full backup ID printed by the apply command and confirm it is listed above. Enter that ID when prompted below.

```bash
read -r backup_id
sedx backup restore "$backup_id"
cat sample.txt
```

The last command prints `foo`. Restore checks the archive before replacing any files and consumes it on success. A rejected restore keeps the archive available for recovery.

For transformed text on stdout, pass the input through stdin. This leaves `sample.txt` as it was.

```bash
sedx 's/foo/bar/' < sample.txt
```

Use regular files for edits and for `r`, `R`, `w`, and `W`. SedX rejects symbolic links anywhere in these paths, including parent directories. Pass the real path explicitly if you intend to edit the target. See [file path rules](docs/SPECIFICATION.md#file-paths).

Files are prepared sequentially by default. For independent substitutions,
`--jobs N` permits preparation of up to N files at once with ordered
preview, confirmation and apply. See [parallel file preparation](docs/SPECIFICATION.md#parallel-file-preparation).

## Documentation

- [User guide](docs/USER_GUIDE.md) for editing, previewing, and recovering files.
- [Migration guide](docs/MIGRATION_GUIDE.md) for preserving GNU sed output and regex behavior.
- [Examples](docs/EXAMPLES.md) for common text-processing workflows.
- [Specification](docs/SPECIFICATION.md) for CLI behavior, supported commands, and backup storage.
- [Changelog](CHANGELOG.md) and [published releases](https://github.com/InkyQuill/sedx/releases) for version history.

## Claude Code integration

The distributed [`prefer-sedx-over-sed` skill](contrib/claude-skill/prefer-sedx-over-sed/SKILL.md) helps choose between file editing, preview, and stdout. See the [installation guide](contrib/claude-skill/README.md) for user and project installs.

## Contributing

Start with [CONTRIBUTING.md](CONTRIBUTING.md) for build and test commands, then see the [development guide](docs/CONTRIBUTING.md) for changes to the CLI and its documentation.

Report issues on [GitHub](https://github.com/InkyQuill/sedx/issues). SedX is distributed under the [MIT license](LICENSE).
