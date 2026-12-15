# SedX User Guide

## Installation

Install with `cargo install --locked sedx` or choose a binary or installer for your platform from [GitHub Releases](https://github.com/InkyQuill/sedx/releases). Ensure the installation directory is on PATH, then run `sedx --version`.

To build from source, run these commands from a checkout. On Windows the binary is `target/release/sedx.exe`.

```bash
cargo build --release --locked
./target/release/sedx --version
```

See the [completion installation guide](../completions/README.md) for shell setup.

## Quick Start

Follow the [preview, apply, and restore example](../README.md#quick-start) to try a substitution in a scratch directory.

| Goal | Command | Result |
| --- | --- | --- |
| Review a substitution | `sedx --dry-run 's/foo/bar/g' file.txt` | Shows a diff without rewriting the input or creating a backup. |
| Confirm before applying | `sedx -i 's/foo/bar/g' file.txt` | Prompts after preview. Enter `y` to apply. |
| Apply immediately | `sedx 's/foo/bar/g' file.txt` | Rewrites the file when it changes, with a backup by default. |
| Produce transformed text | `sedx 's/foo/bar/g' < file.txt` | Sends transformed text to stdout. |

Use stdin for filters, extraction and pipelines. For example, `sedx -n '/ERROR/p' < app.log` emits matching lines. Redirect output to a different file if you want to save it. A shell opens redirection targets before starting SedX.

Use `-B` for BRE, `-E` for ERE, or the default PCRE-style mode for new scripts. See the [migration guide](MIGRATION_GUIDE.md) for differences in grouping and replacements.

Scripts using `w` or `W` have separate output files. Use `--dry-run` to check paths without writing those outputs. An interactive preview can still write them before confirmation. Input-file backups do not cover them. Edits and script operands reject symbolic links, including linked directories. Use the actual path to a regular file. See the [file path rules](SPECIFICATION.md#file-paths).

## Backup System

For a file edit with the default settings, SedX stores the original input under `~/.sedx/backups/` and prints a backup ID. One backup can cover multiple input files. Keep the ID of the operation you want to undo.

```bash
sedx backup list
sedx history
sedx status
```

Use `sedx backup show ID` to inspect a backup and `sedx backup restore ID` to restore it. Substitute the full ID from the list for `ID`. You can also use `sedx rollback ID`, or `sedx rollback` to restore the most recent backup. Restoring overwrites the backed-up inputs with their saved contents and removes the consumed backup after a successful restore.

Use `sedx backup prune --keep=10` to keep the ten most recent backups. Pruning deletes backups immediately without prompting, even when you omit `--force`. To delete a specific backup with a confirmation prompt, use `sedx backup remove ID`. Use `--no-backup --force` on an edit only when you have another way to recover the input.

The backup commands use the default store. For an isolated, restorable store, set `SEDX_HOME` to the same directory for apply, list and restore. See the [storage details](SPECIFICATION.md#backup-storage) before using a custom backup directory.

## Configuration

Run `sedx config --show` to inspect settings, `sedx config` to edit the TOML file, and `sedx config --log-path` to locate the log. See the [configuration reference](SPECIFICATION.md#configuration) for fields and defaults.

## Large files

For compatible expressions, the default `processing.streaming = true` requests streaming even for small files. With this setting disabled, SedX still streams files at or above the configured size threshold (100 MiB by default). `--streaming` requests streaming regardless of size and `--no-streaming` forces in-memory processing. Stdin always uses the in-memory processor. Expressions that need the in-memory processor, including branching and file I/O, can use more memory even with `--streaming`.

## Troubleshooting

- If output is a diff when your script expects text, redirect the input with `< file.txt` and omit the positional filename.
- If a migrated script matches different text, try the [original regex flavor](MIGRATION_GUIDE.md#regex-syntax).
- If a backup is absent, confirm that you applied a change and are using the same `SEDX_HOME`. Check whether the edit wrote backups to a custom directory.
- If a command does not behave as expected, compare a small fixture with the examples and capture the command, output, and `sedx --version` for a bug report.

See [examples](EXAMPLES.md) for more workflows and [the specification](SPECIFICATION.md#cli) for available flags.
