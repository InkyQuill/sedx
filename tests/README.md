# SedX Tests

## Running Tests

Run these commands from the repository root.

```bash
# Run all tests (unit + integration)
cargo test

# Run one integration-test binary
cargo test --test command_coverage
cargo test --test diff_output
cargo test --test pipeline
cargo test --test atomic_writes
cargo test --test backup_rollback
cargo test --test streaming
cargo test --test regex_flavors
cargo test --test errors
cargo test --test property_tests

# Opt-in slow tests (e.g. 100 MB streaming)
cargo test -- --ignored
```

## Completion installer on Linux

Run `bash scripts/check-completions.sh` with Bubblewrap, Cargo, Bash, Zsh, and
Fish installed. It checks cleanup in a disposable checkout, user and system
installation, repeat installation, and Makefile installation with `DESTDIR`.
It uses a PowerShell command stub to check the source copy and profile command
handoff. The stub does not execute PowerShell profile code.

## Rewrite and backup I/O on Linux

Run `python3 scripts/measure-rewrite-io.py BASELINE_SEDX CANDIDATE_SEDX` with
two local builds and GNU sed. Set `TMPDIR` to a disposable directory on the
volume to measure. The probe counts bytes returned by libc reads and writes
on data files. It samples temporary file sizes, allocated space and open
descriptors after those calls. Descriptor samples are observations and do
not replace the low-limit checks in `scripts/check-parallel-prepare.py`.
Use `--lines` for larger fixtures and `--stride` for sparse edits.

The default fixture has 10,000 lines containing `alpha` followed by LF and a
final `alpha` without LF. GNU sed uses its default BRE mode and SedX uses
`-B`. The script `s/alpha/omega/` substitutes the first literal `alpha` on
each line with `omega`. The slashes delimit the pattern and replacement.
Both processors must produce the exact GNU sed bytes on apply, preserve
the input during preview, and restore the original bytes when rolling back.

For this fixture, the optimized edit reads four fewer full 60,005-byte
scratch passes without a backup and five fewer with a backup. The zstd
payload is read once during creation and once during rollback. The original
snapshot still feeds the exact bytes used for comparison and backup. The
prepared result remains available after preview for independent checks at
publication and replacement.

Hash work can be counted from the corresponding code paths. Let `N` be the
60,005-byte input and output size, and `C` the compressed payload size.
The counts cover file data and exclude the destination-binding prefix.

| Operation | Baseline hashed bytes | Candidate hashed bytes |
|---|---:|---:|
| Preview | 0 | 0 |
| Apply without backup | 6N | 6N |
| Apply with backup | 11N + C | 11N + 2C |
| Rollback | 7N + C | 7N + C |

The additional `C` hashes the bytes accepted by the encoder output writer.
Independent readback checks both those compressed bytes and the decoded
original. The write-side and readback digests therefore detect a change
after the data left the writer.

## Native regex compilation under memory pressure

On 64-bit glibc Linux, run `cargo test --locked --test native_regex_memory`.
The test gives each SedX child five seconds and 96 MiB of virtual address
space (`RLIMIT_AS`) in the `C` locale. It checks successful compilation,
the native out-of-memory diagnostic on stdin and in both file processors,
and file and backup preservation for apply and preview. Run it with an
ordinary build. Instrumented builds that reserve large address ranges may
fail to start within the test limit.

The fixture comes from a comparison with GNU sed 4.10. On input bytes
`61 0a` (an `a` followed by LF), the ERE substitution below replaces the
first match with `X`. The two slashes delimit the pattern and the final
slash ends the replacement. Each `+` repeats the preceding expression one
or more times, starting with the literal `a`.

```sh
printf 'a\n' | LC_ALL=C timeout 5s prlimit --as=100663296 --core=0 -- sed -E 's/a++++++++++++++/X/'
printf 'a\n' | LC_ALL=C timeout 5s prlimit --as=100663296 --core=0 -- sed -E 's/a++++++++++++++++++/X/'
```

In the recorded run, GNU sed and SedX both printed `X` followed by LF and
returned 0 at 14 repetitions. At 18 both returned 1 with empty stdout and
reported memory exhaustion. The resource threshold depends on the glibc
version, architecture and build. The test limit applies only to its child
processes. In production, a supervisor can impose a process-wide address-space
limit and timeout when running scripts in a constrained environment. SedX
can report a failed native allocation when glibc returns a compilation error
and enough memory remains to emit the diagnostic.

## Interrupted rewrite integration

On Linux, run `python3 scripts/check-abandoned-rewrites.py target/debug/sedx`
after a debug build to check interrupted edits in both processors. The
streaming case observes populated spools through `/proc` before sending
SIGKILL. The in-memory case waits at the apply prompt. Both exercise a new
edit and exact-path cleanup while a second SedX invocation is active.

## Native backup scheduler integration

GitHub Actions runs the scheduler integration on its stable macOS and Windows
runners as a non-blocking check. Run it locally from an account with an active
user scheduler. Linux requires a systemd user manager for this test.

```bash
cargo test --locked --test backup_schedule -- --ignored --nocapture
```

The test registers a temporary job for an isolated store with spaces in its
path, updates the executable, runs cleanup through the native scheduler, and
verifies that disabling removes the job. The macOS run uses LaunchAgent's
launch-on-load behavior. The Windows and Linux runs start the registered job
through their schedulers. Hosted CI does not exercise sleep or logout.

## Integration Test Files

| File | Description |
|------|-------------|
| `command_coverage.rs` | Core sed command coverage (s, d, p, q, i, a, c, hold space, flow control) |
| `diff_output.rs` | Diff formatting and dry-run output |
| `pipeline.rs` | stdin/stdout pipeline mode |
| `atomic_writes.rs` | File replacement, hard-link identity, permission preservation, symlinks, write failures and interruption |
| `backup_rollback.rs` | Backup creation and rollback functionality |
| `streaming.rs` | Streaming processing, including groups and EOF boundaries |
| `regex_flavors.rs` | PCRE/ERE/BRE regex mode behaviour |
| `errors.rs` | Error handling: bad expressions, missing files, permissions |
| `processor_parity.rs` | Range state across stdin and both file processors |
| `property_tests.rs` | Generated checks for parser and processor behavior |
| `gnu_sed_diff.rs` | Fixed GNU sed byte fixtures across stdin and both file processors |

## Replaying substitution properties

Run `cargo test --locked --all-features --test property_tests` to replay the
committed proptest seeds and generate new cases. Keep
`property_tests.proptest-regressions` alongside the suite. Pure substitution
properties compare the cycle output with literal replacement. File properties
also read back the bytes written by each processor, including files with
and without a final newline. The preview properties check that preview leaves
the input copy intact and that the reported lines match a separate file after
applying the same command.

## Recheck compatibility

Run the differential suite from the repository root with GNU sed 4.10 and
the `C` and `en_US.utf8` locales:

```bash
SEDX_REQUIRE_GNU_SED=1 cargo test --locked --all-features --test gnu_sed_diff -- --nocapture
```

Set `SEDX_GNU_SED` to an absolute executable path if GNU sed 4.10 is
installed under a different name. The required run fails if the binary or
UTF-8 locale is unavailable. The regular Cargo suite checks recorded GNU results without invoking sed.
On glibc Linux, generate en_US.UTF-8 before running the recorded cases.

CI builds GNU sed 4.10 with `./configure --without-included-regex` so
both executables use the runner's glibc for BRE and ERE. GNU sed's default
configure probe can select its bundled regex library instead. This affects
the range from `a` to `é` in the `en_US.utf8` case in `live_regex_matrix`.
With glibc, `z` falls outside the range. With the bundled library, it
matches. SedX on glibc follows the former behavior in both dialects.

The live suite repeats all 12 byte-loss cases in both dialects under C and
available C, English and Russian UTF-8 locales. It checks captures, class
escapes, multiline flags, previous-pattern reuse and adjacent valid and
invalid bytes against the installed GNU sed. File checks verify the processor
reported in JSON as well as edited bytes. The invalid-input recovery test
also checks preview, apply and rollback.

The [fixed corpus](fixtures/gnu_sed/cases.json) includes 20 stepped-range
cases, 12 BRE audit cases, six BRE/ERE address and delimiter controls, six
insertion combinations, five GNU text syntax cases, an explicit line-number
print, five neighboring controls and 11 record and output cases. It also checks escaped listings, width options,
UTF-8 and invalid bytes, addressed groups, and ordering with other output commands. The report
logs each ID, input, locale, dialect and argument vector, with the first differing
byte offset and final LF for byte differences. Each file run uses a fresh file. GNU sed writes its
transformed data to stdout. SedX writes transformed bytes to disk and reports
explicit prints in the JSON `printed_lines` array. The suite also checks
preview and apply, backup payloads, rollback and identity of unchanged files.

The insertion cases cover inline text with and without the command's
backslash, multiline text, and groups containing both insertion and append.
An unescaped physical newline separates the text from the next command.
The line-number control runs both script forms through
all three SedX routes. The test runner requires the audited IDs and controls
independently of the fixture records. Both script forms are mandatory for the line-number control.

For a new case, add an ID, source task, locale, dialect, input, scripts and
the GNU sed 4.10 observation. JSON strings represent UTF-8 bytes and arrays
represent raw bytes. Include expected file bytes and explicit prints when
applicable. Use small fixed scripts without external commands or file I/O.
An exception records the exact current observation for one case and route,
with the responsible task ID under `known`. A changed result or newly
passing exception fails the suite. Remove the corresponding exception when
fixing a case and rerun the required comparison. The self-test deliberately
alters one expected byte and checks the failure message.

Use the CLI test suites for quiet mode, multiple expressions, multiline
commands, and backup behavior. When comparing an older script, keep a small
fixture with the original input and compare bytes on stdout or disk. Run
compatible expressions with both `--streaming` and `--no-streaming`.
For a Unicode smoke check, this expression should print `MODIFIED こんにちは`.

```bash
printf 'Hello こんにちは\n' | cargo run --locked -- 's/(Hello|こんにちは)/MODIFIED/'
```

Historical phase reports are available in Git. For current command behavior
and migration caveats, see the [specification](../docs/SPECIFICATION.md#sed-commands)
and the [migration guide](../docs/MIGRATION_GUIDE.md#compatibility-limits).

## Manual pre-release fuzzing

The `fuzz/` workspace uses `cargo-fuzz` and libFuzzer. It is separate from the
root Cargo workspace, CI and `cargo test`. Install the tools once:

```bash
rustup toolchain install nightly
cargo install cargo-fuzz --locked
```

Run both targets for 60 seconds each, one target for five minutes, or the local
harness tests:

```bash
bash tests/tools/fuzz.sh all 60
bash tests/tools/fuzz.sh parser 300
bash tests/tools/fuzz.sh execution 300
bash tests/tools/fuzz.sh test
```

The runner seeds `fuzz/corpus/` from `fuzz/seeds/` and applies the keyword
dictionary in `fuzz/dictionaries/sed.dict`. Generated corpora, artifacts and
build output are ignored by Git. The two targets are:

- **Parser** exercises valid and invalid scripts in BRE, ERE and PCRE. A normal
  parse error is expected for malformed input. Scripts are limited to 512 bytes.
- **Execution** keeps the dialect, script and input bytes together for replay.
  Scripts are limited to 128 bytes, eight commands and 512 input bytes. The
  allowlist contains groups, `s`, `y`, `d`, `z`, `h`, `g`, `x`, `p`, `P`, `=`,
  `l`, `a`, `i`, `c`, `q`, `Q`, `n`, `N`, `D` and labels. It excludes shell
  execution, file I/O, branches and combinations that can repeatedly grow hold
  space. Fresh processors must agree, and literal global substitutions are
  checked against an independent result on stdin and through both file
  processors. Temporary copies isolate all file writes.

Every execution input starts with `B`, `E` or `P`, followed by the script, a NUL
byte and the raw input. Pass generated scripts as arguments or corpus bytes;
never evaluate them as shell source.

### Compare a fuzz corpus with GNU sed

Run the differential runner with GNU sed 4.10 installed. It checks the seed
corpus and, when present, the generated execution corpus:

```bash
bash tests/tools/fuzz.sh differential
SEDX_FUZZ_LOCALE=en_US.utf8 bash tests/tools/fuzz.sh differential
```

Set `SEDX_GNU_SED` to an absolute executable path if necessary. The default
locale is `C`. The runner uses the same decoder and command allowlist as the
execution target. It compares exit status and stdout on stdin, then exit status
and exact file bytes through `--no-streaming` and `--streaming` when the file
channels are equivalent. Explicit output commands are compared on stdin because
GNU `sed -i` writes explicit prints into the edited file, while SedX reports
them separately in ordinary file mode. Quit tests also compare file truncation,
preview, backups and exit status. Successful runs
also compare stderr; status 1 or 2 must produce a diagnostic, although its wording
may differ. Explicit `q`/`Q` exit codes can be silent. Each external process has
a five-second timeout. PCRE cases are
skipped because GNU sed has no matching PCRE mode. Explicit corpus files or
directories can be supplied after `differential`.

Repeated runs can agree on the same wrong answer. For a confirmed difference,
keep the artifact and add a small regression with the GNU reference command,
locale, dialect, expected bytes and exit status.

### Replay and minimize a failure

LibFuzzer writes failures under `fuzz/artifacts/<target>/`. Replay and minimize
one from the repository root:

```bash
bash tests/tools/fuzz.sh replay execution fuzz/artifacts/execution/crash-HASH
cargo +nightly fuzz tmin execution fuzz/artifacts/execution/crash-HASH
```

### Sanitizer regression

The committed `fuzz/seeds/execution/ere-literal-global` input covers an
AddressSanitizer heap-buffer-overflow report in `regexec`. It represents this
ERE substitution:

```bash
printf 'a\nz\n' | target/debug/sedx -E 's/a/z/g'
```

`s/a/z/g` replaces every `a` with `z` on each input line, so the expected output
is `z\nz\n`. `LocaleRegex::search` now gives `regexec` accessible NUL-terminated
storage while keeping the original `REG_STARTEND` bounds, then restores the
input buffer. Replay the regression directly:

```bash
bash tests/tools/fuzz.sh replay execution fuzz/seeds/execution/ere-literal-global
```

For functional fuzzing without AddressSanitizer, set
`SEDX_FUZZ_SANITIZER=none` in the run command.

### GNU upstream tests

With a GNU sed checkout, run its table-driven `misc.pl` suite through the manual
compatibility shim:

```bash
GNU_SED_SRC=/path/to/sed bash tests/tools/gnu_sed_upstream.sh
```

The default checkout is `../tmp/sed`. The runner first establishes the GNU
baseline, then invokes SedX with BRE as the default dialect. The shim maps file
operands to stdin so that transformed bytes remain on stdout. It rejects `-i`,
`--posix`, `-z`, `-s` and multi-file inputs where a non-final file lacks LF;
those cases are not evidence of SedX behavior.

At GNU commit `a179e7a`, the GNU baseline passed all 57 `misc.pl` cases.
SedX passes 53, including `subwrite`, which checks the substitution flag `w`.
Three cases use the rejected `-z` or `--posix` options, and `noeolw`
hits the multi-file shim boundary.
The full upstream `make check` requires bootstrapping the checkout and its empty
`gnulib` submodule; this runner does not claim to replace it.

### Origin of the suite

On 2026-12-16 we closed Kandev task `c59e6850-8a9b-4884-865b-ce8dea3a74d8`
without merging the prototype. The current suite reconstructs that experiment
from Git and adds the planned GNU sed comparison.

The archived implementation session reported saving and replaying a deliberately
induced test failure. It also reported that AddressSanitizer stopped in `regexec`
on a BRE example. The cause remained unresolved. Automated safety checks
interrupted the session before the full corpus runs and GNU sed comparison could
be verified. The experiment established neither a confirmed SedX defect nor a
compatibility result.

## Processing benchmarks

Use Linux with Python 3 and GNU sed. Build the baseline revision first and
save its binary outside the build directory. After building the candidate,
run the comparison from the repository root.

```bash
cargo build --release --locked
bench_dir=$(mktemp -d)
cp target/release/sedx "$bench_dir/base"
# Build the candidate after changing the implementation.
cargo build --release --locked
python3 -B tests/tools/processing_profile.py --baseline "$bench_dir/base"
```

Omit `--baseline` to measure the current release build alone. For a smoke
test use `--case dense --mode modern --mib 1 --runs 1`. Both filters can
be repeated. By default each workload uses approximately 2 MiB of stdin
and runs in modern, BRE and ERE modes. The suite covers one long line,
short lines without matches, frequent literal replacements, a grouped
pattern with literal output, ASCII transliteration, previous-pattern reuse
and scripts with three or 100 different patterns.

The runner uses a private temporary directory and SedX home, fixes
`LC_ALL=C`, and compares every output byte with GNU sed (BRE for `-B`,
ERE for `-E` and equivalent modern patterns). A nonzero exit, diagnostics
or an output mismatch stop the run. After one warm-up per binary it
alternates execution order and reports median elapsed milliseconds,
input MiB/s and sampled peak resident MiB over five runs. Timings include
CLI startup and output to a temporary file. Very short runs may finish
between memory samples. Use the file profiler below to measure actual
streaming and in-memory file edits.

## Shell Tools

Performance and profiling tools live in `tests/tools/`:

```bash
bash tests/tools/benchmark.sh          # Benchmark against GNU sed
bash tests/tools/generate_large_files.sh  # Generate large test files
```

The benchmark uses a private directory under `TMPDIR` (default `/tmp`) for
its input files, SedX state, and temporary files from child processes.
Set `BENCHMARK_LINES=10` for a smoke run with ten lines per input. Run
`python3 tests/tools/test_benchmark.py` to check isolation and cleanup,
including overlapping runs and interruptions.

See the [streaming memory profile](../docs/STREAMING_MEMORY_PROFILE.md) for the
manual Linux peak-RSS benchmark, commands, disk requirements and results.

To compare two Linux release builds on substitutions, run
`python3 tests/tools/substitution_profile.py BASE CANDIDATE --scratch DIR --malloc`.
Use an existing scratch directory on disk. The script checks the selected
processor and compares edited bytes with GNU sed under `LC_ALL=C`. Each JSON
line reports one combination of dialect, processor, match density, record
width and replacement type. A warm-up precedes five timed runs per binary.
The reported RSS peak is sampled from SedX's Linux process status. Metric
pairs are ordered base, candidate.
`--malloc` runs a separate allocation profile with glibc's `libmemusage.so`.
