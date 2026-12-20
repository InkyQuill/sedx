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

Scripts using `w` or `W` have separate output files. Use `--dry-run` to check paths without writing those outputs. Interactive previews without `--jobs` can still write them before confirmation. With file operands and `--jobs`, SedX stages the outputs and publishes them after confirmation and successful input edits. Input-file backups do not cover them. Edits and script operands reject symbolic links, including linked directories. Use the actual path to a regular file. See the [file path rules](SPECIFICATION.md#file-paths).

## Backup System

For a file edit with the default settings, SedX stores the original input under `~/.sedx/backups/` and prints a backup ID. One backup can cover multiple input files. Keep the ID of the operation you want to undo.

```bash
sedx backup list
sedx history
sedx status
```

Use `sedx backup show ID` to inspect a backup and `sedx backup remove ID` to remove it. Both commands prefer an exact ID and also accept a unique prefix. If a prefix is ambiguous, use a longer prefix or copy the full ID from `sedx backup list`. Removal asks for confirmation unless you pass `--force`.

Use the full ID with `sedx backup restore ID` or `sedx rollback ID`. Use `sedx rollback` to restore the most recent backup. Restoring overwrites the backed-up inputs with their saved contents and removes the consumed backup after a successful restore. Existing files must be readable and writable for SedX to replace them. If access is denied during restore or recovery, SedX stops and keeps the backup.

An older gzip or raw backup without a destination binding requires `sedx backup restore ID --allow-legacy` or `sedx rollback ID --allow-legacy`. Inspect the destinations with `sedx backup show ID` and verify the archive's provenance before using the flag. Use the same full ID and flag to finish an interrupted legacy restore.

On Unix, keep the store and its contents owned by your account and prevent group or other write access. Keep the parent path protected from replacement. If SedX reports an untrusted store, verify your copies against a known source and copy only verified complete operation directories into a new private store. Changing permissions on the old directory cannot establish the provenance of its existing archives. Retain the original copies until you have verified the restored files.

SedX also checks its configuration when you pass `--backup-dir`. If the configuration directory or its `config.toml` is untrusted, use a fresh private state directory as well. Choose two unused paths under a protected parent you own, for example:

```bash
RECOVERY_HOME="$HOME/sedx-recovery-state"
RECOVERY_DIR="$HOME/sedx-recovery-backups"
mkdir -m 700 "$RECOVERY_HOME" "$RECOVERY_DIR"
```

After copying the verified operation directories into `RECOVERY_DIR`, set `ID` to the full operation ID. Inspect the destinations and then restore:

```bash
SEDX_HOME="$RECOVERY_HOME" sedx --backup-dir "$RECOVERY_DIR" backup show "$ID"
SEDX_HOME="$RECOVERY_HOME" sedx --backup-dir "$RECOVERY_DIR" backup restore "$ID"
```

For an older archive without a destination binding, inspect any absolute payload reference to the original store and adjust it in the copied metadata to the filename inside the copied operation directory. After checking the destinations with the same `backup show` command, run:

```bash
SEDX_HOME="$RECOVERY_HOME" sedx --backup-dir "$RECOVERY_DIR" backup restore "$ID" --allow-legacy
```

Backed-up edits and destructive backup commands require a platform with store trust checks. The current checks cover Unix. Platforms without implemented ownership and effective write-access checks report an error.

SedX normally keeps up to **7 days**, **2 GB** (2,000,000,000 bytes), and **50 operations**. After a backed-up edit, it removes expired snapshots and then the oldest snapshots until the size and count fit. `sedx backup prune` runs the same policy immediately. To apply only a count or age filter, use `sedx backup prune --keep=10` or `sedx backup prune --keep-days=7`. Pruning deletes without prompting.

If a snapshot cannot fit by itself, the edit fails before changing the input. Free space or change the limits with `sedx config`. Use `--no-backup --force` when you have another way to recover the input.

An interruption can leave part of a batch applied. Use the backup ID for that edit to recover the original inputs. See [apply and interruption](SPECIFICATION.md#apply-and-interruption) for file and scratch behavior.

### Daily cleanup

Interactive release installers offer user-level daily cleanup. Set `SEDX_BACKUP_SCHEDULE=0` to skip the prompt or `SEDX_BACKUP_SCHEDULE=1` to request registration in an unattended install. Set `SEDX_BACKUP_DIR` for the installer to register a custom store. You can also configure `backup.backup_dir` or pass `--backup-dir` to any of the commands below.

```bash
sedx backup schedule enable --backup-dir "/path/to/snapshots"
sedx backup status --backup-dir "/path/to/snapshots"
sedx backup schedule disable --backup-dir "/path/to/snapshots"
```

- Linux registers a persistent systemd user timer. Missed calendar runs are caught when the user manager starts again. With no available user manager, SedX can register a daily user crontab entry. Plain cron requires a running daemon and does not catch up missed runs.
- macOS uses a LaunchAgent in the current GUI session. It runs on login and on the daily calendar schedule. A scheduled event missed during sleep can run on wake.
- On Windows, scheduled cleanup requires a build with store ownership and ACL checks. Existing registrations can be disabled.

Status shows the last recorded scheduled cleanup and the next run when the scheduler exposes one. Disabling the job or declining registration leaves cleanup after backed-up edits and manual pruning available. Before removing SedX, run the disable command for each registered store. Use the same `SEDX_HOME` and `--backup-dir` for editing, inspecting, restoring, and scheduling an isolated store.

## Configuration

Run `sedx config --show` to inspect settings, `sedx config` to edit the TOML file, and `sedx config --log-path` to locate the log. See the [configuration reference](SPECIFICATION.md#configuration) for fields and defaults.

## Large files

File edits stream compatible scripts even on small inputs with the default settings. To stream only at or above the configured threshold, set `processing.streaming = false`. See [processor selection and memory use](SPECIFICATION.md#processing-modes).

## Troubleshooting

- If output is a diff when your script expects text, redirect the input with `< file.txt` and omit the positional filename.
- If a migrated script matches different text, try the [original regex flavor](MIGRATION_GUIDE.md#regex-syntax).
- If a backup is absent, confirm that you applied a change and are using the same `SEDX_HOME`. Check whether the edit wrote backups to a custom directory.
- If a command does not behave as expected, compare a small fixture with the examples and capture the command, output, and `sedx --version` for a bug report.

### Temporary files after an interrupted edit

SedX normally removes its working files on success, cancellation, or error.
On Unix, SedX unlinks streaming edit logs and report spools before filling
them. On Windows, it opens these spools with delete-on-close. The operating
system frees their space when the last handle closes, even if the process
was killed. On Unix an interruption at creation can leave an empty
`.sedx-spool-*` entry.

Prepared copies and files staged for replacement need names. SedX keeps
them in per-run `.sedx-rewrite-*` directories beside edited files. A batch
can share a directory across several inputs. These directories are created
with owner-only permissions on Unix and inherit the parent's access rules
on Windows. An interrupted run can leave a complete original and a partial
or complete rewrite there. Treat both as sensitive. A later run uses fresh
working files and leaves existing entries alone.

To reclaim space from a confirmed abandoned rewrite:

1. Establish which exact directory and files the interrupted invocation
   created. Use records from that run, such as a filesystem trace, or an
   inventory taken while observing a single invocation in a private working
   directory. Record the paths and filesystem identities (device and inode
   on Unix, volume and file ID on Windows) of the directory and its files.
   Names, timestamps, and a PID alone are insufficient.
2. Confirm that the recorded invocation and its workers have exited. Work
   only in a directory you control, with other writers excluded from the
   paths being checked and removed. Compare the current directory and each
   entry with the recorded identities without following symlinks or
   reparse points. Stop if anything is missing, replaced, linked, or
   unrecognized, or if you cannot verify ownership.
3. Remove only those individually verified regular files by exact path,
   then remove the empty working directory. If anything fails, report the
   exact remaining path and error. Leave any unverified entries in place.
   With insufficient space and no record of the interrupted run, free
   known files elsewhere or move the next edit to a filesystem with room.

Older versions could leave `.tmp*` entries. Staged script outputs and older
streaming edits can leave standalone `.sedx-scratch-*` files. Apply the same
provenance checks to individual entries. Avoid wildcard
cleanup. Keep the backup store, its archives and metadata, and restore
journals and their staging files available for normal recovery. If the
interruption happened during apply, inspect the edited files and use the
backup if needed.

See [examples](EXAMPLES.md) for more workflows and [the specification](SPECIFICATION.md#cli) for available flags.
