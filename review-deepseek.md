# Deep code review: `origin/main...HEAD`

## Result

I found **10 concrete issues** in the changed code. The new test suites and
clippy checks pass, but the parser/processor changes leave several GNU sed 4.10
compatibility gaps, one file-mode rewrite conflict, and one JSON failure-report
bug that existing tests do not exercise.

| # | Area | Finding | Severity |
|---|---|---|---|
| 1 | Parser | Inline `#` comments after commands/flags/labels are rejected or included in names | High |
| 2 | Parser | `q[exit-code]` and `Q[exit-code]` are rejected and exit statuses are lost | High |
| 3 | Parser | `c TEXT` without a backslash is rejected in `-e` expressions | Medium |
| 4 | Parser | Label names longer than 8 characters are rejected, unlike GNU sed 4.10 | Medium |
| 5 | Parser | `r`/`R` filenames are trimmed and split at `;`, reading the wrong file or running extra commands | High |
| 6 | Processor | File mode treats `q`/`Q` (and quiet `n`/`N`) as no-ops instead of matching GNU `sed -i` output | High |
| 7 | Processor | `F` prints `(stdin)` and canonical absolute paths instead of `-` and the operand path | Medium |
| 8 | Processor | `r` of an empty/missing file drops GNU's terminating LF on an unterminated last line | Medium |
| 9 | Processor | `r` of an unreadable file errors, while GNU sed and SedX's own `R` ignore it | Medium |
| 10 | CLI/JSON | Batch script-read failures emit `"expression":""` even when `-e` supplied a script | Medium |

I also found one documentation contradiction (`docs/MIGRATION_GUIDE.md:42`)
listed under Notes.

### Verification performed

- `cargo test --all-targets --locked --quiet`: all test binaries passed.
- `cargo clippy --locked --all-targets --all-features -- -D warnings`: passed.
- Differential checks against `/usr/bin/sed` (GNU sed 4.10), using stdin and
  fresh real files in both `--streaming` and `--no-streaming` modes where
  relevant.
- Random differential runs: about 1,200 parser/execution scripts against GNU
  sed and about 1,000 stdin-vs-file parity checks. The issues below are the
  differences that survived those runs; the random runs otherwise showed
  strong parity for BRE/ERE execution.

## Findings

### 1. Inline `#` comments after most commands are not parsed

**Files:** `src/parser/mod.rs:478-486`, `src/parser/substitution.rs:25-45`,
`src/parser/flow.rs:6-14`

GNU sed treats `#` as a comment through the end of the line after a complete
command (or after substitution flags). SedX only does this for `l`, and for
`y` accidentally through its tail handling.

```sh
# p prints the current pattern space in addition to the automatic output.
printf 'a\n' | sed 'p#comment'
# GNU:  a\na\n
printf 'a\n' | sedx -B 'p#comment'
# SedX: parse error: unexpected content after 'p' command
```

```sh
# Replace the first 'a' with 'b'; '#comment' is a comment after the flags.
printf 'a\n' | sed 's/a/b/#comment'
# GNU:  b\n
printf 'a\n' | sedx -B 's/a/b/#comment'
# SedX: parse error: unknown substitution flag '#'
```

The same root cause breaks label definitions:

```sh
# Define label 'foo' (GNU strips the # comment), then branch to it.
printf '' | sed -e ':foo#c' -e 'b foo'
# GNU:  exit 0
printf '' | sedx -B -e ':foo#c' -e 'b foo'
# SedX: Error: Undefined label: foo  (it parsed the label as 'foo#c')
```

**Impact:** valid GNU scripts fail before processing any input, and labels
followed by comments resolve to the wrong name. The parser needs a shared
"end of command" comment rule for fixed commands, `s` flags, labels and
branches while still preserving `#` inside fields and in `a`/`i`/`c` text.

**Test gap:** existing tests cover `l # comment` and `y` comments, but not
comments after `p`, `d`, `s`, labels, branches, `q`, `=`, etc.

---

### 2. `q` and `Q` exit-code suffixes are rejected

**Files:** `src/parser/commands.rs:44-68`, `src/command.rs:66-69`,
`src/file_processor/in_memory.rs` (`CycleResult::Quit` handling always returns
`Quit(0)`), `src/main.rs` (always returns `ExitCode::SUCCESS` unless a
processing error is reported).

GNU sed extends `q`/`Q` with an optional decimal exit code:

```sh
# q prints the pattern space and quits; the suffix 5 sets process status 5.
printf 'a\n' | sed 'q5'
# GNU:  stdout a\n, status 5
printf 'a\n' | sedx -B 'q5'
# SedX: parse error, status 1
```

`Q5` suppresses the pattern-space output and exits 5 in GNU sed; SedX rejects
it the same way. `1q5` is also rejected although GNU accepts an addressed
`s///`/branch/quit with an exit code.

**Impact:** scripts relying on `qN`/`QN` for status propagation cannot run at
all, and even after accepting the syntax SedX would need to carry the code
through `Command::Quit`/`Command::QuitWithoutPrint` and `main` instead of
hard-coding success.

**Test gap:** the corpus only uses bare `q`/`Q`; no test checks exit codes.

---

### 3. Inline `c TEXT` without a backslash is rejected in `-e` expressions

**Files:** `src/parser/mod.rs:374`, `src/parser/commands.rs:153-170`

GNU sed accepts `c` text on the command line without a backslash, just like
`a` and `i` (while the backslash form remains available for leading
indentation). The new parser only takes the inline path for `a`/`i`, or for
`c` when the source came from a script file or starts with `\`.

```sh
# 'c' replaces the selected line (all lines here) with 'hello'.
printf 'a\n' | sed 'c hello'
# GNU:  hello\n
printf 'a\n' | sedx -B 'c hello'
# SedX: parse error: invalid change command format
```

`sedx -B -e 'c\hello'` works, and a `-f` script containing `c hello` works,
so the behavior is inconsistent between `-e` and `-f` sources.

**Impact:** valid GNU one-liner migrations fail depending on whether the
script came from `-e` or `-f`. The `ch == 'c'` condition should use the same
inline-text path as `a`/`i` (with the same EOF/newline handling).

**Test gap:** `parser_regressions.rs` exercises `a`/`i` inline and `c` with
backslash forms, but not `-e 'c TEXT'` without a backslash.

---

### 4. Branch-label length limit is wrong for GNU sed 4.10

**Files:** `src/parser/flow.rs:30-42` (and the error hint in the same file)

The parser enforces a maximum of 8 characters and claims this is GNU
compatibility. GNU sed 4.10 accepts longer labels:

```sh
# Define a 9-character label; ':name' is a no-op label definition, 'p' prints
# the pattern space in addition to automatic output.
printf 'a\n' | sed ':abcdefghi;p'
# GNU:  a\na\n, status 0
printf 'a\n' | sedx -B ':abcdefghi;p'
# SedX: parse error: label name 'abcdefghi' is too long (max 8 characters)
```

**Impact:** scripts with descriptive label names that work in GNU sed 4.10
are rejected. Remove the limit (or match whatever the reference GNU build
enforces), and update the error hint/documentation accordingly.

**Test gap:** no regression tests for labels longer than 8 characters.

---

### 5. `r`/`R` filenames are trimmed and split at `;` outside a range

**Files:** `src/parser/io.rs:31-43` and `106-118` (`filename_part.trim()`),
`src/parser/mod.rs:431` (only reads `r`/`R` to LF when `comma.is_some()`)

GNU sed reads the `r`/`R` filename as the rest of the physical line (to LF or
source EOF), preserving trailing spaces and semicolons. SedX trims surrounding
whitespace and currently splits `r`/`R` at `;`/`}` when there is no comma in
the address.

```sh
# Linux shell setup; 'side ' is a filename with a trailing space.
printf 'SPACE\n' > 'side '
printf 'TRAIL\n' > side
# 'r side ' appends the named file after the input line.
printf 'a\n' | sed 'r side '
# GNU:  a\nSPACE\n  (opened the file named "side ")
printf 'a\n' | sedx -B 'r side '
# SedX: a\nTRAIL\n  (.trim() changed the filename to "side")
```

```sh
printf 'SEMI\n' > 'side;p'
# GNU reads the whole line after r as the filename "side;p".
printf 'a\n' | sed 'r side;p'
# GNU:  a\nSEMI\n
printf 'a\n' | sedx -B 'r side;p'
# SedX: a\na\nTRAIL\n
# It parsed 'r side' as one command and 'p' as a second command, printing
# the pattern space an extra time and reading the wrong file.
```

**Impact:** a script can silently read a different file, and a semicolon that
GNU treats as part of a filename can become an extra command with side
effects. This is more than a diagnostic difference. The filename scanner
should consume the line for every `r`/`R`, with the existing brace-pair
handling preserved where SedX intentionally supports literal braces.

**Test gap:** `file_commands_preserve_braces_in_filenames` tests brace-pair
names, but not trailing whitespace or semicolons outside braces.

---

### 6. File mode treats quit-only scripts as no-ops instead of matching GNU `sed -i`

**Files:** `src/file_processor/common.rs:574-580`,
`src/file_processor/in_memory.rs:804-805,831`,
`src/main.rs:233-236`, and the conflicting expectation at
`tests/command_coverage.rs:1289-1298`

In normal sed semantics, `q` prints/keeps output up to the quit point and
stops; GNU `sed -i` therefore replaces the file with that output, discarding
unprocessed lines. SedX explicitly preserves the input when `effects.quit` is
set and no other edit was recorded.

```sh
# Two-line file: aa and bb.
printf 'aa\nbb\n' > g; cp g x
sed -i 'q' g          # line 1 is printed, then q stops; file becomes aa\n
sedx -B --force --no-backup 'q' x
# GNU g:  aa\n
# SedX x: aa\nbb\n  (report says no changes)
```

With `-n` (suppress automatic output), GNU's file becomes empty for `q` and
`Q`; SedX still leaves both lines. The same preservation path affects `n`/`N`
under `-n` when there is no explicit print:

```sh
printf 'aa\nbb\n' > g; cp g x
sed -i -n 'q' g       # GNU g: empty file
sedx -B -n --force --no-backup 'q' x
# SedX x: aa\nbb\n
```

The existing test comment at `tests/command_coverage.rs:1291-1292` says
"the unreachable substitution and print cannot authorize a rewrite", so this
is currently codified as intended SedX behavior. That conflicts with the
project's GNU-sed precedence rule: `q` is a file-output effect even without a
prior substitution, and GNU sed's resulting file must be the reference. The
test expectation should be corrected and a regression added for both normal
and `-n` modes. `FileEffects::preserves_input` should not preserve a file
solely because execution stopped early; it should compare the actual output
against the input as it does for other plain edits.

---

### 7. `F` reports the wrong names for stdin and relative file operands

**Files:** `src/file_processor/in_memory.rs:1019-1026`,
`src/file_processor/streaming.rs:640,1063`, `src/main.rs:266`

`F` prints the current input filename for each input line. GNU sed prints `-`
for stdin and preserves the operand spelling for files; SedX prints `(stdin)`
and canonical absolute paths because `main.rs` canonicalizes operands before
processing.

```sh
# F prints the input filename; automatic output also prints the line 'a'.
printf 'a\n' | sed 'F'
# GNU:  -\na\n
printf 'a\n' | sedx -B 'F'
# SedX: (stdin)\na\n
```

```sh
# With -n, suppress automatic line output; --dry-run and --json only report
# metadata, and F still reports one filename per input line.
printf 'a\n' > f
cd dir-containing-f
sed -n 'F' ./f
# GNU:  ./f\n
sedx -B -n --dry-run --json 'F' ./f
# SedX printed_lines: ["/absolute/path/to/f\n..."] (canonical path)
```

**Impact:** scripts that compare `F` output, logs, or JSON `printed_lines`
against GNU sed see different bytes for stdin and for relative or
non-canonical paths. The CLI should retain the operand spelling for `F` while
using canonical paths internally for security checks if needed.

**Test gap:** `print_filename_emits_current_input_path` only checks that the
output contains the basename of an absolute input path; `F` on stdin and
relative operands are not tested.

---

### 8. `r` of an empty or missing file drops the terminating LF on an unterminated last line

**Files:** `src/file_processor/in_memory.rs:1582-1592` (`read_side_file`
returns `None` for missing or empty files), `resolve_appends`
`1594-1603` (only queues an append when `Some`)

```sh
# Input line 2 ('b') has no final LF. '2r empty' addresses line 2 and asks
# GNU sed to append the empty file after it.
touch empty
printf 'a\nb' | sed '2r empty' | xxd
# GNU:  61 0a 62 0a   (a\nb\n)
printf 'a\nb' | sedx -B '2r empty' | xxd
# SedX: 61 0a 62      (a\nb, missing LF)
```

The same happens with `2r missing` and with `r` on every line. GNU emits the
terminating newline for the selected unterminated record when the `r` command
runs, even though the appended file has no content; SedX only emits a newline
when an append actually produces bytes. This is an exact-output-byte mismatch
and also matters for file rewrites of files without a final newline.

**Test gap:** `r` fixtures use terminated inputs and non-empty files.

---

### 9. `r` of an unreadable file fails where GNU sed ignores it

**Files:** `src/parser/io.rs:37`, `src/path_policy.rs:119,203-220`,
`src/file_processor/in_memory.rs:1582-1586`

`R` already has `read_line_source_or_absent` to swallow
`NotFound`/`PermissionDenied` like GNU sed. `r` only validates the path and
then calls `open_input` directly, so an existing regular file without read
permission aborts the whole run.

```sh
# Mode-000 regular file, run as a user that cannot read it.
echo x > secret; chmod 000 secret
printf 'a\n' | sed 'r secret'
# GNU:  status 0, output a\n  (silently ignores unreadable r source)
printf 'a\n' | sedx -B 'r secret'
# SedX: status 1, Error: Cannot open regular file: secret: Permission denied
```

**Impact:** GNU scripts that opportunistically `r` an optional/permission-
restricted file stop with an error in SedX. The same absent/inaccessible
policy used for `R` (while still rejecting symlinks/path-policy violations)
should apply to the open failure of `r`.

**Test gap:** `unreadable_r_source_preserves_edits_and_prior_output` tests
only `R`; there is no unreadable `r` regression.

---

### 10. Batch JSON startup failures lose the supplied expression

**Files:** `src/main.rs:43-44`, `src/cli.rs:476-478`

When `parse_args` hits a script-file read failure in the batch JSON path, it
returns `BatchScriptReadError` after the expression has been discarded.
`main` then calls `report_startup_error(..., "", true, true)`, emitting an
empty expression in the JSON document.

```sh
# '-e' supplies the script 's/a/b/' (replace first a with b);
# '-f missing.sed' is an unreadable script file in the same batch;
# 'f' is the input file and '--jobs 2' selects batch preparation.
printf 'a\n' > f
sedx --json --jobs 2 -e 's/a/b/' -f missing.sed f
# status 1, stdout:
# {"expression":"","files":[]}
# stderr:
# Cannot load batch script: Failed to read script file: missing.sed ...
```

**Impact:** automation consuming the JSON failure document cannot identify
which expression failed and may treat the report as a different invocation.
Carry the expression/source state in the error or read script files after
building the argument record so the JSON header can still contain the supplied
expression.

**Test gap:** the existing script-file failure tests run without the
`--json --jobs` batch path and assert stderr/status only.

## Notes

### Documentation contradiction for case conversion

`docs/MIGRATION_GUIDE.md:42` (added in this range) says:

> SedX does not implement ... full Unicode replacement case conversion such
> as `\U` and `\L`.

That is true for the default PCRE-style path, but BRE/ERE (`-B`/`-E`) do
implement `\U`/`\L` through the locale regex backend, including non-ASCII
text, and this is explicitly asserted by `tests/gnu_sed_diff.rs:527-533`
(for example `s/.*/\U&/` on `éяa\n` produces `ÉЯA\n` like GNU sed). The
migration guide should scope the limitation to the default mode (and note
the platform/locale limits) rather than saying `\U`/`\L` are absent.

### Areas that held up under inspection

- The new `ScratchBudget`/`ScratchFile` reservation accounting, staged-output
  verification, and `PreparedRewrite` reopen checks have careful error paths
  and passed the targeted tests.
- The locale-regex C shim's locale activation, compile lock, `REG_STARTEND`
  bounded matching, and NUL preservation looked sound under the differential
  tests I ran.
- Streaming vs in-memory parity for the random non-printing scripts I checked
  was clean, including ranges, `N`/`D`/`P`, holds, transliterations, and
  Unicode case conversion in the locales available here.
