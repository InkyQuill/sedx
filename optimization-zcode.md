# Optimization review: SedX (ZCode)

Companion to `review-zcode.md`. Same commit (`d46025e`), same binary
(`target/release/sedx`), GNU sed 4.10 as the reference.

## Method and caveats

Each item was found by reading the code and, where a number is quoted, measured
with a Python wrapper that reports wall time and the peak RSS of the child
processes. The work directory was under `/tmp` (tmpfs), the page cache was
warm, and one machine was used. Compare the columns, not the absolute values.
Scripts were run in temporary directories with a separate `SEDX_HOME`.

Scripts:

- **M**: `s/a/b/g`. `s` substitutes, `/a/` is the text to find, `/b/` the
  replacement, `g` replaces every occurrence on a line.
- **N**: `s/x/y/`. Nothing matches, so the file is unchanged. Used to measure
  the cost of reading alone.
- **A**: `s/alpha/beta/g` on 1.2M lines where 1 in 100 contains `alpha`.
- **C**: `1,$c\X`. Address `1,$` means line 1 through the last line. `c\X`
  replaces each selected line with the text `X`.

The rule from `AGENTS.md` applies to every suggestion: processor selection must
preserve script results. After each change run `tests/processor_parity.rs` and
`tests/gnu_sed_diff.rs`, and compare file bytes, not only stdout.

## Priorities

| # | Priority | Area | Problem | Evidence |
|---|---|---|---|---|
| 1 | High | stdin | Whole input is held in memory several times over; no output before EOF | 300 MB in: 4.0 GB RSS, 18.6 s (GNU sed 11.9 MB, 11.0 s) |
| 2 | High | In-memory processor | About 390 bytes per line for an unchanged file, 520 per changed line | 5 MB file, no change: 977 MB; 20 MB all changed: aborts under 4 GB |
| 3 | High | Streaming preview | Every changed line is held in RAM and spooled as JSON | 10M changed lines: 1.96 GB, 6.35 s; 2 MB input wrote 83 MB of scratch |
| 4 | Medium | Prepared rewrite | About 21 times the file size is read for one edit | Code reading |
| 5 | Medium | Prepared rewrite | Two full copies of the input are written next to it, plus the backup | Code reading |
| 6 | Medium | BRE/ERE mode | Each line is converted twice per command; a mutex per lookup | stdin, script A: GNU sed 0.10 s, `sedx -B` 1.28 s, `sedx -E` 1.24 s |
| 7 | Medium | Default mode | Regex cache locks a mutex and hashes the pattern string for every line | Code reading |
| 8 | Medium | Setup | Commands are cloned twice per file and all regexes recompiled per file | Code reading |
| 9 | Low | Scratch files | One `lseek` and two mutex round trips per write | Code reading |
| 10 | Low | Formatting | A new `String` per line in several helpers | Code reading |
| 11 | Low | Backup | Three passes over the data and several fsyncs per edit | 5000 small files: 0.18 ms/file (GNU `sed -i` 0.01) |
| 12 | Low | `--jobs` | Files are read once more only to count lines | Code reading |
| 13 | Low | Diff | Fallback diff has no time limit; `concat` per gap | Code reading |
| 14 | Low | Build | No `[profile.release]` | `Cargo.toml:64-66` |

Baseline for comparison: on a 20 MB file of 10M lines that is not changed by
the script (N), GNU sed takes 0.25 s and sedx in streaming mode 2.41 s with
12 MB RSS. Streaming mode keeps memory flat when nothing changes; the cost
appears per changed line.

## High

### 1. Stream stdin instead of buffering it

**Where**: `src/main.rs:177-186` reads all of stdin with `read_to_end`.
`src/file_processor/in_memory.rs:742-749` converts it to a `String` (a second
full copy), `:907-911` makes one owned `String` per line, `:49-57` and `:192`
clone lines again, `:799` and `:751-757` build the output twice (bytes, then
`String`, then bytes again).

**Evidence**: script M, 300 MB in 28.6M lines: sedx 18.6 s and 4.0 GB; GNU sed
11.0 s and 11.9 MB. `--streaming` changes nothing for stdin (18.3 s, 4.0 GB),
which matches the note in `AGENTS.md`. `yes | sedx 's/y/n/' | head -c 20`
prints nothing until stdin ends.

**Suggestion**: when `can_use_streaming` is true, connect stdin to
`StreamProcessor::process_reader_to_writer` and write to a `BufWriter` on
stdout. For the other scripts, read once into a `Vec<u8>` and keep a table of
line offsets; pass ranges around instead of owned strings. The preview and
backup logic is not involved on the stdin path, so this is self-contained.

### 2. Stop allocating per line in the in-memory processor

**Where**: `src/file_processor/in_memory.rs:49-57` (`current_line` clones),
`:797-798` (`to_owned` plus `clone`), `:1050`, `:182-193` (`emit_pattern`
copies), `:399-415` (`render_records`), `:300-319` (`diff_around_pattern_edits`
splits both texts and calls `concat` for every gap), `:821-829` (changes kept
twice, in `changes` and `all_lines`).

**Evidence**: 2.5M lines (5 MB), script N: 977 MB, 0.95 s (GNU sed 11 MB,
0.07 s). Same file, all lines changed: 1.30 GB. 10M lines (20 MB) changed:
aborted with "memory allocation failed" under a 4 GB limit.

**Suggestion**: keep the content in one buffer and represent lines as ranges.
Replace `state.pattern_space = line` and the clones with moves or borrows.
Build the diff from the recorded `PatternEdit` list without re-splitting both
texts. Drop one of `changes` and `all_lines`. Scripts with branching or file
I/O always take this path, so the gain applies to every such script.

### 3. Emit the streaming preview without keeping it

**Where**: `src/file_processor/streaming.rs:546-549` opens a scratch file for
change records, `:720-730` writes each changed line as a JSON `LineChange`,
`:586-595` reads all records back, `src/main.rs:735-756` keeps them in
`text_changes` and then in `diff.changes`.

**Evidence**: 20 MB file of 10M lines, `--dry-run` with `s/a/b/` (which
replaces the first `a` on each line): 1.96 GB and 6.35 s (GNU sed 0.56 s).
`--context 0` gives the same numbers. A 2 MB file
with 1M changed lines produced 83 MB of temporary files next to the input,
about 80 bytes of JSON per two-byte line. Script C behaves the same way.

**Suggestion**: format each change into the report spool as it is found. The
text report needs only `context` lines before and after a change, and JSON
objects can be written one at a time. If the spool between the two passes
stays, use a compact record (varint line number, kind, length, bytes) instead
of JSON. This also removes the write amplification: a 300 MB file with every
line changed would otherwise write about 12 GB of JSON next to it, limited
only by the free-space check.

## Medium

### 4. Verify prepared data once, not on every open

**Where**: `src/batch_resources.rs:380-399` (`open_verified` hashes the whole
file on every open), `src/file_processor/streaming.rs:77-97` and `:112-129`,
`src/main.rs:550-570`, `src/backup_manager.rs:789-798`.

**What**: by my count, one edit reads the original snapshot about eleven times,
the rewritten copy five times and the target four times, so roughly twenty
times the file size is read. The snapshot is hashed five times and compared
with the target three times. Two of those rounds exist because
`verify_batch_target` is called from `main.rs` and again inside the backup
commit.

**Suggestion**: keep the verified file descriptors open in `PreparedRewrite`,
or remember the hash with device, inode, size and change time and verify with
`fstat`. Hash while the data is first written instead of in a later pass. Do
the check once per commit.

### 5. Drop the separate snapshot copy

**Where**: `src/file_processor/streaming.rs:494-521`, `src/batch_resources.rs:15-54`.

**What**: every prepared edit writes a full copy of the input (`original`) and
the rewritten output into `.sedx-rewrite-*` beside the file, and a compressed
copy into the store. A 10 GB edit needs 20 GB free next to the file.

**Suggestion**: hash the input while producing the rewritten copy, then compare
that hash with the target at apply time and with the backup. The backup can be
read from the target under the store lock, which `verify_sources` already
hashes. If the snapshot is kept for consistency, at least do not copy it a
second time from memory in `PreparedRewrite::from_snapshot`
(`src/main.rs:783-790`).

### 6. Keep BRE/ERE lines as bytes

**Where**: `src/file_processor/common/sed_regex.rs:17-22` (`store` and `bytes`),
`:277` and `:312` (a new buffer per line per command), `:267-268` and `:293-295`
(two mutexes per command per line), `src/file_processor/common/locale_regex.rs:128`
and `:143` (`push(0)` and `pop()` around every search), `src/file_processor/streaming.rs:183-190`.

**Evidence**: stdin, script A on 121 MB: GNU sed 0.10 s, `sedx -B` 1.28 s,
`sedx -E` 1.24 s, default mode 0.46 s.

**Suggestion**: add a fast path for ASCII lines, where the stored form equals
the raw bytes, so no conversion is needed. Keep a NUL sentinel slot at the end
of the search buffer instead of pushing and popping. Replace the mutexes with
`&mut` in the single-threaded path.

### 7. Resolve regexes once per command

**Where**: `src/file_processor/common.rs:850-869` (`RegexCache`), `:917-929`
(called for every line).

**What**: each `is_match` or `captures_iter` call locks a mutex, hashes the
whole pattern string to find the cache entry, and clones the `Regex` handle.
A long alternation is re-hashed for every line.

**Suggestion**: after parsing, build a table next to `flatten_commands` that
maps each command to its compiled `Regex` (or libc regex) and consult that.

### 8. Build the processor once

**Where**: `src/main.rs:434`, `:686`, `:700`, `:717` and `:774`
(`commands.to_vec()` per file), `src/file_processor/streaming.rs:761` and
`src/file_processor/in_memory.rs:932` (a second clone per file),
`store_literals` and `flatten_commands` rerun per file, `SubstitutionEngine`
rebuilt per file so item 7's cache starts empty.

**Suggestion**: put the commands in an `Arc<[Command]>`, run `store_literals`
once, and give the processor a `reset()` for per-file state.

## Low

### 9. Scratch file bookkeeping

`src/batch_resources.rs:339-364`: `ScratchFile::write` calls
`stream_position()` (a `lseek`) and takes the budget lock twice for every
write. Track the position in the struct and reserve one block ahead.

### 10. String allocations in helpers

- `src/file_processor/common.rs:629-635`: `output_line_text` allocates through
  `from_utf8_lossy(...).into_owned()` even for valid UTF-8.
- `src/file_processor/common.rs:258-297`: `list_pattern` builds its result one
  character at a time; write into a `String` buffer.
- `src/file_processor/streaming.rs:183-198`: `read_source_line` allocates a
  `Vec` and then a `String` per line in byte mode.

### 11. Backup cost per edit

`src/backup_manager.rs:121-154`: the payload is compressed, re-read to hash
it, and decompressed once more to verify it, then fsynced. 5000 files of 60
bytes: sedx 0.18 ms per file, GNU `sed -i` 0.01 ms; with `--no-backup` 0.10 ms,
so the backup is about 45% of the per-file cost. `--jobs 8` did not help
(0.86 s against 0.94 s). Hash while compressing through the existing
`LimitedOutput` wrapper and make the verification decompression optional.

### 12. Line counting

`src/parallel_prepare.rs:100-123` reads each file to count lines for the
memory estimate before the real pass. An estimate from the file size and a
sample is enough to decide whether a file runs alone.

### 13. Diff fallback

`src/file_processor/common.rs:641-695` uses `similar::TextDiff::from_lines`,
which has no deadline, and `src/file_processor/in_memory.rs:314` and `:319`
call `concat` for every gap between edits. Set a deadline and a line budget
on the fallback; rely on `PatternEdit` elsewhere.

### 14. Build profile

`Cargo.toml` defines only `[profile.dist]` with thin LTO. A `[profile.release]`
with `codegen-units = 1` and `lto = "fat"` is worth measuring with the
benchmarks above. `overflow-checks = true` is recommended in
`review-zcode.md` for safety. Do not set `panic = "abort"` without thought:
temporary files are removed in `Drop`, which does not run on abort.

## What is already good

- Streaming mode holds 12 MB on a 20 MB file that the script does not change.
- `ScratchBudget` accounts scratch against free space per volume and releases
  it on `Drop`.
- `prepare_in_order` keeps output in operand order and degrades cleanly when a
  thread cannot start.
- `ReplacementGrowth` serializes files whose replacements cannot be estimated.
- The release binary is 9 MB.
