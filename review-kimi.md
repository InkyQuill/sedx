# SedX security review

## Scope and result

Reviewed the current `main` working tree: CLI argument handling, path policy, in-memory and streaming processors, native locale-regex bindings, backup/restore transactions, scheduler integration, configuration, logging, and security tests. The review covered the whole implementation rather than only a branch diff.

No critical or high-severity issue was confirmed. Four findings follow: two medium-severity availability/integrity issues and two low-severity hardening issues.

| Severity | Location | Finding |
| --- | --- | --- |
| Medium | `src/path_policy.rs:55`, `src/path_policy.rs:184`, `src/path_policy.rs:248`, `src/path_policy.rs:482` | Parent-directory replacement races can redirect reads, truncation, or replacement after validation |
| Medium | `src/main.rs:165`, `src/file_processor/in_memory.rs:742`, `src/file_processor/in_memory.rs:894` | Stdin is fully buffered with several additional full-size copies |
| Low | `src/main.rs:983`, `src/main.rs:999` | Ambiguous backup-ID prefixes select the first match; forced removal can delete the wrong snapshot |
| Low | `src/backup_manager.rs:1343` | Backup metadata is read and deserialized without a size or entry-count limit |

## Findings

### 1. Medium: path validation and use are vulnerable to parent-directory replacement races

**Primary locations**

- `src/path_policy.rs:55-85` walks path components and rejects symlinks.
- `src/path_policy.rs:184-200`, `src/path_policy.rs:248-256`, and `src/path_policy.rs:482-503` subsequently reopen the path by name.
- `src/file_processor/in_memory.rs:528-560` opens and truncates script outputs.
- `src/backup_manager.rs:1194-1214` checks destinations and then replaces them by path.

`O_NOFOLLOW` on Unix and `FILE_FLAG_OPEN_REPARSE_POINT` on Windows protect the final component. The preceding directory walk is a separate operation. An attacker able to modify a checked parent directory can use this sequence:

1. SedX validates the real parent and finds no symlink.
2. Before `options.open(path)`, the attacker renames that parent and places a symlink to another directory at the same path.
3. The open follows the replaced parent. The final filename can still be an ordinary regular file, so the final-component check succeeds.
4. SedX reads or modifies a file in the redirected directory with its own privileges.

The same class of gap exists between destination verification and path-based rename during restore. Canonicalization in `src/main.rs:253-267` also occurs separately from validation, so it does not close the race.

The non-deferred `w`/`W` path is especially sensitive because `src/file_processor/in_memory.rs:559-560` truncates the opened output during processing. `r`/`R` opens can similarly disclose bytes from a redirected source through normal output.

**Preconditions and impact**

The attacker needs write/rename access to a parent directory in the operand or script path and must win a local race. Impact is reading, truncating, or replacing another file accessible to the SedX process. This matters most when SedX handles paths in shared directories or runs with more privileges than the attacker.

**Recommended fix**

Carry directory handles from validation into use instead of resolving the path twice:

- On Unix, open each parent component with `openat`/`O_NOFOLLOW`, then use `openat`, `renameat`, and unlink operations relative to the verified parent descriptor. Linux `openat2` with appropriate resolution flags can provide a stronger single-call boundary where available.
- On Windows, extend the existing `NtCreateFile`/`RootDirectory`/`OBJ_DONT_REPARSE` approach to the complete component chain.
- Verify file identity and metadata on the opened handle and perform the mutation through that same handle or verified parent.
- Apply the same model to input operands, side reads/writes, scratch persistence, and rollback renames.

Add deterministic tests with an interposition hook between validation and open/rename. Existing symlink tests cover static links and post-preview substitution, but not concurrent parent replacement.

### 2. Medium: unbounded stdin buffering permits memory exhaustion and prevents streaming pipelines

**Locations**

- `src/main.rs:165-187` calls `stdin.read_to_end` unconditionally.
- `src/file_processor/in_memory.rs:742-749` reads the input again into a `String` or byte-backed `Vec`.
- `src/file_processor/in_memory.rs:894-920` builds owned line vectors and complete output emissions.
- `src/file_processor/in_memory.rs:393-415` materializes another complete output buffer.

Memory therefore scales with the entire stdin stream, even for scripts supported by `StreamProcessor`. An endless producer never reaches EOF, so SedX emits no transformed stream and continues growing until the operating system or allocator terminates it.

A release-mode measurement used ASCII input and the non-matching default-mode substitution `s/needle/replacement/`, with stdout redirected to `/dev/null`:

| Input | Route | Elapsed | Peak RSS |
| --- | --- | ---: | ---: |
| 8 MiB | stdin | 0.042 s | 48.2 MiB |
| 8 MiB | streaming file, dry run | 0.044 s | 13.7 MiB |
| 32 MiB | stdin | 0.158 s | 176.9 MiB |
| 32 MiB | streaming file, dry run | 0.167 s | 13.7 MiB |

The 32 MiB stdin case used roughly 5.5 times the input size. This is an availability issue for services, editors, or automation that pipe untrusted or long-lived input through SedX.

**Recommended fix**

Use `StreamProcessor::process_reader_to_writer` for streamable stdin scripts, writing through a locked buffered stdout. Preserve explicit-print ordering, `-n`, `q`/`Q`, side-file behavior, previous-regex history, and dry-run semantics. Scripts requiring the in-memory processor need an explicit resource policy, such as disk spooling or a documented limit with an actionable error.

Add large-stdin RSS tests and a bounded endless-pipe test that checks incremental output and termination without waiting for input EOF.

### 3. Low: ambiguous backup prefixes can delete the wrong snapshot with `--force`

**Locations:** `src/main.rs:983-990` and `src/main.rs:999-1015`.

Both `backup show` and `backup remove` use:

```rust
.find(|b| b.id.starts_with(id))
```

This silently chooses the first chronological match. In a safe temporary-store reproduction, two generated IDs shared the four-character prefix `2026`. `backup remove --force 2026` exited 0 and deleted the older backup. Confirmation normally exposes the selected full ID, but `--force` removes that safeguard.

**Recommended fix**

Resolve an exact ID first. For an abbreviated ID, collect all matches and proceed only when exactly one matches; otherwise return an ambiguity error listing the candidates. Use the same resolver for show, restore, remove, and rollback for consistent CLI behavior. Add a regression with two matching IDs and assert that forced removal leaves both snapshots untouched.

### 4. Low: backup metadata has no size or structural resource limits

**Location:** `src/backup_manager.rs:1343-1348`.

`read_archive_metadata` uses an unbounded `read_to_string` before JSON deserialization. A very large or corrupt `operation.json` can consume memory proportional to its size during history, status, pruning, or restore. The `files` array and restore-journal structures likewise have no explicit entry limits.

The backup store is expected to remain under the user's control, which limits exposure. Bounded parsing would still turn corruption or an imported untrusted archive into a normal diagnostic instead of memory exhaustion.

**Recommended fix**

Set a documented metadata byte ceiling, check the opened file's length, and read through `take(limit + 1)` so oversized input is rejected. Bound the number of file entries consistently with the batch-metadata policy. Apply equivalent small limits to configuration and restore-journal records.

## Verification and observations

- `cargo audit` completed successfully against 148 locked dependencies and reported no known RustSec advisories.
- `cargo clippy --all-targets --all-features --locked -- -D warnings` passed.
- `cargo clippy --all-targets --all-features --locked -- -D clippy::perf` passed.
- `cargo test --all-targets --locked --no-fail-fast --quiet`: 860 tests passed, one failed, and two were ignored. The failure is `read_only_quit_output_stays_ordered_with_a_low_descriptor_limit` in `tests/gnu_sed_diff.rs:1742`; the child reports that 90 descriptors are required under a 32-descriptor limit. An equivalent standalone debug CLI invocation with 40 files and `RLIMIT_NOFILE=32` exited successfully, so the harness-specific descriptor accounting needs investigation.
- The native regex shim was inspected for pointer lifetimes, NUL termination, bounded `regexec` access, locale restoration, and `regfree` ownership. No additional memory-safety finding was confirmed.
- Backup payload checksums bind data to operation, entry, and destination; archive membership checks and rollback conflict detection provide useful integrity coverage.

### Documentation cleanup

`src/config.rs:43-45` describes `max_disk_usage_percent` as an active maximum, while `docs/SPECIFICATION.md:226` correctly identifies it as a legacy field and states that staging uses actual available bytes. Align the Rust field comment and generated/user-facing configuration text with the specification.
