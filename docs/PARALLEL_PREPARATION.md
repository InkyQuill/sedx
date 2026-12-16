# Parallel preparation of independent input files

Parallel preparation is worth pursuing as an opt-in follow-up. On the priority
workload of 100 source files of 1 MiB, four workers cut median time with a
backup by 55% compared with the current streaming CLI. That clears the agreed
20% threshold. For 1,000 files of 4 KiB, the best tested result with a backup
cut only 16%. Keep the default sequential. Before shipping an explicit
`--jobs`, confirm the gain on the default in-memory path and bound descriptor,
memory and scratch-space use across the whole operation.

## Reproduce

From the repository root on Linux, using Python 3.11+ and GNU sed 4.10:

```sh
cargo build --release --locked --bin sedx --example parallel_prepare
python3 scripts/check-parallel-prepare.py
python3 scripts/bench-parallel-prepare.py --sets medium small mixed single --scratch target > target/dense.jsonl
python3 scripts/bench-parallel-prepare.py --sets medium --density none rare --profile literal regex --modes preview apply --jobs 1 4 --scratch target > target/density.jsonl
python3 scripts/bench-parallel-prepare.py --sets large --density rare --jobs 1 4 --scratch target > target/large.jsonl
python3 scripts/bench-parallel-prepare.py --sets medium small mixed --in-memory-baseline --scratch target > target/in-memory.jsonl
```

Measured base was `ba9454b2a9cbce27c31aea5dd965dd0930490561` on Linux
7.3.8, Ryzen 9 9950X3D (32 logical CPUs), Btrfs on NVMe, Rust 1.100.1,
with an open-file limit of 1,048,576. The generator writes fresh inputs
before timing each run. These are warm-cache runs with no OS cache flush
or concurrency isolation. Three repeats rotate the starting variant.
The datasets are one 1 MiB file, 1,000 × 4 KiB, 100 × 1 MiB,
eight × 128 MiB, and eight repeats of 4 KiB, 128 KiB, 1 MiB and 8 MiB.
Rows are padded to 512 bytes. Dense data places a match on every second
line, rare data on every 128th. The padding makes gzip inexpensive relative
to many real source trees. The large case uses rare substitutions to keep
reported changes bounded. The benchmark excludes fixture generation, JSON
hashing and cleanup from the timed interval.

The fixed BRE script `s/old_name/new_name/g` uses `s` for substitution,
slashes to separate the pattern, replacement and flags, and `g` to replace
every match on a line. Given `old_name old_name\n`, GNU sed and both SedX
processors produce `new_name new_name\n`. The control also checks the same
script in ERE and verifies the absence of a final LF on `keep\nold_name`
after replacement. Here and below `\n` represents an LF byte in the input or
output, and shell quotes only protect the script from shell interpretation.

The regex profile `s/old_[a-z][a-z]*[0-9][0-9]*/new_name/g` changes the
pattern to `old_` followed by one or more ASCII letters and then one or more
digits in `LC_ALL=C`. The first class requires one character and the repeated
class with `*` permits zero or more additional characters. On a line
containing `old_name12345` it selects the whole token. Actual reports matched
the sequential CLI byte for byte within each measured streaming workload.

The timed CLI uses `-B --streaming --json --context=0` with dry-run,
apply without backup, or apply with gzip backup. The example uses the same
streaming preview, prepared rewrite, backup and JSON APIs. The one-worker
driver runs inline. Worker threads take one file at a time and the main thread
sorts completed results by input position before any write. The example runs
two fixed scripts on fresh regular fixtures, holds all results until the end,
and has no production eligibility or resource scheduler. The benchmark
compares JSON SHA-256 across the CLI and driver using identical operand
paths across trials. The check script compares actual file bytes and rollback.

Each JSONL row contains elapsed and CPU seconds from the child, max RSS in
KiB from Linux `wait4`, input bytes (divide by elapsed time for throughput),
and sampled open descriptors and allocated blocks of open temporary files
in the input directory. The 50 ms samples are lower bounds and can miss the
peak entirely for short runs. They exclude the input files, JSON output and
published backups. OS page cache is outside RSS. The example reports
phase times in milliseconds for preparation, snapshot validation, backup,
application (including a second snapshot check) and JSON serialization.
These phases do not break down physical disk service time.

## Measurements

Dense literal substitutions, median elapsed seconds [min–max]. `apply`
disables backup and `backup` uses normal apply with gzip.

| Dataset | Mode | CLI | 1 worker | 2 workers | 4 workers | 8 workers |
| --- | --- | ---: | ---: | ---: | ---: | ---: |
| single | preview | 0.017 [0.016–0.018] | 0.015 [0.015–0.017] | 0.016 [0.015–0.017] | 0.016 [0.015–0.019] | 0.017 [0.016–0.020] |
| single | apply | 0.017 [0.016–0.019] | 0.020 [0.017–0.020] | 0.016 [0.016–0.017] | 0.016 [0.016–0.017] | 0.017 [0.016–0.017] |
| single | backup | 0.019 [0.018–0.021] | 0.018 [0.017–0.019] | 0.018 [0.018–0.019] | 0.019 [0.018–0.019] | 0.018 [0.018–0.019] |
| small | preview | 0.117 [0.116–0.142] | 0.106 [0.104–0.111] | 0.064 [0.058–0.069] | 0.047 [0.042–0.048] | 0.039 [0.039–0.040] |
| small | apply | 0.190 [0.180–0.207] | 0.198 [0.160–0.216] | 0.183 [0.167–0.216] | 0.152 [0.141–0.183] | 0.148 [0.142–0.158] |
| small | backup | 0.288 [0.284–0.296] | 0.265 [0.260–0.281] | 0.264 [0.262–0.304] | 0.243 [0.214–0.245] | 0.254 [0.249–0.274] |
| medium | preview | 1.419 [1.376–1.428] | 1.454 [1.420–1.791] | 0.870 [0.853–0.877] | 0.527 [0.524–0.553] | 0.387 [0.382–0.409] |
| medium | apply | 1.554 [1.527–1.557] | 1.539 [1.482–1.549] | 0.934 [0.926–0.970] | 0.609 [0.605–0.615] | 0.483 [0.471–0.490] |
| medium | backup | 1.805 [1.664–1.849] | 1.732 [1.667–1.742] | 1.088 [1.079–1.251] | 0.817 [0.813–0.823] | 0.731 [0.686–0.789] |
| mixed | preview | 1.021 [1.009–1.037] | 1.028 [0.995–1.053] | 0.611 [0.588–0.631] | 0.404 [0.394–0.426] | 0.318 [0.309–0.326] |
| mixed | apply | 1.079 [1.065–1.082] | 1.114 [1.100–1.189] | 0.677 [0.657–0.782] | 0.490 [0.465–0.496] | 0.382 [0.366–0.409] |
| mixed | backup | 1.203 [1.199–1.255] | 1.226 [1.169–1.287] | 0.790 [0.765–0.813] | 0.598 [0.566–0.603] | 0.475 [0.467–0.532] |

On medium input with backup, one and four workers spent median 1,246 and
359 ms preparing edits, 20 and 21 ms revalidating snapshots, 153 and 147 ms
on gzip backup, 43 and 47 ms applying, and 230 and 232 ms writing JSON.
The CLI and four-worker driver used about 1.63 and 1.68 CPU-seconds.
Throughput rose from 55 to 122 MiB/s. Peak RSS across repeats was 113 MiB
and 112 MiB, respectively. Sampled descriptor maxima were 205 and 216,
and sampled scratch maxima were 200 and 204 MiB. On small input with backup
both variants used about 21 MiB RSS, with around 2,005 descriptors open
and 8 MiB of sampled scratch. On mixed input with backup four workers
cut wall time from 1.20 to 0.60 s, with 83 MiB RSS versus the CLI's 85 MiB,
80 versus 70 sampled descriptors, and 162 versus 153 MiB sampled scratch.
One input was effectively flat.

With no matches or rare matches on medium input, both literal and class
patterns took 0.81–0.99 s (median range across streaming CLI cases) versus
0.21–0.33 s at four workers, with about 20 MiB peak RSS. The comparison
covers preview and apply. The class pattern represents a more involved BRE
match, without attempting to model pathological regular expressions.

On eight 128 MiB files with rare changes, median seconds [min–max]:

| Mode | Streaming CLI | 1 worker | 4 workers |
| --- | ---: | ---: | ---: |
| Preview | 8.321 [8.296–8.437] | 8.679 [8.558–8.717] | 2.272 [2.251–2.441] |
| Apply | 9.053 [8.839–9.072] | 9.560 [9.301–9.748] | 2.873 [2.749–2.949] |
| Backup | 10.235 [10.205–10.665] | 12.217 [10.421–12.345] | 4.033 [3.997–4.191] |

The largest preview scratch sample rose from 130 to 511 MiB with four
workers. Apply with backup retained about 2 GiB of scratch for the input
snapshots and prepared output in both variants. The highest descriptor
sample grew from 23 to 31 and peak process RSS remained under 23 MiB.
These tests exercised hot input and filesystem writes, without measuring
cold reads or forcing writeback at phase boundaries.

The forced in-memory CLI provides a baseline for source files below the
automatic streaming threshold. Its median seconds [min–max] were:

| Dataset | Preview | Apply | Backup |
| --- | ---: | ---: | ---: |
| Small | 0.085 [0.084–0.100] | 0.165 [0.160–0.168] | 0.283 [0.271–0.286] |
| Medium | 1.352 [1.341–1.381] | 1.432 [1.423–1.491] | 1.677 [1.598–1.768] |
| Mixed | 1.053 [1.015–1.074] | 1.275 [1.178–1.310] | 1.227 [1.160–1.249] |

Medium in-memory apply with backup used up to 233 MiB RSS. The comparison
is a CLI baseline only. The driver exercises streaming internals, so these
numbers do not establish how the in-memory processor would scale under
concurrency.

## Observed behavior and proposed contract

The current CLI validates input operands, deduplicates canonical paths by first
occurrence, prepares edits in order and carries previous regex state between
inputs. It formats text and JSON in operand order. Preview and interactive
display precede editing, a declined prompt exits 0, and a successful apply
backs up changed files before writing them sequentially. JSON interaction
writes the prompt and cancellation notice to stderr. The streaming processor
replaces a regular destination with a prepared file. The in-memory processor
can write into the existing inode. Treat inode aliases as hazardous even where
path strings differ.

For a future implementation:

- Classify the entire script before starting workers. Begin with ordinary
  substitutions with explicit patterns on unique regular files. Leave scripts
  with empty regex reuse, quit or cross-file control, stdin, commands that read
  or write other files, shell commands and unsupported or unproven constructs
  on the sequential route, even when the caller supplied a worker count. Treat address/range, hold space and output rules
  as part of eligibility for any later expansion. Do not retry sequentially
  after executing a side effect. Two different hard-link names must never
  enter independent concurrent work. Keep the existing symlink policy.
- Resolve, validate and deduplicate by first canonical occurrence ahead of
  scheduling. The coordinator emits text, the single JSON document, and
  diagnostics in that order of operands, retaining each file's event sequence.
  Workers write no user-visible messages. Keep explicitly printed snapshots
  and change summaries in their existing channels. Prompt once, after ordered
  preparation, and revalidate all changed inputs before any write. Bind the
  backup to the validated source data and recheck each destination at apply
  time, because other processes can still modify it after the preflight.
- Bound both workers and the entire pending batch. Merely limiting active
  threads does not bound prepared descriptors or the bytes of already completed
  work. Admit work against FD, byte and scratch quotas, and use an ordered spool
  that can close per-file descriptors, preserving identity and verification on
  reopen. Reject over-budget requests before editing if spooling cannot keep
  the operation safe. Keep compression, backup publication and apply serial.
  No group-level atomicity is assumed.
- Benchmark active work and retained work separately before release, including a
  representative source tree, both processors, tight FD/space limits, and the
  backup implementation in use. The [backup study](backup-evaluation/README.md) and its
  zstd follow-up are independent work.

### Failure contract for the proposed opt-in path

Apply the JSON reporting rule at the point where stdout is committed. Before
any preview has been emitted, report an error as a single JSON document on
stdout and a diagnostic on stderr. Once the interactive preview is emitted,
it remains the only stdout document. Send the prompt, cancellation notice
and any later diagnostic to stderr. Exit 1 for a failure even if the
preview succeeded.

| Failure | Outcome |
| --- | --- |
| Invalid script | Exit 1. No worker edits, backup or prompt. |
| Missing, inaccessible or unreadable operand, resource exhaustion or stale snapshot before apply | Stop dispatch, drain started preparation and discard prepared rewrites. Select the first error in operand order for the primary diagnostic and identify the affected operand. Exit 1. No input writes or new backup. |
| Required backup cannot be created and published | Exit 1 and identify the backup failure. No input writes or published incomplete backup. |
| User declines confirmation | Exit 0, preserve the displayed preview, report cancellation in the prompt channel, discard prepared edits. No new backup or input writes. |
| Apply fails after writing has started | Stop subsequent writes. Exit 1. Report the successfully applied prefix, the failed or potentially partially written file and the untouched suffix in operand order. Give the backup ID and recovery command if a backup exists. With backups explicitly disabled there is no SedX recovery guarantee. |

The opt-in path must enforce the approved prewrite cancellation policy.
This is a SedX safety contract. GNU sed's multi-file behavior remains the
reference for interpreting scripts.

### Checks and existing gaps

- For the substitution above, `sed -s 's/old_name/new_name/g' a.rs missing b.rs`
  with `a.rs = old_name old_name\n` and `b.rs = keep\nold_name` writes
  `new_name new_name\nkeep\nnew_name` to stdout, diagnoses the missing file
  and exits 2. `-s` treats the inputs as separate streams. SedX file mode
  changes both existing files to those same respective bytes and emits the
  diagnostic on stderr, but exits 0 in both processors. The benchmark driver
  exits 1 with an empty stdout and both originals intact.
- `2s/old_name/old_name/;$!b;s//new_name/` demonstrates why arbitrary scripts
  are unsafe for file-level concurrency. Semicolons separate the commands.
  `2` selects line two, where substituting the name with itself stores the
  pattern. `$` selects the last line of the file, `!` inverts that selection,
  and `b` skips the rest of the script on all earlier lines. The empty
  pattern in the final substitution reuses the most recent expression.
  With separate-file counting, inputs `keep\nold_name\n` and `old_name\n`
  give `keep\nnew_name\n` and `new_name\n` in GNU sed and both SedX
  processors. GNU sed on the second file alone exits nonzero with no
  previous regular expression.
- In `p;P;=;F`, the four semicolon-delimited commands print the pattern
  space, its first line, the input line number and the filename.
  `-n` suppresses normal printing. For one-line files `A\n` and `B\n`,
  GNU sed with `-s -n` outputs `A, A, 1, a-path` then `B, B, 1, b-path`,
  each item on its own line. Both SedX JSON previews report the same ordered
  items in `printed_lines` with absolute fixture paths.
- `s/[z-a]/X/` asks to replace one character in the reversed range
  `[z-a]` with `X`. The start of the range sorts after its end in C.
  GNU sed exits 1 with empty stdout and a diagnostic on stderr. On the same
  two source files, both SedX processors exit 1 with an empty JSON file list
  and a diagnostic, preserving the originals. An unreadable second operand
  also exits 1 with an empty JSON file list and a diagnostic. An invalid
  backup destination exits 1 with empty stdout and a diagnostic. Both
  failures leave the original bytes intact.
- With both processors, the check reverses the input order, repeats one path,
  checks text and JSON preview, declines and then accepts the prompt, verifies
  the two applied byte streams, lists the backup and restores both originals.
  With the same substitution and input bytes, `sedx -B --streaming --json -i
  's/old_name/new_name/g' a.rs b.rs` emits one JSON preview with two
  replacements in `a.rs` and one in `b.rs`. Here `-B` selects BRE,
  `--streaming` selects the streaming file processor, `--json` selects the
  output format, and `-i` asks before applying. The check waits for the
  complete preview and prompt. Adding `--backup-dir a.rs` uses a regular file
  as the backup destination. In separate trials the check replaces `b.rs`
  with `keep\nalt_name` or removes it at the prompt. After answering `y`,
  all three trials exit 1 with
  the cause on stderr, no further stdout, no SedX writes and no new backup.
  Replacing `--streaming` with `--no-streaming` selects the in-memory
  processor and gives the same results. Answering `n` exits 0 with a
  cancellation notice on stderr, original bytes and no new backup.
  It also removes write permission from the second target after the interactive
  preview. The first file changes, the second fails, and a third remains
  untouched. Rollback restores the original byte streams once permissions
  are restored. A symlink operand is rejected before preview. Two hard-link names for one inode appear as two
  preview entries, confirming that canonical path deduplication alone is
  insufficient for identifying independent tasks.
- With `RLIMIT_NOFILE=64`, the CLI at the time of this study ran out of descriptors on 40 tiny
  changed files before writing any file, in both processors. This makes a
  whole-operation resource budget a prerequisite even for the opt-in path.
  See [resource limits for file batches](BATCH_RESOURCES.md) for the later
  implementation and fresh measurements.

No current CLI compatibility gaps were changed in this study.
