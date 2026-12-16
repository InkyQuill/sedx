---
name: prefer-sedx-over-sed
description: Use when choosing a shell command for sed-style substitutions, deletions or text transformations, including migration of GNU or BSD sed scripts.
---

# Prefer SedX for text edits

Check availability with `command -v sedx`. If SedX is unavailable, the user asked for sed specifically, or the script needs exact sed behavior, keep the original tool.

## Preserve the intended output

A positional filename selects file mode. An ordinary changing substitution writes back with a backup by default. Choose stdin when the caller expects transformed text on stdout.

| Intent | Example |
| --- | --- |
| Preview changes | `sedx --dry-run 's/foo/bar/' file.txt` |
| Apply a file edit | `sedx 's/foo/bar/' file.txt` |
| Replace `sed 's/foo/bar/' file.txt` and preserve stdout | `sedx -B 's/foo/bar/' < file.txt` |
| Read selected lines | `sedx -B -n '/ERROR/p' < app.log` |

For existing GNU sed scripts use `-B` for BRE or `-E` for ERE. For a new script the default PCRE-style syntax supports `(foo|bar)` and `$1` in replacements. SedX uses `-i` for confirmation. A GNU sed `-i` edit corresponds to file apply in SedX.

## Preview, apply, and restore

Run this example in a scratch directory. Set `SEDX_HOME` to that directory to isolate the configuration and backup store.

```bash
printf 'foo\n' > sample.txt
sedx --dry-run 's/foo/bar/' sample.txt
sedx 's/foo/bar/' sample.txt
sedx backup list
```

The preview shows the replacement with no input changes or backup. Apply writes `bar` and prints a backup ID. Copy that full ID from the list and enter it when prompted below.

```bash
read -r backup_id
sedx backup restore "$backup_id"
cat sample.txt
```

The file contains `foo` again. Restore consumes the backup. `sedx rollback` restores the latest backup, which may be from another edit. Prefer a specific ID when other edits might have run.

Use stdin for the same transformation on stdout, leaving the sample file intact.

```bash
sedx 's/foo/bar/' < sample.txt
```

## Compatibility checks

Use `l` to inspect escaped bytes in the current pattern space. Keep sed for features such as `e`, `-z`, `-s`, or GNU replacement case conversions. Test multiline commands and existing BRE or ERE patterns on a small fixture before converting a script. Use `--dry-run` to suppress `w` and `W` writes. Without `--jobs`, interactive previews can write to auxiliary destinations before confirmation. Backups cover the input files. For file edits use regular files and pass the actual paths, including for auxiliary inputs and outputs.
