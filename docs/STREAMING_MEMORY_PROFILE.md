# Streaming memory profile

This is a manual Linux benchmark for the historical goal of peak RSS below
100 MB on a 100 GB file, documented in `git show e26a486^:CLAUDE.md`.
Sizes in MB and GB are decimal. The threshold is
100,000,000 bytes (about 95.37 MiB). Peak RSS is reported in KiB.

## Run the benchmark

Build a release binary and choose an existing scratch directory on the
target disk as `SCRATCH`. Set the build scratch paths on disk when the
system's temporary directory is a tmpfs.

```sh
cargo build --release --locked --bin sedx
python3 tests/tools/memory_profile.py --scratch "$SCRATCH" \
  --bytes 10000000 --workloads miss rare dense delete group long \
  --processors streaming memory auto --modes apply preview backup \
  --gnu --probe > smoke.jsonl
python3 tests/tools/memory_profile.py --scratch "$SCRATCH" \
  --bytes 10000000 100000000 1000000000 --workloads miss rare dense delete group long \
  --modes apply preview backup > matrix.jsonl
python3 tests/tools/memory_profile.py --scratch "$SCRATCH" \
  --bytes 10000000000 100000000000 > large.jsonl
```

For the HDD, run both default workloads at 10 GB and select `--workloads miss`
at 100 GB. To repeat the fixed-size record test, use `--workloads long`
at 100 MB with `--line-bytes 1000000`, `10000000` and `100000000` in
separate runs. The other 100 MB controls use `--no-context`, or
`--processors auto --probe --repeats 2` for miss and rare.

The runner uses Python 3.11 or later and accepts `--binary` for a release
binary built in a separate target directory. Each case creates and cleans up
a private directory with its own SedX home, temporary files and backup data.
The process has a 4 GiB virtual address limit by default. Change it with
`--max-as-mib`. Pilot dense workloads at small sizes before scaling them.
A failed command or byte check makes the runner exit with status 1 after
the remaining cases. Each measured result goes to stdout as one JSON object.
Progress and setup errors go to stderr.

The runner checks initial free space. SedX also enforces its own scratch space
budget based on half the available space on each volume. An apply run can
reserve logical space for both a full original snapshot and a full rewrite,
plus report and edit spools. For a 100 GB uncompressed input, allow more than
500 GB free before fixture generation. Dense edits may require more space.
Measure files on the server itself when benchmarking a remote disk.

## Workloads and verification

All runs use `LC_ALL=C`, GNU sed's default BRE syntax, and the equivalent
SedX `-B` option. Single quotes in shell examples preserve the script text.
Absent an address, each command operates on every input line.

| Workload | Script | Expected effect |
| --- | --- | --- |
| Miss | `s/foo/bar/g` | No marker occurs. The file stays byte-identical. |
| Rare | `s/foo/bar/g` | The first line and each 100,000th line after it start with the marker. Only these markers change to `bar`. |
| Dense | `s/foo/bar/g` | Every line begins with `foo`, which changes to `bar`. |
| Delete | `/foo/d` | The slashes enclose an address pattern. `d` removes each matching line. The first line and each eighth line after it match. |
| Group | `{s/foo/bar/g; s/bar/baz/g;}` | Braces group the commands. Semicolons separate them. Each marked line starts with `foo` and passes through `bar` to `baz`. The first line and each eighth line after it are marked. |
| Long | `s/foo/bar/g` | Same as miss, with wider records. |

In each substitution, `s` is the replacement command, the slashes delimit
the pattern, replacement and flags, and `g` applies the replacement to every
match on a line. As a control, the three input lines `foo foo`, `keep` and
`foo`, each ending in LF, give `bar bar`, `keep` and `bar`, also with LF:

```sh
LC_ALL=C sed 's/foo/bar/g' input.txt
LC_ALL=C sedx -B --streaming 's/foo/bar/g' copy.txt
```

GNU sed writes the expected bytes to stdout. SedX writes the same bytes to the
copy, using the streaming file processor. The control matched on disk, and
`sedx rollback` recovered the original bytes. For a small delete and group
example, take two LF-terminated lines `foo A` and `--- B`. The expected
results are respectively `--- B\n` and `baz A\n--- B\n`. The generated
controls below check the equivalent layout and scripts on all generated
records, including the final LF.

Fixtures are repeated ASCII log-style records with fixed lengths including
the LF. The standard record width is 1,000 bytes and the long series starts
with 100,000 bytes per record. Each requested size must be divisible by the
record width. The `matches` column counts marked records. The group case
performs two substitutions per marked record. At each size, `--gnu` compares the generator's
expected SHA-256 with GNU sed's output before measuring. The runner compares
the exact length and SHA-256 of every successful result with the expected
output (or original bytes for preview). Fixture generation, the GNU sed
comparison, the processor probe and final verification sit outside the
timed interval.

`--probe` reads `files[].is_streaming` in a separate JSON preview of the same
script and fixture, for controls up to 100 MB. The measured CLI uses its text
report with stdout sent to a sink, so formatting and internal spooling still
take place. `apply` passes `--no-backup --force`, `backup` uses normal file
editing, and `preview` passes `--dry-run`.

The runner obtains the child's peak RSS and block I/O counters from
`wait4`. Small RSS figures can be influenced by the child inheriting pages of
the Python launcher before exec. The stopwatch includes process startup and up
to about 0.1 s of wait polling. Input MB/s uses the source size and elapsed
time, including all work done by SedX. The block I/O columns contain Linux
`ru_inblock` and `ru_oublock` counters, which depend on filesystem and caching.
Extra disk allocation is sampled every 100 ms across the scratch directory
and open file descriptors. It excludes the original input inode and deduplicates
hard links. Sampling can miss transient allocations. Btrfs on this host reported
near-logical `st_blocks` for a compressed control whose extents were encoded
and whose actual free-space delta was far smaller. Treat the extra-disk
column there as a per-file block estimate.

## Environment

The same Linux x86-64 SedX 1.2.0 release binary was used on both machines
(revision `a8a6573f9722fd372e45d4ac61b173c040f27275`, Rust 1.100.1,
`cargo build --release --locked --bin sedx -j 2`).

| Environment | CPU and available RAM before profiling | Filesystem | Linux / GNU sed |
| --- | --- | --- | --- |
| Local, small controls | Ryzen 9 9950X3D, 28 GiB available of 60 GiB | Home on NVMe, Btrfs, compression enabled for the mount | 7.3.8-1-cachyos / 4.10 |
| Local, large runs | Same machine | `/fast-storage` on NVMe, Btrfs with zstd:1, about 450 GiB free before runs | Same |
| yggdrasil | Ryzen 7 7700, 18 GiB available of 29 GiB | `/mnt/bigstorage`, rotational disk, ext4, about 14 TiB free | 7.0.0-44-generic / 4.9 |

The records are highly compressible. The local large run uses the mount's
compression to keep the fixture's physical footprint low. For the 100 GB
cases, compression was explicitly enabled with
`btrfs property set "$SCRATCH" compression zstd` on a dedicated scratch
directory. This leaves enough
available space for the scratch budget's logical reservations. Server runs
generate and process files on ext4. The comparison covers these two systems
as configured. CPU, cache, filesystem and compression differ, and caches
were left under normal OS control.

## Local memory results

The table shows peak RSS in MiB for forced streaming with backup disabled.
The other modes, processor controls, repeats, and I/O counters are in the
[measurement data](streaming-memory-results.csv).

| Workload | 10 MB | 100 MB | 1 GB |
| --- | ---: | ---: | ---: |
| Miss | 13.5 | 13.1 | 13.2 |
| Rare | 13.5 | 13.1 | 14.3 |
| Dense | 45.0 | 399.0 | 3951.8 |
| Delete | 24.1 | 191.3 | 1868.7 |
| Group | 25.5 | 204.2 | 1990.8 |
| Long | 13.9 | 13.6 | 6.9 |

Across these sizes, the miss and rare cases stayed near the launcher and
SedX baseline. The dense, delete and group cases increased with the number
of reported changes and exceeded 100 MB by the 100 MB input. Backups and
previews showed the same order of growth. At 1 GB with 10 matches the
normal apply with backup used 14.3 MiB.

At a fixed 100 MB of input and with zero matches, raising the record width
from 100 KB to 1 MB, 10 MB and 100 MB gave 13.6, 14.4, 91.8 and 480.0 MiB.
Thus the longest record can drive growth even when no changes are reported.
For the 100 MB dense case, a deliberate 64 MiB virtual address cap produced
an allocation failure. The runner preserved the diagnostic and child
signal status, continued with the miss control, then returned 1.

The source matches both observations. The stream engine reads and
transforms complete records. In its normal rewrite path it serializes
change records to disk, then deserializes them into a `Vec<LineChange>`
after checking whether the rewrite differs from the original. The
coordinator also collects callback changes into `text_changes` where the
comparison produces them. At 100 MB, omitting unchanged context dropped
the delete and group cases to 42.8 and 55.0 MiB, from 191.3 and 204.2 MiB.
Dense substitutions still used about 400 MiB. This isolates report context
as part of the footprint and change records themselves as another part.
The report and record paths are separate opportunities for reducing RSS.
[Streaming processor](../src/file_processor/streaming.rs#L527)
[CLI dispatch and reporting](../src/main.rs#L713)

All 54 GNU sed controls passed at 10 MB across forced streaming, forced
in-memory and automatic selection, with all three modes. JSON identified
the forced modes and selected streaming automatically with the default
generated config. At 100 MB, two automatic repeats each for miss and rare
also selected streaming and passed. Under these defaults, the generated
config enables streaming even below the configured size threshold.

## Large-file results

Each row represents one independently generated file and one measured apply
run without backup. The 100 GB fixtures contain 100 million records.
The rare fixture has 1,000 marked records at that size. The byte checks
included the entire generated input or rewritten file.

| Platform | Input | Workload | Peak RSS (MiB) | Elapsed (s) | Input (MB/s) |
| --- | ---: | --- | ---: | ---: | ---: |
| Local NVMe | 10 GB | Miss | 13.1 | 85.514 | 116.94 |
| Local NVMe | 10 GB | Rare | 7.6 | 108.468 | 92.19 |
| Local NVMe | 100 GB | Miss | 6.4 | 834.035 | 119.90 |
| Local NVMe | 100 GB | Rare | 21.0 | 1,029.532 | 97.13 |
| yggdrasil HDD | 10 GB | Miss | 13.4 | 202.359 | 49.42 |
| yggdrasil HDD | 10 GB | Rare | 14.5 | 616.910 | 16.21 |
| yggdrasil HDD | 100 GB | Miss | 13.4 | 3,353.016 | 29.82 |

The 100 GB miss stayed under the historical RSS threshold on both systems.
Rare edits also stayed under it on local NVMe at 100 GB. The 100 GB HDD
measurement covers miss. The HDD rare comparison uses 10 GB. The backup
and preview series reached 1 GB. These results establish the threshold for
specific workloads. They also show counterexamples on far smaller inputs
with dense edits or very wide records.

For the 100 GB miss, both runs reserved about 200 GB of reported scratch
blocks for the original snapshot and rewritten output. SedX must establish
byte identity before skipping replacement. The HDD took about four times as
long for this workload on the systems tested. See the CSV for CPU time,
block I/O counters and sampled disk allocation in each run.
An edit that changes the file also seals the prepared files and rechecks the
target and rewrite before publishing. These passes account for additional
reads in the rare case.
[Prepared rewrite verification](../src/file_processor/streaming.rs#L77)

Keeping change reporting bounded is the first target for reducing peak RSS
on densely edited files. Long records are a separate target. Review copies
of the pattern space and line buffers before choosing an optimization for
that workload.
