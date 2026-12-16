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
| `atomic_writes.rs` | File replacement, permission preservation, symlink handling |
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

## Shell Tools

Performance and profiling tools live in `tests/tools/`:

```bash
bash tests/tools/benchmark.sh          # Benchmark against GNU sed
bash tests/tools/memory_profile.sh     # Memory profiling for streaming
bash tests/tools/generate_large_files.sh  # Generate large test files
```
