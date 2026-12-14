# Migrating from GNU sed

## Preserve the output mode

A GNU sed invocation with a filename normally sends transformed text to stdout. Passing a filename to SedX selects file mode, where an ordinary substitution writes back to that file. Identify which result your script needs before changing the command.

| Intent | GNU sed | SedX |
| --- | --- | --- |
| Transform on stdout | `sed 's/foo/bar/' file.txt` | `sedx -B 's/foo/bar/' < file.txt` |
| Extract matching lines | `sed -n '/ERROR/p' app.log` | `sedx -B -n '/ERROR/p' < app.log` |
| Inspect an edit | Compare GNU sed output with the source | `sedx -B --dry-run 's/foo/bar/' file.txt` |
| Edit the file | `sed -i 's/foo/bar/' file.txt` | `sedx -B 's/foo/bar/' file.txt` |
| Edit with recovery | `sed -i.bak 's/foo/bar/' file.txt` | Apply as above, then use the backup ID with `sedx backup restore ID`. |
| Run an ERE substitution on stdout | `sed -E 's/(foo\|bar)/baz/' file.txt` | `sedx -E 's/(foo\|bar)/baz/' < file.txt` |

SedX uses `-i` for interactive confirmation. It stores backups in its backup store instead of writing adjacent `.bak` files. For the complete workflow, see [preview, apply, and restore](../README.md#quick-start).

## Regex syntax

Keep the original flavor at first. Use `-B` for a GNU sed script with no regex flag and `-E` for a script using `sed -E`. Compare output on representative fixtures before switching to the default PCRE-style syntax.

The following commands all produce `barfoo` on stdout when `file.txt` contains `foobar`.

```bash
sedx -B 's/\(foo\)\(bar\)/\2\1/' < file.txt
sedx -E 's/(foo)(bar)/\2\1/' < file.txt
sedx 's/(foo)(bar)/$2$1/' < file.txt
```

BRE uses escaped groups and alternation (`\(…\)`, `\|`). ERE and the default mode use unescaped groups and alternation. In default mode use `$1`, `${name}` and `$0` for numbered captures, named captures and the full match. Quote expressions to protect dollar signs from the shell.

## Compatibility limits

SedX does not implement `y` (transliterate), `l` (escaped listing), `e` (run a shell command), `-z` (NUL-separated input), `-s` (separate inputs), or GNU replacement case conversion such as `\U` and `\L`. Keep GNU sed for scripts that rely on these features or require exact GNU behavior. In PCRE-style expressions, use `\b` for a word boundary and test the behavior on your inputs.

Test multiline and hold-space scripts and scripts mixing output commands with default output before using them on real data. In particular, a substitution addressed by two patterns (such as `/start/,/end/s/old/new/`) can fail to parse. Use a numeric range when the line boundaries are known, or retain GNU sed for that script. See the [command list](SPECIFICATION.md#sed-commands) and [examples](EXAMPLES.md).

## Upgrading an older SedX installation

Save a copy of `~/.sedx/config.toml` if you have local settings. Check the [changelog](../CHANGELOG.md) and [release notes](https://github.com/InkyQuill/sedx/releases) for the versions you are moving between. For older scripts that depend on BRE or ERE, select that flavor explicitly. Rehearse preview, apply and restore on a copy before upgrading an automation that edits important files.
