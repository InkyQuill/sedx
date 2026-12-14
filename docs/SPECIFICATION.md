# SedX System Specification

This reference describes the current CLI. See the [user guide](USER_GUIDE.md) for workflows and [architecture](ARCHITECTURE.md) for implementation details.

## CLI

```text
sedx [OPTIONS] EXPRESSION [FILE ...]
sedx [OPTIONS] -e EXPR [-e EXPR ...] [FILE ...]
sedx [OPTIONS] -f SCRIPT_FILE [FILE ...]
sedx rollback [ID]
sedx history
sedx status
sedx backup <list|show|restore|remove|prune>
sedx config [--show|--log-path]
```

| Option | Behavior |
| --- | --- |
| `-d`, `--dry-run` | Computes and displays a file diff without applying it to the input files. Auxiliary writes by `w` and `W` have their own destinations. |
| `-i`, `--interactive` | Displays the diff and prompts before applying changes to inputs. |
| `-n`, `--quiet` | Suppresses default pattern-space output. With streaming file edits, each explicit `p` saves the current pattern space in execution order. With `--json`, these prints appear in `printed_lines`. |
| `--context NUM`, `--no-context` | Controls the displayed diff context. `--no-context` sets it to zero. |
| `--json` | Emits structured file diffs on preview or apply. |
| `-e EXPR`, `-f SCRIPT_FILE` | Supplies expressions in order or reads a script from a file. |
| `-B`, `-E` | Selects BRE or ERE syntax. They are mutually exclusive. |
| `--streaming`, `--no-streaming` | Requests streaming for compatible expressions or forces in-memory processing. |
| `--backup-dir DIR` | Selects a custom destination when creating a backup. |
| `--no-backup --force` | Applies without saving a backup. Both flags are required. |

The default invocation with positional input files is apply. It computes a diff, creates a backup for a changing edit unless backups are disabled, and applies the changes. `--dry-run` exits before input-file apply and backup creation. Commands without a positional file read stdin and emit transformed text to stdout. File diff, confirmation, and backup flags apply to file mode. See the [working example](../README.md#quick-start).

Streaming uses a separate processor for supported scripts. Scripts with branching, file I/O, or other unsupported streaming operations use the in-memory processor. The automatic size threshold is `processing.max_memory_mb` in MiB. Treat this value as a selection threshold when sizing a workload.

## Sed commands

| Operation | Syntax |
| --- | --- |
| Substitution | `s/pattern/replacement/flags`, with flags such as `g`, a match number, `i` and `p` |
| Delete, print, quit | `d`, `p`, `q`, `Q` |
| Insert, append, change | `i\text`, `a\text`, `c\text` |
| Hold space | `h`, `H`, `g`, `G`, `x` |
| Multiline pattern space | `n`, `N`, `P`, `D` |
| Group and branch | `{…}`, `:label`, `b`, `t`, `T` |
| File I/O | `r`, `R`, `w`, `W` |
| Line number, filename, clear pattern space | `=`, `F`, `z` |

`b` branches unconditionally. `t` branches on a successful substitution and `T` branches on no substitution. `r` appends file contents to output. `R` reads one line at a time. `w` writes pattern space to its destination and `W` writes its first line. Supply a scratch destination for previews of scripts using auxiliary writes. Backups cover positional input files.

Addresses include one-based line numbers, the last-line address `$`, regular expressions delimited by slashes, inclusive ranges such as `2,5` and `/start/,/end/`, stepping such as `1~2`, relative ranges such as `/start/,+2`, and negation via `!`. Validate the address with the intended command and processing mode when migrating scripts. The [command tests](../tests/command_coverage.rs) and [streaming tests](../tests/streaming.rs) show exercised combinations.

The default mode uses PCRE-style syntax and dollar-sign replacement captures. It uses Rust’s regex engine, which does not support lookaround or backreferences inside the pattern. Replacement capture references work independently of that limitation. BRE mode converts escaped group and alternation syntax. BRE and ERE convert traditional numbered replacement references. For equivalent expressions and unsupported GNU sed features see the [migration guide](MIGRATION_GUIDE.md#regex-syntax).

## Backup storage

By default, each backup is stored in `~/.sedx/backups/ID/` with `operation.json` metadata and a separate gzip payload for each input file, including files with the same basename. New archives record absolute destinations, so rollback can run from a different working directory. Use the complete operation ID. If an unreadable archive prevents SedX from identifying the newest backup, choose a backup by ID.

Before replacing any files, restore checks the metadata, the archive layout, and each payload and destination. Symbolic links in archive entries and destination paths are rejected. Restore can recreate a missing file when its parent directory still exists. Invalid metadata, missing or corrupt payloads, and ambiguous archives leave the current files and the backup in place. Once validation succeeds, restore replaces each file individually. If a replacement fails, earlier replacements may already have completed and the backup stays available for retry.

Each new gzip payload records the operation ID, entry name, and absolute destination. This detects a disagreement between the payload and metadata. Coordinated replacement of both can evade the check. Keep the backup store and destination directories under your control during restore.

Older gzip and uncompressed archives remain usable when each payload maps to a single destination and the saved paths pass validation. Identical records for the same payload and destination are restored once. Older metadata is trusted for the recorded destination because its payloads lack an independent destination record.

| Command | Behavior |
| --- | --- |
| `backup list [-v]` | Lists backups, with optional metadata. |
| `backup show ID` | Displays metadata for the selected backup. |
| `backup restore ID`, `rollback [ID]` | Restores saved files to their recorded paths. `rollback` without an ID selects the newest backup. Successful restore removes the backup. |
| `backup remove ID [-f]` | Removes a backup, with confirmation unless forced. |
| `backup prune --keep=N` or `backup prune --keep-days=N` | Deletes backups outside the selected retention window without prompting. |
| `status`, `history` | Displays backup status and operation history. |

`SEDX_HOME` overrides the home directory used to resolve `.sedx/` for configuration and backups. Set it consistently across the complete workflow. `--backup-dir` and `backup.backup_dir` affect creation only in the current CLI. The management commands resolve the standard store under the selected home.

## Configuration

`sedx config` opens `~/.sedx/config.toml` in an editor. `sedx config --show` displays the effective configuration and `sedx config --log-path` prints the log path.

| TOML field | Default | Purpose |
| --- | --- | --- |
| `backup.max_size_gb` | `2.0` | Accepted setting. Backup creation uses a fixed warning threshold of 2 GiB. |
| `backup.max_disk_usage_percent` | `60.0` | Accepted setting. Backup creation uses a fixed limit of 60% of free space. |
| `backup.backup_dir` | Unset | Optional destination for backup creation. |
| `compatibility.show_warnings` | `true` | Enables compatibility warnings for default regex mode. |
| `processing.context_lines` | `2` | Accepted setting. Use the CLI context flags to override the displayed default. |
| `processing.max_memory_mb` | `100` | Size threshold used for streaming selection. |
| `processing.streaming` | `true` | Requests streaming for compatible scripts, including below the size threshold. |
| `processing.debug` | `false` | Enables debug logging. |

Use CLI flags to select regex flavor and diff context for an invocation. The configuration schema also accepts `compatibility.mode`.

Source and test entry points are linked from the [development guide](CONTRIBUTING.md).
