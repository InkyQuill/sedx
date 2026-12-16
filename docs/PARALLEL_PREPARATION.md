# Parallel preparation of independent input files

The original streaming prototype cut median time with gzip backup by 55%
on 100 source files of 1 MiB with four workers. On 1,000 files of 4 KiB
the best backed-up result saved 16%. The production CLI keeps sequential
preparation by default and exposes parallel preparation through `--jobs`.

## Measure the production CLI

```sh
cargo build --release --locked --bin sedx
python3 scripts/check-parallel-prepare.py
python3 scripts/bench-parallel-prepare.py --sets medium tree --processors auto streaming memory --scratch target
python3 scripts/bench-parallel-prepare.py --sets medium --modes backup --processors auto --scratch target
python3 scripts/bench-parallel-prepare.py --sets small --scratch target
python3 scripts/bench-parallel-prepare.py --sets small mixed single --processors streaming auto memory --scratch /dev/shm
python3 scripts/bench-parallel-prepare.py --sets medium --density none rare --profile literal regex --modes preview apply --jobs 1 4 --scratch /dev/shm
python3 scripts/bench-parallel-prepare.py --sets large --density rare --processors streaming --scratch /dev/shm
```

Each benchmark uses fresh inputs and compares the complete JSON digest to the
sequential CLI. The backup runs use the configured default zstd format. The
tree workload copies the Rust source files under `--tree` (default `src`).
See [the specification](SPECIFICATION.md#parallel-file-preparation) for the CLI contract.

## Production results with zstd

Linux 7.3.8, Ryzen 9 9950X3D, 32 logical CPUs, Rust 1.100.1, Btrfs on
NVMe and a descriptor limit of 1,048,576. The feature branch started from
`ba1355e09e6c57a8f214fba188fec54c82ac2cb6`. The default configuration
requests streaming for supported scripts. The tree workload copied 33
Rust sources from this repository (about 634 KiB). It uses
`s/pattern/search_pattern/g`, which replaces every occurrence of the plain
text `pattern` on each line. For example, `let pattern = value;\n`
becomes `let search_pattern = value;\n`. The tree check matched GNU sed's
bytes and restored all originals using the published zstd backup.

Median seconds [min–max], three runs per variant, with fresh inputs,
rotating order and normal host activity, including concurrent verification runs.

| Workload | Sequential | Jobs 1 | Jobs 2 | Jobs 4 | Jobs 8 |
| --- | ---: | ---: | ---: | ---: | ---: |
| 100 × 1 MiB, default | 3.328 [2.575–4.447] | 2.860 [2.852–2.927] | 2.642 [2.244–2.840] | 1.970 [1.681–2.771] | 2.034 [1.989–2.354] |
| 100 × 1 MiB, default, priority-only run | 2.560 [2.550–2.895] | 2.784 [2.674–3.180] | 2.688 [2.433–2.890] | 1.942 [1.813–2.063] | 3.716 [1.590–3.981] |
| 100 × 1 MiB, streaming | 2.718 [2.654–3.082] | 2.530 [2.379–2.945] | 1.988 [1.908–2.518] | 1.677 [1.658–1.678] | 1.547 [1.535–2.710] |
| 100 × 1 MiB, in memory | 2.550 [2.349–2.656] | 2.621 [2.242–3.087] | 1.958 [1.842–2.015] | 1.691 [1.513–1.980] | 1.815 [1.528–2.012] |
| 1,000 × 4 KiB, streaming | 8.938 [8.323–9.338] | 8.932 [8.703–10.989] | 9.713 [4.590–10.095] | 8.559 [4.983–11.368] | 8.246 [7.179–8.701] |
| Source tree, default | 0.251 [0.216–0.304] | 0.212 [0.208–0.230] | 0.201 [0.199–0.204] | 0.203 [0.187–0.213] | 0.195 [0.192–0.197] |
| Source tree, streaming | 0.208 [0.207–0.214] | 0.212 [0.193–0.214] | 0.205 [0.199–0.286] | 0.184 [0.182–0.197] | 0.183 [0.176–0.188] |
| Source tree, in memory | 0.274 [0.271–0.283] | 0.266 [0.230–0.289] | 0.255 [0.232–0.303] | 0.257 [0.233–0.287] | 0.253 [0.222–0.426] |

Resources for the sequential CLI and four workers. RSS is the maximum
reported by Linux `wait4`. Descriptor counts and allocated blocks are
sampled every 50 ms. Block counts include open temporary files, retained
scratch files and backup files. The thread count includes the coordinator.
Sampling can miss brief activity.

| Workload | CPU median (s) | RSS (MiB) | Open descriptors | Temporary and archive (MiB) | Sampled threads |
| --- | ---: | ---: | ---: | ---: | ---: |
| 100 × 1 MiB, default | 1.815 → 1.762 | 19.6 → 19.6 | 9 → 24 | 307.64 → 307.64 | 1 → 5 |
| 100 × 1 MiB, default, priority-only run | 1.661 → 1.822 | 20.9 → 20.9 | 9 → 24 | 307.64 → 307.64 | 1 → 5 |
| 100 × 1 MiB, streaming | 1.705 → 1.770 | 19.6 → 19.6 | 9 → 21 | 307.64 → 307.64 | 1 → 5 |
| 100 × 1 MiB, in memory | 1.558 → 1.676 | 19.6 → 41.6 | 8 → 8 | 307.64 → 307.64 | 1 → 5 |
| 1,000 × 4 KiB, streaming | 0.558 → 0.661 | 20.2 → 20.2 | 8 → 20 | 16.60 → 16.60 | 1 → 5 |
| Source tree, default | 0.036 → 0.040 | 19.8 → 19.8 | 7 → 7 | 1.34 → 1.34 | 1 → 1 |
| Source tree, streaming | 0.033 → 0.036 | 19.8 → 19.8 | 7 → 7 | 1.34 → 1.33 | 1 → 1 |
| Source tree, in memory | 0.035 → 0.039 | 19.8 → 19.8 | 8 → 7 | 1.34 → 1.34 | 1 → 1 |

Four workers reduced the default-path median for the 100 MiB workload
by 41% in the matrix and 24% in the priority-only run. Throughput rose from
30 to 51 MiB/s and from 39 to 51 MiB/s, respectively. Four workers also
saved 34% when forcing the in-memory processor. The native small-file
backup results stayed below the 20% threshold at every tested worker count.
The source tree operations were short and backed-up timings varied by
processor and repeat.

### Supplemental tmpfs measurements

The supplemental matrix used Linux tmpfs to reduce the time spent syncing
small backups on disk. It covered preview, application without a backup and
application with zstd in all three processor selections for the dense
inputs. These are median seconds [min–max].

| Dense workload, default processor with zstd | Sequential | Jobs 1 | Jobs 2 | Jobs 4 | Jobs 8 |
| --- | ---: | ---: | ---: | ---: | ---: |
| 1 × 1 MiB | 0.017 [0.017–0.018] | 0.018 [0.017–0.018] | 0.017 [0.017–0.018] | 0.018 [0.017–0.018] | 0.017 [0.017–0.018] |
| 1,000 × 4 KiB | 0.236 [0.233–0.237] | 0.235 [0.233–0.237] | 0.229 [0.227–0.233] | 0.194 [0.191–0.195] | 0.175 [0.173–0.177] |
| 32 mixed-size files | 1.167 [1.166–1.175] | 1.147 [1.138–1.166] | 1.155 [1.150–1.185] | 1.132 [1.131–1.173] | 1.134 [1.123–1.154] |

The no-match and rare-match runs used streaming with no backup. The
literal and BRE pattern profiles are described in the prototype section.

| 100 × 1 MiB, streaming | Sequential | Jobs 1 | Jobs 4 |
| --- | ---: | ---: | ---: |
| No matches, literal, preview | 0.786 [0.782–0.788] | 0.780 [0.774–0.787] | 0.218 [0.215–0.219] |
| No matches, literal, apply | 0.807 [0.792–0.833] | 0.810 [0.804–0.823] | 0.236 [0.234–0.238] |
| No matches, regex, preview | 0.783 [0.782–0.795] | 0.819 [0.797–0.857] | 0.216 [0.215–0.220] |
| No matches, regex, apply | 0.832 [0.822–0.841] | 0.820 [0.801–0.824] | 0.234 [0.224–0.235] |
| Rare matches, literal, preview | 0.773 [0.773–0.774] | 0.788 [0.784–0.802] | 0.214 [0.212–0.220] |
| Rare matches, literal, apply | 1.044 [1.013–1.071] | 1.007 [1.000–1.018] | 0.391 [0.389–0.393] |
| Rare matches, regex, preview | 0.798 [0.796–0.817] | 0.815 [0.790–0.844] | 0.226 [0.218–0.233] |
| Rare matches, regex, apply | 1.021 [1.014–1.024] | 1.023 [1.007–1.045] | 0.401 [0.398–0.405] |

The 128 MiB inputs exceeded the per-window working-set estimate, so
the streaming CLI prepared one file at a time for every requested worker
count. The large tmpfs mode runs overlapped. Each mode used fresh inputs
and rotated the starting variant across repeats. Sampled peaks during
apply with zstd were nine descriptors and 2.02 GiB of scratch and archive
blocks for both the sequential CLI and four requested workers.

| 8 × 128 MiB, rare matches | Sequential | Jobs 1 | Jobs 2 | Jobs 4 | Jobs 8 |
| --- | ---: | ---: | ---: | ---: | ---: |
| Preview | 8.252 [8.218–9.213] | 8.427 [8.239–8.860] | 8.363 [8.180–8.363] | 8.105 [8.056–8.173] | 8.215 [8.172–8.612] |
| Apply | 10.642 [10.640–10.758] | 10.744 [10.640–11.071] | 10.734 [10.604–11.329] | 10.643 [10.616–10.904] | 10.714 [10.613–11.153] |
| Backup | 12.263 [12.040–12.872] | 12.048 [11.920–12.210] | 12.408 [12.166–12.575] | 12.263 [12.246–12.412] | 12.290 [12.133–12.777] |

The production measurements include 912 complete trials. All variants
within each comparison produced identical JSON digests.

### Retest after accounting for replacement growth

The CLI was retested on Btrfs with zstd, fresh inputs for every trial, and
three repetitions with a rotating starting variant. The copied source tree
contained 33 Rust files, 18 of which changed. Times are median seconds
[minimum–maximum]. Each series produced identical JSON for every variant.

| Workload with zstd | Processor | Sequential | Jobs 1 | Jobs 2 | Jobs 4 | Jobs 8 |
| --- | --- | ---: | ---: | ---: | ---: | ---: |
| 100 × 1 MiB | Auto | 2.057 [1.889–2.269] | 1.787 [1.745–1.987] | 1.380 [1.242–1.571] | 0.953 [0.879–1.528] | 0.877 [0.836–1.470] |
| 100 × 1 MiB | Streaming | 1.882 [1.758–2.144] | 1.953 [1.890–2.221] | 1.527 [1.272–2.179] | 0.976 [0.880–1.105] | 0.903 [0.805–1.104] |
| 100 × 1 MiB | In memory | 1.619 [1.618–1.733] | 1.568 [1.558–1.617] | 1.120 [1.119–1.192] | 0.842 [0.828–0.890] | 0.795 [0.790–0.880] |
| 1,000 × 4 KiB | Auto | 1.402 [1.258–1.447] | 2.290 [1.519–2.423] | 1.616 [1.606–1.905] | 1.514 [1.446–1.814] | 1.375 [1.221–1.567] |
| 1,000 × 4 KiB | Streaming | 1.572 [1.315–1.839] | 1.614 [1.396–1.777] | 1.537 [1.247–1.884] | 1.304 [1.163–1.776] | 1.750 [1.180–1.889] |
| 1,000 × 4 KiB | In memory | 1.198 [1.196–1.809] | 1.205 [1.171–1.270] | 1.182 [1.166–1.293] | 1.132 [1.116–1.186] | 1.123 [1.096–1.133] |
| Source tree | Auto | 0.052 [0.052–0.053] | 0.057 [0.056–0.200] | 0.048 [0.048–0.054] | 0.044 [0.043–0.044] | 0.041 [0.041–0.041] |
| Source tree | Streaming | 0.053 [0.052–0.057] | 0.053 [0.052–0.057] | 0.050 [0.049–0.058] | 0.046 [0.044–0.049] | 0.045 [0.040–0.052] |
| Source tree | In memory | 0.055 [0.052–0.055] | 0.057 [0.052–0.059] | 0.051 [0.051–0.054] | 0.045 [0.045–0.046] | 0.042 [0.038–0.042] |

With four workers, the priority workload saved 53.7% in auto, 48.2% with
streaming forced, and 48.0% in memory. In auto the peak RSS was 20.5 MiB
in both variants, sampled descriptors rose from 9 to 24 and temporary
files and the archive occupied 307.64 MiB in both variants. In memory peak
RSS rose from 20.5 to 40.0 MiB and sampled descriptors from 7 to 10.
The benchmark observed four worker threads and the coordinator in each
priority mode. The automatic processor on the copied source tree saved
15.7% with four workers. On 1,000 small files with zstd, every combination
of worker count and processor stayed below 20% savings. Short runs can
finish between descriptor and temporary space samples.

Single-repeat smoke runs also covered preview and apply across the three
processor selections, mixed files with zstd, and the zero-match and
rare-match profiles. On 100 files of 1 MiB the plain literal search still
ran on four workers. The BRE pattern profile ran one file at a time
because the estimator allows a replacement at every byte boundary for
patterns whose consumed width it cannot prove. This raises each 1 MiB
file's estimate above the 100 MiB window budget.

All 354 runs in this retest produced matching JSON within their series.
The eight 128 MiB files with rare matches were prepared one at a time at
every requested worker count. With zstd the sequential trial took 11.752 s
and the four-job trial took 11.829 s. Both peaked at eight sampled descriptors
and 2.02 GiB of temporary and archive space.

The final release build repeated the priority auto/zstd series (15 trials).
Median seconds [minimum–maximum] were 1.742 [1.731–1.777] sequentially,
1.737 [1.701–1.750] with one job, 1.195 [1.158–1.306] with two,
0.862 [0.846–0.881] with four, and 0.775 [0.767–0.809] with eight.
Four jobs saved 50.5%. Peak RSS was 20.6 MiB in both the sequential and
four-job trials. The sampled descriptor peak rose from 9 to 23, and the
temporary files and archive occupied 307.64 MiB in both cases.
All 15 reports had the same JSON digest.

### Retest after accounting for per-line records

The release CLI was built with the escaped-line display changes from main
(`a57f0bebb34500687d09aa4d7645aca15c228286`). On Linux with Btrfs and
zstd, each group used three runs with fresh inputs and a rotating starting
variant. The source-tree workload copied 33 Rust files and changed 18.
Some runs overlapped with other checks or benchmark series. Times are
median seconds [minimum–maximum]. All variants within a series produced
identical JSON.

| Workload with zstd | Processor | Sequential | Jobs 1 | Jobs 2 | Jobs 4 | Jobs 8 |
| --- | --- | ---: | ---: | ---: | ---: | ---: |
| 100 × 1 MiB | Auto | 2.082 [1.942–2.237] | 2.152 [2.029–2.271] | 1.427 [1.330–1.648] | 1.188 [1.007–2.670] | 1.159 [1.137–1.324] |
| 100 × 1 MiB | Streaming | 1.820 [1.816–1.917] | 1.766 [1.732–1.943] | 1.274 [1.269–1.394] | 0.917 [0.910–0.941] | 0.882 [0.881–0.931] |
| 100 × 1 MiB | In memory | 1.825 [1.719–2.114] | 2.507 [1.902–2.906] | 1.999 [1.518–2.042] | 1.337 [1.063–1.773] | 1.058 [0.940–1.666] |
| 1,000 × 4 KiB | Auto | 1.468 [1.299–1.646] | 1.444 [1.425–1.851] | 1.283 [1.251–1.472] | 1.244 [1.231–1.331] | 1.282 [1.273–1.653] |
| 1,000 × 4 KiB | Streaming | 1.421 [1.408–1.524] | 1.497 [1.399–1.542] | 1.493 [1.359–1.600] | 1.343 [1.343–1.404] | 1.275 [1.212–1.434] |
| 1,000 × 4 KiB | In memory | 1.350 [1.237–1.561] | 1.285 [1.246–1.290] | 1.286 [1.261–1.300] | 1.218 [1.198–1.716] | 1.186 [1.178–1.209] |
| Source tree | Auto | 0.060 [0.057–0.086] | 0.058 [0.056–0.242] | 0.054 [0.053–0.072] | 0.054 [0.049–0.055] | 0.047 [0.046–0.051] |
| Source tree | Streaming | 0.058 [0.055–0.058] | 0.056 [0.054–0.057] | 0.051 [0.051–0.052] | 0.049 [0.048–0.051] | 0.047 [0.046–0.186] |
| Source tree | In memory | 0.062 [0.059–0.063] | 0.059 [0.057–0.062] | 0.056 [0.053–0.062] | 0.050 [0.050–0.059] | 0.050 [0.049–0.056] |

Peaks for the sequential CLI and four jobs. Positive percentages indicate
a reduction in elapsed time. The disk sample includes temporary files and
the backup archive.

| Workload with zstd | Processor | Median savings | RSS (MiB) | Sampled FD | Sampled disk (MiB) |
| --- | --- | ---: | ---: | ---: | ---: |
| 100 × 1 MiB | Auto | +42.9% | 19.7 → 19.7 | 9 → 24 | 307.64 → 307.64 |
| 100 × 1 MiB | Streaming | +49.6% | 19.7 → 19.7 | 9 → 24 | 307.64 → 307.64 |
| 100 × 1 MiB | In memory | +26.7% | 19.7 → 38.1 | 7 → 8 | 307.64 → 307.64 |
| 1,000 × 4 KiB | Auto | +15.3% | 19.7 → 19.7 | 8 → 13 | 16.62 → 16.62 |
| 1,000 × 4 KiB | Streaming | +5.5% | 19.7 → 19.7 | 8 → 12 | 16.62 → 16.62 |
| 1,000 × 4 KiB | In memory | +9.8% | 19.7 → 19.7 | 7 → 7 | 16.62 → 16.62 |
| Source tree | Auto | +8.7% | 19.7 → 19.7 | 7 → 6 | 1.38 → 0.94 |
| Source tree | Streaming | +15.5% | 19.7 → 19.7 | 6 → 6 | 1.38 → 0.30 |
| Source tree | In memory | +18.8% | 19.7 → 19.7 | 7 → 7 | 1.38 → 1.38 |

Four jobs meet the 20% recommendation threshold for the priority workload
with automatic processor selection and zstd. The source-tree and small-file
results measure the particular fixtures on this filesystem.

The full retest covered 354 trials. The other series exercised preview and
apply on all processor selections, mixed sizes and single files with zstd,
and zero-match and rare-match inputs with both pattern profiles. Each
series had matching JSON across its variants. The BRE profile and the
eight 128 MiB files each used one worker. For the latter, the zstd trial
took 12.698 s sequentially and 12.633 s with four requested jobs. Both
peaked at 18.8 MiB RSS, eight sampled descriptors and 2.02 GiB of temporary
and archive blocks.

## Prototype research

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
