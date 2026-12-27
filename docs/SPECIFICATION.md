# SedX System Specification

This reference describes the current CLI. See the [user guide](USER_GUIDE.md) for workflows and [architecture](ARCHITECTURE.md) for implementation details.

Shell execution through the GNU sed command or substitution flag is
unsupported. See the [shell execution decision](SHELL_EXECUTION_DECISION.md).

## CLI

```text
sedx [OPTIONS] EXPRESSION [FILE ...]
sedx [OPTIONS] {-e EXPR | -f SCRIPT_FILE} ... [FILE ...]
sedx rollback [ID]
sedx history
sedx status
sedx backup <list|show|restore|remove|prune>
sedx config [--show|--log-path]
```

| Option | Behavior |
| --- | --- |
| `-d`, `--dry-run` | Computes and displays a file diff without applying it to the input files. Suppresses `w` and `W` writes, including on stdin. |
| `-i`, `--interactive` | Displays the diff and prompts once before editing inputs or writing script output files. |
| `-n`, `--quiet` | Suppresses default pattern-space output. In file mode, pattern-space prints select text for the file. See [output and reports](#output-and-reports). |
| `-l N`, `--line-length=N` | Sets the default display width for the `l` command. The default is 70. Zero disables wrapping. |
| `--context NUM`, `--no-context` | Controls the displayed diff context independently of which files are rewritten. `--no-context` sets it to zero. |
| `--json` | Emits structured file diffs on preview or apply. |
| `-e EXPR`, `-f SCRIPT_FILE` | Adds an expression or reads a script file. Both options can be repeated and mixed. SedX executes their commands in argument order. |
| `-B`, `-E` | Selects BRE or ERE syntax. They are mutually exclusive. |
| `--streaming`, `--no-streaming` | Requests streaming for compatible expressions or forces in-memory processing. |
| `--jobs N` | Prepares eligible files with up to N workers. Requires a positive integer. |
| `--backup-dir DIR` | Selects a custom destination when creating a backup. |
| `--no-backup --force` | Applies without saving a backup. Both flags are required. |

The default invocation with positional input files is apply. It computes a diff, creates a backup for a changing edit unless backups are disabled, and applies the changes. `--dry-run` exits before input-file apply and backup creation. Commands without a positional file read stdin and emit transformed text to stdout. File diff, confirmation, and backup flags apply to file mode. See the [working example](../README.md#quick-start).

Human-readable reports display control characters in file content, names and
scripts as visible escapes such as `\x1b`, `\r`, `\n` and `\t`. This also
applies to redirected reports and to command output shown inside a preview.
Stdin filter output, standalone command data, file contents and decoded JSON
values retain their original data.

## Processing modes

Compatible stdin scripts stream by default. SedX writes completed output lines while the input is open and stops reading when the script quits. A reached last-line address can wait for more input or EOF. Commands that read another line can also wait for that input.

Redirecting stdout to a file that the script also writes selects the in-memory processor, including when the two paths are hard links to the same file.

For streaming stdin, substitution writes to auxiliary files are held in temporary storage until processing reaches EOF or a quit command. If reading stdin fails before then, the destination files keep their original contents. Stdout can already contain completed lines. If writing stdout fails, SedX continues processing the auxiliary writes until EOF or quit and publishes them before reporting the failure. On Unix, a closed stdout pipe terminates the stdin filter with `SIGPIPE`.

`--no-streaming` or a script that requires an unsupported streaming operation, such as branching or reading an auxiliary file, selects the in-memory processor before reading stdin. It waits for EOF and retains the input and result in memory. Input larger than `processing.max_memory_mb` MiB (100 MiB by default) is rejected before allocation exceeds that byte ceiling; use a streaming-compatible script or raise the configured limit. `--streaming` requests streaming where supported.

For compatible file scripts the choice is:

1. `--no-streaming` selects in-memory processing.
2. `--streaming` or `processing.streaming = true` requests streaming regardless of size. The setting defaults to `true`.
3. With `processing.streaming = false` and neither CLI flag present, streaming starts at `processing.max_memory_mb` MiB (100 MiB by default), inclusive.

The threshold selects a processor. Memory also depends on line length, pattern and hold space, and report data. For example, each execution of `H` appends a newline and the current pattern space to the hold space, which can retain text from the entire input. See [batch resource limits](BATCH_RESOURCES.md).

## Apply and interruption

Both processors publish a changed positional file by renaming a prepared
file into its place. The edited path gets a new file identity. Other hard
links and open handles still refer to the original file. Each distinct
hard-link path given as an operand is edited independently. SedX applies
canonical duplicate paths once and retains the original file and its links
when the output bytes are unchanged. GNU sed's in-place mode can replace
unchanged files and apply edits repeatedly to duplicate path operands.

SedX checks the input snapshot and prepares the replacement before
publication. The replacement preserves Unix owner, group and mode, Linux
POSIX access ACLs, macOS extended ACLs, and the Windows read-only attribute,
owner, group and discretionary ACL where the filesystem supports ACLs.
Other metadata such as timestamps, general extended attributes and Windows
audit rules may differ. The replacement needs permission to create
and rename files in its parent directory as well as access to edit the input.

SedX sets the prepared file's metadata, synchronizes it, then rechecks the
input bytes against the snapshot before renaming. Errors before the rename
leave the original path intact. Each successful rename publishes the full
replacement. A process interruption can
leave earlier files in a batch updated and later files untouched. Ordinary
edits do not synchronize the directory entries after the rename, so
persistence of the new names after a system crash or power loss is not
guaranteed. A saved backup lets you restore the original inputs by ID.

An abrupt stop such as SIGKILL can leave edit scratch files beside inputs or under the system temporary directory. Rollback uses its own journal and recovery rules for restore staging. See [backup storage](#backup-storage) and [scratch file cleanup](BATCH_RESOURCES.md#verification-and-cleanup).

## Parallel file preparation

File preparation is sequential by default. With `--jobs N`, eligible
scripts contain only unaddressed substitutions with explicit, nonempty
patterns. SedX checks the entire script and input list first. Stdin,
addressed commands, reuse of a previous regular expression, file I/O and
batches containing multiple names for one inode use the sequential path.
Canonical duplicates still count once. The existing streaming selection
rules apply to each file.

`--jobs 1` prepares eligible files without starting worker threads and
uses the same failure policy as other values of N. SedX can use fewer
workers according to the number and size of remaining files, CPU
availability and descriptor limits. Zero, negative numbers, fractions,
missing values, and integers too large for the platform are CLI errors
with exit status 2.

File reports, explicit prints and writes follow operand order. Interactive
mode asks for confirmation once. SedX verifies the prepared inputs before
backup and again at each write. With `--jobs`, a missing operand or
preparation failure stops the batch before applying input edits or publishing
script output files, exits with status 1 and reports the error on stderr.
For file operands, both `--interactive` and `--jobs` stage outputs from `w`,
`W` and the substitution flag `w` under the shared scratch budget. SedX
publishes them after successful preparation and input edits, and only after
approval in interactive mode. SedX checks existing destinations and the
parent directories of new destinations before backup and again when opening
or creating each output. An interactive run also asks for confirmation when
only script outputs will be written, including when a destination will be
created or truncated to zero bytes. Declining or closing stdin discards the
prepared changes and returns the input processing status. If an apply fails
after writing begins, SedX reports the applied files, the failed file,
untouched destinations and the rollback command if a backup exists. JSON
output uses one document. An error after the interactive preview is reported
on stderr with the preview intact.
See [resource limits](BATCH_RESOURCES.md).

## File paths

Without `--jobs`, SedX reports missing positional inputs on stderr and continues with the remaining files. After completing the preview or applying the available edits, it exits with status 2. File reports include the inputs that were processed.

SedX checks all input paths before resolving them and checks `r`, `R`, `w`, and `W` operands even inside unselected groups. A symbolic link in any component, including a dangling final link, causes an error before processing starts. Use regular files. Output commands can create a new file in an existing directory.

When a regular source for `r` or `R` is missing or cannot be opened for reading due to permissions, the command adds no bytes and processing continues. A permission error on a positional input still causes a failure.

Absolute paths and relative paths such as `./data` and `../data` are supported. SedX checks components in order, so `link/../data` still fails if `link` is a symbolic link. Input operands that resolve to the same canonical path are processed once, in order of first appearance. Only inputs changed by the script are backed up and rewritten. Relative script paths start at the working directory. Scripts can access other directories and should be trusted. Restore retains its separate archive path restrictions.

Unix opens use `O_NOFOLLOW` for the final component. Windows opens use `FILE_FLAG_OPEN_REPARSE_POINT` and reject reparse points. Other platforms rely on metadata checks. Directory checks and the final rename are separate operations. Another process can still change a path between checks and use. Avoid directories writable by untrusted users. Hard links are outside this protection.

## Sed commands

| Operation | Syntax |
| --- | --- |
| Substitution | `s/pattern/replacement/flags`, with flags such as `g`, a match number, `i` and `p` |
| Character translation | `y/source/destination/` |
| Delete, print, quit | `d`, `p`, `q`, `Q` |
| Insert, append, change | `i text`, `a text`, `c text` or `c\text` |
| Escaped listing | `l`, `l N` |
| Hold space | `h`, `H`, `g`, `G`, `x` |
| Multiline pattern space | `n`, `N`, `P`, `D` |
| Group and branch | `{…}`, `:label`, `b`, `t`, `T` |
| File I/O | `r`, `R`, `w`, `W` |
| Line number, filename, clear pattern space | `=`, `F`, `z` |

The `c` command replaces each selected line, or an entire addressed range, with
the supplied text. For example, `2,4c Replacement` replaces lines 2 through 4
with one line. The command accepts text immediately after `c` or after spaces
and tabs. Use `c\text` to preserve leading spaces in the replacement. Semicolons,
hash signs and braces inside the replacement are literal. A physical newline
ends the replacement unless escaped with a backslash. A physical newline
immediately after `c` supplies an empty replacement. Ending the script source
after `c` and optional spaces or tabs reports missing text.

`y` maps each source character to the destination character at the same position in one pass. For example, `y/ab/bc/` changes `ab` to `bc`. The two fields must contain the same number of characters after decoding escapes such as `\n` and `\x41`. Use an alternate single-byte delimiter or escape it with a backslash inside either field. The fields are literal and the command takes no flags. In the `C` locale it maps individual bytes and the last pairing wins for repeated source bytes. On glibc, multibyte locales use the system locale to determine character boundaries in both fields and in the input. On other builds, multibyte translation uses UTF-8 boundaries. The first pairing wins for repeated source characters in multibyte mode. Use BRE or ERE when the transformation needs to preserve non-UTF-8 bytes.

`b` branches unconditionally. The record of successful substitutions starts clear at the beginning of each input cycle and clears when `n` or `N` successfully reads another line. `t` branches if a substitution has succeeded since the record was last cleared and `T` branches if none has. Each executed `t` or `T` clears the record after testing it, whether or not it branches.

On input `a\n`, `s/a/b/;t next;:next;t end;s/b/c/;:end` prints `c\n`. The first substitution changes `a` to `b`. The first `t` jumps to `:next` and clears the record, so the second `t` falls through and the next substitution changes `b` to `c`. With `T end` in place of `t end`, the second check jumps to `:end` and the output is `b\n`.

`r` appends file contents to output. When SedX processes a queued `r`, it writes any pending LF from the previous output record, even if the auxiliary file is empty or missing. `R` reads one line at a time and produces no output when there is no line to read. In quiet file mode, a script that can write to the input only through these reads preserves the input if the reads contribute no output. Preview and apply report no file changes and no backup is created. `w` writes pattern space to its destination and `W` writes its first line. Separate auxiliary outputs are prepared even when the script selects no lines. An output that refers to a positional input, including through a hard link, is left intact. An absent positional input is left absent. If the script selects a write to that destination, applying the script fails before editing the inputs. Explicit `--dry-run` suppresses auxiliary writes. Backups cover positional input files.

Addresses include one-based line numbers, the last-line address `$`, regular expressions delimited by slashes, inclusive ranges such as `2,5` and `/start/,/end/`, stepping such as `1~2`, relative ranges such as `/start/,+2`, and negation via `!`. Validate the address with the intended command and processing mode when migrating scripts. The [command tests](../tests/command_coverage.rs) and [streaming tests](../tests/streaming.rs) show exercised combinations.

On stdin and in both file processing modes, a regex end address is first checked on the visit after the range opens. The special range `0,/MARK/` starts open and can close on the first input line. A second visit on the same input line can close a range when a branch or `D` restarts execution. When the second line number precedes the first, as in `4,2p`, the range selects line four. Each command and each group maintains its own range state. Commands skipped by a branch or group address do not update their ranges. Range state starts fresh for each input file.

The GNU quit commands accept an optional decimal status. `q` finishes the current line's normal output before stopping. `Q` suppresses its automatic output. Both default to status 0. For example, with input `a\n`, `q5` writes `a\n` and returns 5, and `Q5` returns 5 with empty output. Here `\n` denotes a line feed. A command that is never reached does not set a status.

For positional files, an executed quit stops the batch after the current file, including with status 0. SedX finalizes reports and any permitted edits or backups for the processed files before returning the status. In file mode, quit can shorten or empty the current file even when the script has no other editing command. With input `aa\nbb\n`, `q` keeps `aa\n` and `Q` leaves an empty file. With `-n`, automatic output is disabled, so a quit script without explicit selection can leave an empty file. Ordinary-mode explicit prints remain in the report. SedX backs up changed files by default and preserves files whose bytes already match the result. Dry-run returns the same requested status with its preview and leaves the input files intact. Processing and output errors take precedence over a requested status.

In both file processors, `d` and `c` end the cycle, `q` stops input processing, and `n` or `N` stops the script when there is no next line. These exits also stop execution outside an enclosing group. At EOF, default output emits the current pattern space once, and `-n` keeps only output already selected or explicitly written. JSON reports each omitted trailing input line after `q` as a deletion. With `-n`, it also accounts for unprinted input at the point where `q` stops. A quiet script consisting only of reading or reporting commands, without a pattern-space print, leaves the input file intact. For such a script with `n` or `N`, JSON lists the suppressed physical input lines as deletions in both dry-run and apply. When the script selects output, JSON attributes suppressed lines to their original input positions, including repeated text. When `N` has joined input lines, `d` reports each discarded source line separately. For `c`, the first line of replacement text replaces the first discarded line of the pattern space, and the report lists additional replacement lines as additions and the remaining discarded source lines as deletions.

SedX validates regex addresses before executing any command, even for empty input, nested groups, negated ranges and endpoints that would never be reached. An invalid regex address produces a diagnostic and a nonzero exit status. Input files remain unchanged.

The `c` command emits one replacement when the selected range reaches its closing line. For example, `/MARK/,/MARK/c\replacement` replaces the two markers and the intervening lines with one line, and `4,2c\replacement` replaces line four. A range that opens at `$` and ends at a regex, a positive relative offset, or a line number beyond the input removes the final line without inserting replacement text, since its closing address requires a later line.

In GNU sed, `1~2` alone selects odd lines. In `1~2,4`, odd lines are possible starts of continuous ranges ending at line 4. On five lines, the first range includes lines 1–4 and the next starts and ends on line 5 because line 4 has already passed. With `$` as the end address, the first range extends to the last line. A negated change such as `1~2,4!c\X` replaces each line outside those ranges with `X`. On six lines, it replaces line 6.

A relative end address `+N` counts forward from the input line where the range actually opened. `~N` closes at the next multiple of `N`. A `c` with no address emits its replacement on every visit, including inside an addressed group. A range that remains open at EOF emits no replacement.

Separate consecutive commands with a semicolon or a physical newline. After the text of an `a`, `i` or `c` command, use a physical newline. Groups can nest up to 128 levels, as in `{p;{s/foo/bar/;p};p};p`. A semicolon or brace within a regex address or either substitution field is part of that field. For example, `s@foo@};@;p` replaces `foo` with `};` before running `p`.

Write consecutive commands as `s/foo/bar/;d` or `s/foo/bar/;/bar/d` when the next command has an address. The semicolon between commands is required even if the second substitution uses semicolons as field delimiters, as in `s/foo/bar/;1s;bar;baz;`.

Close both fields of each substitution. A second substitution joined without a semicolon is rejected before any edits, including when its pattern is still open, as in `{s/foo/bar/sXbar}`. Write `{s/foo/bar/;sXbarXbazX}` to run both substitutions.

In the default mode, legacy suffixes such as `sg` and `2s` are accepted at unambiguous command or group boundaries. In `s/foo/bar/sg;s/g/g/`, the semicolon separates the two substitutions. In `{{{s/foo/bar/2s}}}`, the braces close the nested groups and `2` selects the second match.

A pattern address after a substitution requires a semicolon and a command letter. An unfinished address such as `{s/foo/bar//xyz}` reports a missing closing delimiter before editing any input.

An ambiguous suffix is an error before any edits. For example, in `{s/foo/bar/2s; p; p; p}`, the semicolons after `2s` can also form the delimiters of an adjacent substitution. Write `{s/foo/bar/2; p; p; p}` to replace the second match and run three print commands. To run another substitution with `;` as its delimiter, write an explicit command separator before it, as in `{s/foo/bar/;2s;p;p;}`. A flag letter can also serve as a delimiter. In `{s/foo/bar/;sp;:xpBAZp}`, the first semicolon separates the commands and the second belongs to the pattern `;:x`. Omitting the first semicolon makes the script ambiguous.

A substitution command may end with LF or CRLF. A carriage return in the flag suffix must be immediately followed by a line feed in the same script argument or script file. An invalid suffix stops the script before any files are edited.

Use `s/FOO/bar/i;i\hello` to combine a case-insensitive substitution with an insertion.

The substitution flag `p` emits the pattern space immediately after a successful match, including a replacement with identical text. With default output enabled, file reports show these snapshots and the file receives the final pattern space. With `-n`, the snapshots are also part of the output written to the file, and `a` still writes its appended text. In a text preview, each substitution print appears once under the file path. In JSON, `printed_lines` contains the explicit prints, including any embedded newlines. File changes report the extra lines created by a multiline replacement as additions, including when `N` has joined input lines. The output from `n` precedes insertions for the next input line, even when the script ends with `q`. The JSON report uses output line numbers for substitution output, text written by `a` and `i`, and `c` replacements, including when a multiline replacement in an earlier cycle shifts those positions. Both file processors track where a pattern space and its output rows came from. A deletion keeps its one-based input position. Modified and added rows use their one-based output positions in JSON and the text diff. For a range ended by `c`, preceding discarded records are reported as deletions. The first replacement row takes its `old_content` from the first discarded record of the closing pattern space that has not already been printed. Additional replacement rows are additions at their output positions. Existing JSON fields and types are preserved. Earlier versions sometimes reported the input position for a stepped `c` replacement. A byte-identical result produces an empty change report and leaves the original file and its backup history intact.

The substitution flag `w filename` writes the current pattern space once after each successful substitution, including identical replacements. Other flags go before `w`. The operand runs to the end of the physical script line and can include spaces, semicolons and braces. Put the group's closing brace or the next command on a new script line. The file is created or truncated even if no substitution succeeds. It shares the output stream of any `w` or `W` command with the same filename. Script outputs are subject to input-file protection. Dry-run leaves them untouched.

The `l` command displays the current pattern space and leaves it available to subsequent commands. An embedded LF is displayed as `\n`, a tab as `\t`, and a backslash as `\\`. Other non-ASCII and nonprintable bytes without a named escape are shown as three octal digits after a backslash. The final `$` marks the end of the buffer, including when its last input record has no LF. When the next escaped byte would reach or exceed the display width, a backslash and a physical LF continue the listing. Each escape stays intact. A width after the command letter overrides the CLI width for that command, and `l 0` disables wrapping locally.

### Output and reports

In file mode, `--json` sends the file report to stdout. The resulting file and the report describe separate effects of the same script. On stdin, stdout carries script output.

If script loading, parsing or another startup check fails after SedX has identified a file-mode invocation, `--json` emits one report with `files: []`. SedX exits with status 1 and prints the cause to stderr. If a script file cannot be read, `expression` contains only the sources successfully loaded before that file, joined in command-line order. It is empty if the first source fails. After successful loading, startup failures report the full script in `expression`.

If applying the prepared changes fails before a report is sent, file-mode `--json` emits one failure report with the full script and `files: []`. If an interactive preview has already been sent, SedX reports the failure on stderr and exits with status 1.

In file mode, SedX defers default configuration creation and debug logging until file preparation completes. A script error during loading, parsing or preparation leaves the configuration and debug log untouched, including with `--no-backup --force`.

File-mode `--json` also stages auxiliary script output under the shared scratch budget. A preparation failure leaves those destinations untouched. In an ordinary run without `--jobs` or `--interactive`, SedX publishes the staged output after startup checks and before applying input edits.
On Unix, when `r` or `R` reads a staged destination, the destination's read permissions apply, including the permissions a new file inherits at creation.

The explicit prints from `l`, `p`, `P`, `=`, `F` and `s///p` appear in command order. When editing files, `l`, `=` and `F` report the escaped buffer, line number and filename without writing them into the file. With `--json`, each listing is one string in `printed_lines`, including any continuation newlines. With `-n`, pattern-space prints select the text to write. A selection with no output writes zero bytes. An empty pattern space writes one LF when its terminating separator is present. In LF mode, CR is part of the pattern space, and an unterminated record keeps its missing LF until the next output requires a separator. In quiet mode, SedX preserves a file if `F` reports its name, its pattern spaces are unchanged, no output is selected for writing, and the script contains neither `q` nor `Q`. If the script contains either quit command and selects no output for writing, the file can be emptied even when the quit address is never reached. For example, on a two-line file, `-n -e 'F;99q'` reports the filename twice and empties the file. The address `99` would stop processing on line 99. Multiple `a` commands queue text in command order. The queue is written after the current pattern output, including when `d` or `c` ends the cycle. When `N` successfully reads another input record, the pending append queue is written before the joined pattern space is emitted.

On the CLI, `F` prints `-` for standard input. For a file, it prints the spelling of the first accepted operand for that canonical path, including any leading `./`. Repeated operands that resolve to that path are processed once. JSON uses the operand spelling in `printed_lines` and the canonical path in `path`. Library calls without an input name continue to print `(stdin)` for standard input.

A closing brace can also serve as a substitution delimiter inside a group. In `{{s/foo/bar/;s};p};{{{p}}}`, the second substitution uses `;p` as its pattern and `;{{{p` as its replacement. Keep the semicolon before the second `s` to distinguish it from a legacy suffix followed by a group boundary. This also applies when the second substitution has a legacy suffix, as in `{s/foo/bar/;s};:x}}s};p`.

For `a` and `i`, write the text directly after the command, as in `1a text` or `1itext`. Spaces and tabs between the command and this inline text are skipped. All three commands `a`, `i` and `c` also accept a backslash introducing text on the same line or the next physical line. Use this form to preserve leading indentation. A backslash before a physical newline includes that newline in the text. A pair of backslashes writes one literal backslash. An unescaped newline ends the text, and semicolons and braces within the text are literal. Put a group's closing brace on a new line after the text.

The text accepts `\a`, `\f`, `\n`, `\r`, `\t` and `\v`, plus `\c` followed by a byte to form a control character. Hexadecimal `\x` takes up to two digits. Decimal `\d` and octal `\o` take up to three digits. Numeric values wrap to one byte. When there are no valid digits or the escape is unrecognized, the backslash quotes the following character. A control escape can consume the final LF of appended text. Use BRE or ERE for text that decodes to non-UTF-8 bytes. Those bytes are preserved in output and file rewrites, and JSON displays invalid UTF-8 with the replacement character.

For `a` and `i`, a physical newline immediately after the command and any spaces or tabs emits an empty line. Reaching the end of a script source at that point is an error. When the script ends immediately after the command's introducing backslash, `a` and `i` emit no text and `c` removes the addressed lines. When a physical newline follows that backslash and the script ends there, the command emits one empty line.

An unfinished text command can continue into the next script source when using multiple `-e` arguments or `-f` followed by `-e`. A backslash that escapes the end of a source contributes a newline to the pending text. Escape decoding runs after the text is complete, so a series of backslashes at that boundary can produce different bytes from the same series before a physical newline.

The `r`, `R`, `w` and `W` commands follow the same filename rules as the substitution flag `w`. Spaces and tabs immediately after the command or flag are skipped. The remaining bytes up to LF or the end of the script source form the filename, including trailing whitespace and any semicolon, brace, or backslash. For example, `w {one;two}.txt` writes to `{one;two}.txt`, and `r side;p` reads the file named `side;p`. Put the next command or group closing brace on a new line or in a separate script source.

In the default regex mode, top-level braced branch labels can contain semicolons. A closing brace at a command boundary ends its group. Braces inside regex addresses, substitution fields or operands that run to the end of the line belong to those arguments.

For an alternative address delimiter, write `\XpatternX` with `X` replaced by the chosen character. For example, `\#a,b#,\#end#p` uses only the comma between the addresses to separate the range endpoints. A space can serve as the delimiter, as in `\ foo p`. Substitution uses the character immediately after `s` as its field delimiter. A backslash before a delimiter inside a field prevents it from ending the field. Write any substitution flags directly after the closing delimiter, as in `s/foo/bar/g;d`.

The default mode uses PCRE-style syntax and dollar-sign replacement captures. It uses Rust’s regex engine, which does not support lookaround or backreferences inside the pattern. Replacement capture references work independently of that limitation. BRE and ERE use [byte-oriented matching](ARCHITECTURE.md#regular-expressions-in-scripts) with traditional numbered replacement references. Regex address modifiers I and M select case-insensitive and multiline matching. For equivalent expressions and unsupported GNU sed features see the [migration guide](MIGRATION_GUIDE.md#regex-syntax).

An empty regex in an address or substitution reuses the most recently
evaluated regex, including its matching options. A search updates that
history even if it finds no match. The history is shared by addresses
and substitutions across lines and files in one run. Using an empty
regex before any regex has been evaluated is an error. Specify matching
modifiers on the original regex.

### Substitution flags and replacement text

Without flags, only the first match on each line changes. Use `g` for all matches. A single number selects the occurrence, so `s/a/X/10` changes only the tenth match. Adding `g` changes that match and all later matches on the same line. For example, `s/a/X/2g` turns `aaa` into `aXX`. Default mode treats zero as global. BRE and ERE require a positive occurrence number. A missing occurrence leaves the line unchanged.

Use `i` or `I` to ignore case, `m` or `M` for multiline matching in BRE and ERE, and `p` to print changed lines. Unknown flags, a second number such as `2g3`, and numbers that exceed the platform's `usize` range fail before any file is rewritten.

- In default mode, `$&` and `$0` refer to the full match, and `$01` refers to capture 1. Both `$$&` and `$\&` write literal `$&`. Use `${1}bar` to append `bar` to capture 1, since `$1bar` is a single reference. For example, `s/(a)/$\1/` replaces `a` with `$a`. A standalone dollar next to an escaped dollar is literal. For example, `s/(a)b/$\$1/` replaces `ab` with `$$1`.
- In BRE and ERE, `&` and `\0` refer to the full match, `\&` is literal, and dollar signs are ordinary text.
- In all three modes, `\1` through `\9` consume one digit. For example, `\10` means capture 1 followed by a zero. `\n` inserts a newline and `\\n` writes a backslash followed by `n`.

Hexadecimal byte escapes in BRE and ERE replacement text insert literal bytes.
In those modes, `\U` and `\L` convert subsequent replacement text to upper
and lower case, respectively. `\u` uppercases the next character, `\l`
lowercases it, and `\E` ends case conversion. These directives apply to
literals, full matches and captured text in the replacement. A single-character
directive applied to an empty capture can carry over to the next replacement text.

On glibc Linux, case conversion uses the character mappings of the active
locale, with a fallback to `C` if the requested locale cannot be loaded.
The backend maps one character at a time and does not expand one character
into several. In the `C` locale, applying case conversion to non-ASCII
input can produce invalid UTF-8. On other builds, the portable backend
applies case conversion only to ASCII bytes.

The default mode supports four-digit Unicode escapes in replacement text.
It treats GNU case directives such as `\U` and `\L` as literal text.

The parser consumes the backslash quoting a field delimiter. In a pattern the resulting character follows the selected regex syntax. For example, `s|a\|b|X|` matches literal `a|b` with `-B` and either `a` or `b` with `-E` or the default mode. In replacement text the escaped delimiter is literal and ends any preceding capture reference. For example, `s$foo$a\$1$` writes `a$1`, and `s&foo&$\&&` writes `$&`. Semicolons and braces inside either field are data.


## Backup storage

On Unix, SedX creates new store and archive directories with mode `0700` and new payloads, metadata, lock and journal files with mode `0600`, subject to a more restrictive umask. The same permissions apply while the archive is being prepared. Existing directories and previously created archives keep their permissions. On Windows, access follows the host filesystem's ACL rules.

An edit stores one independent snapshot under `~/.sedx/backups/ID/` by default. SedX compresses the prepared input bytes with zstd level 1, streams a validation pass, and publishes the completed directory before changing the inputs. The version 2 `operation.json` records the timestamp, expression, absolute original paths, unique relative payload names, codec, original and compressed sizes, and BLAKE3 checksums. The decoded checksum also binds the bytes to the operation, entry and destination. Coordinated replacement of a payload and its metadata can evade these checks. Keep the store and destination directories under your control.

Restore validates the full layout, destinations, and all payloads before replacing the first file. Missing, truncated or corrupt payloads leave the current files and snapshot available. SedX rejects symbolic links and can recreate missing files when their parent directories exist. A journal allows the next operation that changes the store to resume a rollback interrupted during replacement. Retrying that rollback finishes the same operation. Recovery checks for changes and preserves the current files and snapshot if it detects a conflict. SedX requires read and write access to existing targets before replacing any file. Automatic recovery checks the bytes and access of pending targets before continuing. If required access is denied, SedX stops and retains the snapshot. An interrupted permission record from an older development build requires manual recovery. On Unix, staging starts with owner-only permissions. Existing targets retain their permissions, and recreated targets are accessible only to the owner. The snapshot is removed once all replacements succeed. Individual target replacements are visible as they happen. Mutating backup commands remove abandoned temporary journal records.

On local Unix filesystems that enforce ownership and access permissions, the effective user must own the store and its contents, and group and other write access must be absent. Modes such as `0700`, `0750` and `0755` are accepted when the rest of the path is protected. Ancestors must belong to root or the effective user and prevent another user from replacing the next component. A trusted sticky ancestor such as `/tmp` is supported. SedX checks the default and custom stores before creating a lock or changing store contents, then checks again after taking the lock. On macOS, SedX also refuses extended ACLs that grant write access or cannot be verified. Read-only backup commands report trust failures without writing to the store. Platforms without implemented ownership and effective write-access checks refuse backed-up edits, restore and destructive maintenance.

Version 1 bound gzip archives restore normally. Older gzip and raw legacy archives without a binding use the saved destination and require `--allow-legacy` with the full ID on `backup restore` or `rollback`. If an automatic rollback selects an unbound legacy archive, it stops without selecting an older archive. To resume an interrupted unbound restore, repeat the explicit restore with the full ID and flag. Duplicate legacy records for the same payload and destination restore once. An archive that reuses a legacy payload for different destinations is ambiguous and restore rejects it before writing. If an unreadable operation prevents SedX from choosing the newest backup, use an explicit ID.

[Metadata limits](BATCH_RESOURCES.md#configuration-and-recovery-records) apply to current and older archives. When a manifest exceeds its limit, list, history and status show the available information, report the offending record on stderr and exit nonzero. Status still counts the affected snapshot and its bytes. Pruning and automatic rollback stop. A good snapshot can still be inspected or restored by full ID. If an interrupted restore journal exceeds a limit, store mutations stop and preserve the journal, snapshot and current files.

For an older archive over the limit, preserve the complete snapshot for recovery outside the live store. Use a compatible reader in an isolated environment to recover its contents manually. Keep any associated journal and staged files together, and resolve the interrupted restore before resuming maintenance.

The store lock serializes snapshot publication and edits with restore, removal and pruning. After a successful backed-up edit, maintenance removes expired snapshots first, then the oldest remaining operations until both the byte and count limits fit. The last snapshot can expire. Size means the bytes of the compressed files plus archive metadata. An operation that alone exceeds the budget, or cannot be staged in available space, fails before rewriting the inputs. Existing snapshots are retained on that failure.

| Command | Behavior |
| --- | --- |
| `backup list [-v]`, `history` | Lists backups and operation history. |
| `backup show ID` | Displays metadata for the selected backup. |
| `backup restore ID`, `rollback [ID]` | Restores files to their recorded paths. Without an ID, rollback selects the newest backup. |
| `backup remove ID [-f]` | Removes a backup, with confirmation unless forced. |
| `backup prune` | Applies configured age, size and count limits immediately, without prompting. |
| `backup prune --keep=N` or `backup prune --keep-days=N` | Applies the explicitly selected count or age filter. With both, the age filter takes precedence. |
| `backup status`, `status` | Displays the store path, volume, count, retention limits, and scheduling information. Exits nonzero with a diagnostic for an untrusted store. |
| `backup schedule enable/disable/status` | Registers, removes, or inspects daily cleanup for the selected store. Repeating enable updates the executable and state directory for that store. |

`backup show` and `backup remove` prefer an exact ID and also accept a nonempty prefix that matches one backup. An ambiguous prefix fails before displaying metadata or prompting for removal. `-f` and `--force` skip only the removal prompt. Use `sedx backup list` to find the full ID. When supplying an ID to `backup restore` or `rollback`, use the full ID.

The global `--backup-dir DIR` overrides `backup.backup_dir` for file edits and backup management. `SEDX_HOME` selects the home containing `.sedx/` for configuration and the default store. A scheduled job records the absolute executable, store and configuration home. Changing the store path creates a separate registration. Disable the old registration with its original path before moving or uninstalling SedX.

## Configuration

`sedx config` opens a temporary copy of `~/.sedx/config.toml` in an editor, using a commented template if the file is absent. It saves the text atomically after the editor exits successfully and the TOML and settings pass validation. If the editor or validation fails, SedX discards the temporary copy and preserves the original file. `sedx config --show` displays the effective configuration. `sedx config --log-path` prints the selected debug log path without creating or changing any files or directories.

The path occupies one line. Paths with control characters, non-UTF-8 bytes, or a leading double quote use double quotes and backslash escapes. For example, a newline in a directory name is printed as `\n` inside the quotes. Unquoted paths are printed verbatim.

On Unix, SedX prefers `/var/log/sedx.log` when the directory is writable and the log can be safely created or appended to, including when `SEDX_HOME` is set. Otherwise it selects `<SEDX_HOME>/.sedx/sedx.log` or `~/.sedx/sedx.log` when `SEDX_HOME` is unset or empty. With debug logging enabled, SedX appends to the selected log or creates it if needed. If opening it fails, SedX warns on stderr and continues without debug logging.

Configuration reads and edits are limited to 1 MiB, including the edited copy. SedX reports oversized files and preserves the original bytes. If the original exceeds the limit, save a copy and reduce the working file to the allowed size.

| TOML field | Default | Purpose |
| --- | --- | --- |
| `backup.max_size_gb` | `2.0` | Total snapshot size in decimal GB (2,000,000,000 bytes by default). |
| `backup.keep_days` | `7` | Snapshot expires once its age exceeds this many 24-hour days. |
| `backup.keep_operations` | `50` | Maximum retained operations. |
| `backup.max_disk_usage_percent` | `60.0` | Legacy field accepted for existing configurations. Staging uses actual available bytes. |
| `backup.backup_dir` | Unset | Optional storage path for edits and backup management. |
| `compatibility.show_warnings` | `true` | Enables compatibility warnings for default regex mode. |
| `processing.context_lines` | `2` | Accepted setting. Use the CLI context flags to override the displayed default. |
| `processing.max_memory_mb` | `100` | Size threshold for streaming selection and byte limit for buffered stdin input. |
| `processing.streaming` | `true` | Requests streaming for compatible scripts, including below the size threshold. |
| `processing.debug` | `false` | Enables debug logging. |

Use CLI flags to select regex flavor and diff context for an invocation. The configuration schema also accepts `compatibility.mode`.

Source and test entry points are linked from the [development guide](CONTRIBUTING.md).
