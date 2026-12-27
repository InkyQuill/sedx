# Resource limits for file batches

SedX processes each distinct canonical input path in operand order. It retains
the report in a temporary file and stores the original and rewritten bytes of
each changed input until apply. Each completed rewrite keeps its paths, file
identities and BLAKE3 digests in memory. Preview can display the report and ask
for confirmation once without holding an open descriptor per input.

## How the limits are calculated

- **Descriptors.** Linux checks the soft `RLIMIT_NOFILE` against the current
  count from `/proc/self/fd` (excluding the enumeration handle), plus one slot
  per distinct persistent `R` source and `w` or `W` destination, plus
  12 slots for SedX. A staged script output keeps its writer open through
  publication and uses the same slot. The allowance covers report files, active
  processor and verification handles, archive locking, compression,
  directory traversal and up to two retained scratch directory handles.
  The operating system enforces open-file limits on other platforms and when
  `/proc` is unavailable. At most one prepared source is open for compression
  at any time. The same descriptor allowance applies regardless of batch size.
- **Memory.** The coordinator charges 2 KiB plus 16 times the byte length of
  each distinct canonical path to a 64 MiB allowance for batch metadata. This
  estimate covers path and bookkeeping copies, including archive metadata.
  File payloads and rendered reports accumulate on disk. While processing a
  file, the selected processor and formatter still need their single-file
  working memory. `[processing].max_memory_mb` supplies the input-size
  threshold for automatic processor selection and the byte limit for buffered
  stdin input.
- **Temporary disk.** The first scratch allocation on a filesystem sets the
  batch allowance for that filesystem to half its then-available space. Each
  private rewrite directory is charged one allocation block. Each scratch
  file is charged one allocation block for overhead plus its logical extent
  rounded up to allocation blocks. A write reserves the additional blocks
  before extending the file. Truncation and removal release the corresponding
  charges. The volume key is the device on Unix and the volume serial number
  on Windows. The ordered report uses the system temporary directory
  (`TMPDIR` on Unix). Prepared rewrites share a private directory on each of
  the first two filesystems used for rewrites. Further filesystems reuse the
  first scratch directory. These directories retain verified parent handles
  for cleanup. If a replacement was prepared outside its destination
  parent, SedX copies it to a private directory there before renaming it into
  place. Both processors copy the input permissions and supported ownership
  and ACL metadata before publication.
  Other transient streaming spools use the input filesystem.
- **Backup and apply.** The staged compressed payloads and manifest share the
  configured backup byte limit. Each is also limited by the free space on the
  backup filesystem immediately before writing it. This measurement sees any
  scratch files already occupying that filesystem. Before editing, each
  destination volume must have enough space for the rounded sizes of cross-filesystem
  replacements, plus the largest transient local replacement stage and its
  directory overhead. Replacements already staged in place need no new copy.
  The backup path repeats that check with the archive already staged. SedX leaves other processes free to use the disk.
  The filesystem can still report a quota, inode or space failure after a
  check.

## Concurrent preparation

When `--jobs` is eligible, all workers share the same scratch budget and
the coordinator still retains an ordered report. Linux reserves 12
additional descriptor slots for each additional worker. CPU availability
also caps the worker count. SedX admits a window of files whose estimated
working set fits within `processing.max_memory_mb`. The estimate includes a
2 MiB allowance per file and scales with the maximum expansion of its literal
replacements, buffers for explicit prints and previews awaiting collection.
It also charges 1 KiB per source line for the processors' records, edits and
report entries, with an additional allowance for each substitution that prints.
For files whose size alone gives a useful line bound, SedX uses that bound.
Otherwise it counts line breaks until EOF or until the file must run alone.
Replacements that can copy captures or contain escapes use one worker.
A file whose estimate exceeds the window budget is prepared on its own.
The window budget controls concurrency. A single file's actual memory use
still depends on the processor and line lengths. The scratch and metadata
limits apply across the whole batch.

When an operand fails validation, SedX prepares the preceding inputs to
report the first failure in operand order. For file operands with `--jobs`,
the processor checks script output destinations during preparation and
buffers their content in the system temporary directory under the same disk
budget. It discards these files on failure or cancellation. SedX checks the
destinations again after confirmation and publishes their content after
applying input edits. Backups and rollback cover the input rewrites.

## Verification and cleanup

Reopening a prepared file checks its regular-file type, identity and content.
Before editing, SedX rechecks the input identity and compares its bytes with
the saved snapshot. With backups enabled it compresses the verified
originals in order, checks the entire selection again and then publishes the
complete archive. Apply checks each destination again. Both processors
synchronize the prepared file and replace the destination directory entry.
When apply stops after a failure, the diagnostic gives the
applied prefix, the failed path, the remaining operands and the backup ID if one
exists. Temporary files are released on normal completion, decline and error.
An abrupt process termination or externally revoked directory permissions can
leave temporary directory entries behind.
Streaming edit logs and report spools are released when their last handle
closes. See [cleanup after interruption](USER_GUIDE.md#temporary-files-after-an-interrupted-edit)
for named working files that remain.

## Linux checks

```sh
cargo build --release --locked --bin sedx
python3 scripts/check-parallel-prepare.py
bwrap --unshare-user --uid 0 --gid 0 --tmpfs / \
  --ro-bind /usr /usr --ro-bind /lib /lib --ro-bind-try /lib64 /lib64 \
  --ro-bind "$PWD" /work --ro-bind "$PWD/target/release/sedx" /build/sedx \
  --size 1048576 --tmpfs /tmp --dev /dev --proc /proc --chdir /work \
  env TMPDIR=/tmp python3 scripts/check-parallel-prepare.py --target /build --low-space-only
```

The check uses GNU sed 4.10 under `LC_ALL=C` and an isolated `SEDX_HOME`.
It uses `cc` to inject a concurrent write or an I/O error during rewrite
synchronization.
Its main fixture uses `s/old_name/new_name/g`. The `s` command substitutes
`new_name` for `old_name` on every line, with `/` as the separator and
`g` replacing both occurrences in an input like `old_name old_name\n`.
GNU sed and both SedX processors produce `new_name new_name\n`.

The Linux resource measurements compare release binaries on a Btrfs scratch
filesystem. The base is `1b0bd399859027158c56d14e2f3c2312b6daac5e`.
Each run prepared an interactive JSON report for that substitution,
confirmed it and applied with the default compressed backup. The tiny
files contain the example line above. In the mixed run, eight of the 80
inputs contain 18,000 copies of `old_name keep\n`, where only the first
word of each line changes. Peaks are samples from `/proc` and allocated
scratch and backup blocks. The latter includes the temporary report and
staged backup files and excludes the input files.

| Inputs | Processor | Sampled peak FD, base → batch | Peak RSS (KiB), base → batch | Sampled temporary + backup (MiB), base → batch |
| --- | --- | ---: | ---: | ---: |
| 1,000 tiny | Streaming | 3,004 → 9 | 8,824 → 9,020 | 12.10 → 12.36 |
| 1,000 tiny | In memory | 3,005 → 7 | 8,532 → 9,584 | 12.10 → 12.36 |
| 80 mixed | Streaming | 245 → 9 | 25,756 → 9,244 | 6.11 → 18.87 |
| 80 mixed | In memory | 245 → 7 | 47,968 → 17,912 | 4.79 → 18.87 |

At the confirmation prompt for 1,000 inputs, each base run had 2,003 open
descriptors and each updated run had four.

With a 64-descriptor limit, the base hit `EMFILE` before the prompt on 40
changed files in both processors. The updated command completed in both
processors, with sampled peaks of 8 and 7 descriptors and 0.50 MiB of
temporary and backup blocks in each run. The acceptance script also checks
preview, application, duplicate paths, unchanged inputs and byte-for-byte
rollback under that limit on 40 and 1,000 inputs across 40 parent directories.
It also compares group inheritance with GNU sed using two setgid directories
with distinct groups, in both operand orders, with and without a backup.

## Configuration and recovery records

The configuration limit is 1 MiB. A snapshot manifest and a ready-to-apply
restore journal each allow 64 MiB and 32,768 entries. The initial restore
journal allows 64 KiB. These limits are inclusive and apply to encoded bytes,
including whitespace and escaping. Configuration values use the TOML schema
within the byte limit. The limits apply to each record independently of
payload sizes, store retention, and the total size of the history.

SedX validates new snapshot metadata and bounds the future restore journal
before publishing the snapshot or applying the edit. Before replacing any
file on restore, it writes a journal within the same limits used for recovery.
A batch with unusually large metadata may need to be split even when its
payloads fit the backup policy.
