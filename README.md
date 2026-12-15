# SedX

SedX is a command-line tool for editing text with sed-style expressions, previewing diffs, and restoring backups. It uses PCRE-style syntax by default and offers BRE and ERE modes for existing sed scripts.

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
