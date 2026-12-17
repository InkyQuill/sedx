# SedX optimization review

## Scope and priorities

Reviewed the release-mode execution paths for stdin, in-memory and streaming processing, substitutions, diff generation, scratch files, backups, and multi-file preparation. Clippy's performance lints pass, so the opportunities below are architectural and allocation/I/O-oriented rather than existing lint violations.

| Priority | Area | Expected benefit | Main locations |
| --- | --- | --- | --- |
| 1 | Stream stdin and remove full-stream copies | Much lower memory; incremental output | `src/main.rs:165`, `src/file_processor/in_memory.rs:894` |
| 2 | Precompile replacement programs and avoid no-match copies | Lower CPU and allocation rate on every line | `src/file_processor/common.rs:1022`, `src/file_processor/common/sed_regex.rs:284` |
| 3 | Remove per-line streaming clones and small origin vectors | Lower allocation traffic and peak line memory | `src/file_processor/streaming.rs:788`, `src/file_processor/common.rs:399` |
| 4 | Spool text diffs and explicit prints instead of retaining them | Bounded memory for change-heavy/print-heavy runs | `src/file_processor/in_memory.rs:792`, `src/file_processor/streaming.rs:759` |
| 5 | Reuse verified scratch data and combine integrity passes | Fewer full-file reads and hashes | `src/batch_resources.rs:310`, `src/batch_resources.rs:384`, `src/file_processor/streaming.rs:93` |
| 6 | Share immutable parsed commands across processors/files | Less setup cost for large scripts and many files | `src/main.rs:684`, `src/file_processor/in_memory.rs:932`, `src/file_processor/streaming.rs:761` |
| 7 | Reduce per-cycle JSON spooling | Lower CPU and temporary-disk traffic | `src/file_processor/streaming.rs:282`, `src/file_processor/streaming.rs:535` |
| 8 | Format diffs through borrowed iterators and a single summary pass | Fewer clones and temporary collections | `src/diff_formatter.rs:193`, `src/diff_formatter.rs:317` |
| 9 | Reduce repeated store inventory and budget-lock overhead | Better retention-heavy and parallel performance | `src/backup_manager.rs:1435`, `src/batch_resources.rs:221` |

These are ranked opportunities, not claimed speedups. Use the existing release benchmark matrix in `scripts/bench-parallel-prepare.py`, with none/rare/dense matches and preview/apply/backup modes, to accept or reject each change. The project's Rust guidance also emphasizes borrowing over cloning and measuring before optimization (`.agents/skills/rust-best-practices/references/chapter_01.md` and `.agents/skills/rust-best-practices/references/chapter_03.md`).

## 1. Stream stdin and remove full-stream copies

`src/main.rs:177-186` reads stdin to EOF, after which `FileProcessor::apply_stdin_bytes` creates decoded input, owned lines, complete emissions, and a final output `Vec`. This is the largest confirmed memory opportunity.

A release-mode non-matching substitution measured:

| Input | Route | Peak RSS |
| --- | --- | ---: |
| 8 MiB | stdin | 48.2 MiB |
| 8 MiB | streaming file, dry run | 13.7 MiB |
| 32 MiB | stdin | 176.9 MiB |
| 32 MiB | streaming file, dry run | 13.7 MiB |

Reuse the streaming processor for compatible scripts and write directly to buffered stdout. This should provide incremental pipeline behavior as well as lower RSS. Keep a separate resource strategy for commands that require whole-input processing.

**Verification:** compare exact stdout bytes and exit statuses for all streamable commands, including `n`/`N`, explicit prints, `q`/`Q`, no-final-LF input, side files, and BRE/ERE previous-regex reuse. Track output parity and RSS over 8/32/128 MiB inputs.

## 2. Precompile replacement programs and avoid no-match copies

### Modern/default mode

`src/file_processor/common.rs:1044` calls `prepare_replacement(replacement)` for every substitution visit, including lines with no match. Escape decoding and reference delimiter processing allocate a fresh `String` before `captures_iter` checks for a match. At `src/file_processor/common.rs:1055`, a non-match then allocates another copy of the complete line.

Create a prepared replacement once per parsed substitution command. Its cached form can contain literal spans and capture references, analogous to the existing BRE/ERE `Replacement` cache. Check for the first match before preparing any per-line output.

### BRE/ERE mode

`src/file_processor/common/sed_regex.rs:172-179` allocates an owned `Key` on every lookup. `History::select` clones the selected key, and `substitute` allocates `bytes(line)`, output, and edit vectors. The no-match return at `src/file_processor/common/sed_regex.rs:363` also clones the original line.

Use command-stable keys or `Arc<str>` and borrowed cache lookups. Return `Option<String>` or `Cow<'_, str>` from substitution APIs so callers retain their existing line when nothing matched. Pre-reserve the byte buffer's extra NUL capacity required by the native backend to avoid a first-search reallocation.

**Verification:** benchmark none, rare, and dense matches with literal and capture replacements in all dialects. Keep byte-for-byte processor-parity tests for zero-width matches, numeric escapes, capture expansion, and origin reporting.

## 3. Remove per-line streaming clones and compact origin tracking

At `src/file_processor/streaming.rs:797-798`, every input line is copied into `processed_line` and immediately cloned again into `current_original_line`. This doubles line-payload copying before command selection establishes whether an edit or report needs both versions.

`Origins::sources` at `src/file_processor/common.rs:399-413` also allocates a `Vec<Option<usize>>` for each tracked emission, even though the common case is one physical source line.

Possible design:

- Retain the original record and use borrowed slices until a selected command mutates the pattern space.
- Materialize an owned before-image only for commands/reports that require it.
- Represent origins as a compact single-source variant plus a multi-source variant, or store source spans directly in pattern-edit records.
- Compute source lists only when change tracking or explicit-print selection needs them.

**Verification:** allocation profiling on unchanged input is essential; the unchanged-line path should approach zero payload clones apart from reading and writing.

## 4. Spool text diffs and explicit prints instead of retaining them

JSON changes already have a disk-backed `JsonChanges` path, but several other channels remain memory-bound:

- `src/file_processor/in_memory.rs:792-829` clones `printed_lines`, clones non-unchanged records into `changes`, and retains `all_lines`.
- `src/main.rs:735-756` collects streaming text changes in `Vec<LineChange>`.
- `src/file_processor/streaming.rs:759-760` retains all changes and explicit prints until the file is complete.
- `src/diff_formatter.rs:203-210` and `src/diff_formatter.rs:317-410` clone report rows again for display.

Use a common disk-backed event/report abstraction for JSON, text changes, and explicit prints. The ordered report is already a `ScratchFile`; processors can append report events as they are produced while maintaining the existing transaction and ordering rules. For in-memory diffs, avoid storing both a filtered clone and the full row collection when one borrowed representation suffices.

**Verification:** test files where every line changes and scripts that explicitly print every line. Streaming report memory should depend on line length and context rather than total change count, and JSON/text ordering must remain identical.

## 5. Reuse verified scratch data and combine integrity passes

`ScratchFile::seal` hashes the complete file at `src/batch_resources.rs:310-319`. Every `ClosedScratch::open` then rereads and hashes it at `src/batch_resources.rs:384-398`.

`PreparedRewrite::verify` and `apply` reopen both snapshots and compare the target at `src/file_processor/streaming.rs:77-128`. Backup creation adds further full passes: `zstd_copy` compresses and hashes the original, rereads the compressed payload to hash it, then decompresses it for validation (`src/backup_manager.rs:121-153`). Main also verifies the batch before backup commit and apply.

These checks are valuable; the optimization is to combine their data flow:

- Retain a verified open handle or an operation-scoped verified generation instead of reopening and hashing unchanged private scratch files repeatedly.
- Hash compressed bytes while writing them with a tee/hash writer, then retain the independent decode check where its extra assurance is required.
- Combine target comparison with the consumer pass when the same bytes must be read anyway.
- Keep all identity and content checks across trust boundaries and external confirmation delays.

**Verification:** count bytes read and hash invocations for preview, no-backup apply, backed-up apply, and rollback. Preserve corruption, replacement, and interrupted-restore tests before measuring elapsed time and disk throughput.

## 6. Share immutable parsed commands

The CLI deep-clones the complete command tree with `commands.to_vec()` when constructing processors (`src/main.rs:684-717` and `src/main.rs:773-774`). Each processor then clones it again for execution at `src/file_processor/in_memory.rs:932` or `src/file_processor/streaming.rs:761`.

Store parsed commands in `Arc<[Command]>` or another immutable shared tree. Processor state, range state, and previous-regex history should remain independent; only the immutable script needs sharing. This is especially useful for thousands of small files and for large generated scripts.

**Verification:** use the existing `small` and `tree` benchmark datasets and a large-script fixture. Confirm that parallel workers do not share mutable range or regex-history state accidentally.

## 7. Reduce per-cycle JSON spooling in streaming mode

Streaming previews serialize `PatternEdit` records with `serde_json::to_writer` at `src/file_processor/streaming.rs:282-305`, `src/file_processor/streaming.rs:1128-1136`, and `src/file_processor/streaming.rs:1218-1226`. Change records are also serialized individually at `src/file_processor/streaming.rs:720-727` and deserialized during comparison at `src/file_processor/streaming.rs:580-595`.

For change-heavy input, JSON encoding and decoding can dominate otherwise simple transformations. Consider:

- A direct comparison callback for paths that do not need persisted edit records.
- A compact internal record representation with explicit lengths and validation for spooled edits.
- Avoiding edit-spool creation entirely for processor/report modes that can establish changes during the first pass.

Preserve exact origin and selection information; this is a semantic-sensitive optimization.

**Verification:** benchmark simple substitution, multiline patterns, quiet explicit prints, and raw appends. Compare temporary bytes written and CPU time in addition to elapsed time.

## 8. Format diffs through borrowed iterators and one-pass summaries

`DiffFormatter::filter_lines_with_context` builds `changed_indices`, nested group vectors, and a cloned result vector. `format_changes_streaming` clones every displayed line. `format_file_changes` then traverses `diff.changes` three more times to count modified, added, and deleted rows (`src/diff_formatter.rs:262-278`).

Return borrowed row ranges/iterators and write formatted lines directly to the destination `Write` implementation. Compute `ChangeSummary` in one fold, reusing the existing summary type used by JSON output. Groups only need their first and last indices, so nested `Vec<usize>` allocations can be replaced by ranges.

This is a comparatively localized, low-risk optimization for diff-heavy output.

## 9. Reuse store inventory and batch scratch reservations

`publish_snapshot` calls `inventory` before publication, and a successful backed-up edit calls `cleanup_old_backups`, which builds the inventory again. `archive_size` recursively stats every archive member each time (`src/backup_manager.rs:259-270` and `src/backup_manager.rs:1435-1474`). Reuse the already collected inventory for the subsequent retention pass, updating it with the newly published snapshot.

For parallel preparation, every scratch write grows/releases its reservation while holding the shared volume mutex (`src/batch_resources.rs:221-239` and `src/batch_resources.rs:339-364`). Reserve larger per-file chunks and return unused capacity on seal/drop to reduce lock traffic while retaining the global disk ceiling.

**Verification:** use many retained snapshots for the inventory benchmark and `--jobs 2/4/8` for scratch contention. Check that temporary-space reservations still reject the same boundary cases and release all capacity after errors.
