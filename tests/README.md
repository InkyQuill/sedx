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

## Integration Test Files

| File | Description |
|------|-------------|
| `command_coverage.rs` | Core sed command coverage (s, d, p, q, i, a, c, hold space, flow control) |
| `diff_output.rs` | Diff formatting and dry-run output |
| `pipeline.rs` | stdin/stdout pipeline mode |
| `atomic_writes.rs` | Atomic write, permission preservation, symlink handling |
| `backup_rollback.rs` | Backup creation and rollback functionality |
| `streaming.rs` | Large file streaming (constant-memory processing) |
| `regex_flavors.rs` | PCRE/ERE/BRE regex mode behaviour |
| `errors.rs` | Error handling: bad expressions, missing files, permissions |
| `property_tests.rs` | Generated checks for parser and processor behavior |

## Recheck compatibility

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
