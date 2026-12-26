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

Use stdin to preview the output of a quit command. For example, `sedx -B 'q' < file.txt` prints through the first line and stops. Passing `file.txt` as a positional argument instead applies the same truncation as GNU `sed -i 'q' file.txt`. A capital `Q` skips the first line as well and can empty the file. Use `--dry-run` to see the file diff before applying it.

Both tools replace the named file when an edit changes its content. Other
hard links keep pointing to the original file. SedX keeps the same inode when
the resulting bytes are unchanged and applies an edit only once per canonical
path. GNU sed may replace an unchanged file and process a repeated path again.
See [apply and interruption](SPECIFICATION.md#apply-and-interruption).

## Regex syntax

Keep the original flavor at first. Use `-B` for a GNU sed script with no regex flag and `-E` for a script using `sed -E`. Compare output on representative fixtures before switching to the default PCRE-style syntax.

The following commands all produce `barfoo` on stdout when `file.txt` contains `foobar`.

```bash
sedx -B 's/\(foo\)\(bar\)/\2\1/' < file.txt
sedx -E 's/(foo)(bar)/\2\1/' < file.txt
sedx 's/(foo)(bar)/$2$1/' < file.txt
```

In BRE substitution patterns, bare `+`, `?`, `|`, `()`, and `{}` match literal characters. Use `\+` and `\?` for repetition, `\|` for alternation, `\(…\)` for capture groups, and `\{m,n\}` for intervals. Inside a bracket expression such as `[+?]`, these characters are class members.

If one of these characters is also the substitution delimiter, a backslash quotes it as a literal. For example, `s/a+b/X/` and `s+a\+b+X+` both match `a+b` in BRE. Use a different delimiter to spell the operator, as in `s/a\+b/X/`. Delimiters can occur inside bracket expressions, as in `s/[a/]/X/`.

In GNU sed, a backslash inside a bracket expression can itself be
a range endpoint. A hyphen inside the class needs no delimiter quoting.
Put a literal hyphen first or last in the class, as in `[-az]` or `[az-]`.

Older SedX releases could treat bare BRE punctuation as operators. Update affected substitutions to use escaped BRE operators or select `-E` for ERE syntax. ERE and the default mode use unescaped groups and alternation. In default mode use `$1`, `${name}` and `$0` for numbered captures, named captures and the full match. Quote expressions to protect dollar signs from the shell.

### Replacement case conversion

Use BRE (`-B`) or ERE (`-E`) for GNU sed's replacement case directives.
On glibc Linux with the `C.UTF-8` locale, these commands produce `ÉЯA`
and `éяa` respectively, each followed by a newline.

```bash
printf 'éяa\n' | LC_ALL=C.UTF-8 sedx -B 's/.*/\U&/'
printf 'ÉЯA\n' | LC_ALL=C.UTF-8 sedx -E 's/(ÉЯA)/\L\1/'
```

In the first command, `.*` matches the whole line and `\U` uppercases the
text inserted by `&`. In the second, the ERE parentheses capture `ÉЯA` and
`\L` lowercases the text inserted by `\1`. The single quotes preserve the
backslashes for SedX.

Use an installed UTF-8 locale for UTF-8 input on glibc Linux. The `C` locale
processes bytes and can produce invalid UTF-8 when converting non-ASCII input.
An unavailable locale falls back to `C` on this backend. Other builds use
ASCII-only case conversion in BRE and ERE. In the default PCRE-style mode,
`\U` and `\L` are literal text. For example, omitting `-B` from the first
command produces `\Uéяa` followed by a newline.
See [substitution flags and replacement text](SPECIFICATION.md#substitution-flags-and-replacement-text).

## Compatibility limits

SedX does not implement `e` (run a shell command), `-z` (NUL-separated input), or `-s` (separate inputs). Keep GNU sed for scripts that rely on these features or require exact GNU behavior. In PCRE-style expressions, use `\b` for a word boundary and test the behavior on your inputs.

Use `s/pattern/replacement/w file` to also write the result of each successful substitution to a separate file. Put the next command on a new script line.

Test multiline and hold-space scripts and scripts mixing output commands with default output before using them on real data. On stdin and in both file processing modes, `/start/,/end/s/old/new/` applies the substitution throughout the selected range, including its endpoints. See the [command list](SPECIFICATION.md#sed-commands) and [examples](EXAMPLES.md).

A range can also address a branch. With input lines `x`, `start`, `x`, `end`, `x`,
the script `/start/,/end/b;s/x/X/` leaves the middle three lines intact and
changes the first and last lines to `X`. The two slash-delimited patterns
and comma select the range including both markers. Within that range, `b`
with no label skips the remaining command for the current line. Outside it,
the command after the semicolon replaces the first `x` with `X`. File runs
with branches use the in-memory processor, including with `--streaming`.

The GNU sed substitution flag that executes the result is also unsupported.
See the [shell execution decision](SHELL_EXECUTION_DECISION.md) for all
three forms and the criteria for reconsidering support.

## Upgrading an older SedX installation

Save a copy of `~/.sedx/config.toml` if you have local settings. An existing `processing.streaming = true` requests streaming below the size threshold. See [processor selection](SPECIFICATION.md#processing-modes) and [legacy backup formats](SPECIFICATION.md#backup-storage). Check the [changelog](../CHANGELOG.md) and [release notes](https://github.com/InkyQuill/sedx/releases) for the versions you are moving between. For older scripts that depend on BRE or ERE, select that flavor explicitly. Rehearse preview, apply and restore on a copy before upgrading an automation that edits important files.
