# Gzip and zstd in the SedX CLI

Each trial used an isolated store and a fresh copy of the input. The gzip baseline is `bcc249367a73df5ad57563b4f145d1541855656d`, which already uses prepared rewrites. The zstd build is the implementation in this change. Both were built in release mode with locked dependencies. Tests ran on Linux 7.3.8, Btrfs with transparent zstd:1, an AMD Ryzen 9 9950X3D, Rust 1.100.1, and GNU time 1.10.

The operation `LC_ALL=C sedx --streaming -B '1s/^/X/' input.txt` uses the real streaming file processor and basic regular expressions. The address `1` selects the first line. The `s` command replaces the empty match at the start of that line (`^`) with `X`. Slashes separate the pattern and replacement. Shell quotes keep the script together. With input bytes `alpha\nbeta\n`, GNU sed 4.10 under the same locale and SedX both produced `Xalpha\nbeta\n`. Rollback restored the original bytes.

The first time runs from launch to the original input's first replacement, observed with Linux inotify. Total time runs to process exit. GNU time reports peak RSS. Allocated size sums the blocks belonging to the snapshot after flushing. The CSV also records the logical size of metadata and payloads. Cold trials evicted the source data with `POSIX_FADV_DONTNEED`. Warm trials read the entire source. `mincore` reported 0% and 100% file-page residency respectively just before process launch. This controls the source page cache. Filesystem metadata and device caches were left to the host. Each cell below is the median of three trials with alternating execution order.

The four inputs are the [Project Gutenberg Shakespeare collection](https://www.gutenberg.org/ebooks/100), C++ standard library headers from the local GCC 16 installation in sorted path order, the [enwik8 Wikipedia corpus](https://mattmahoney.net/dc/textdata.html), and the previous study's seeded 1 GiB fixture (seed 752). The exact inputs are identified by their SHA-256 digests.

| Input | SHA-256 |
| --- | --- |
| Shakespeare | `eb61e33cab23dbe712ad57091ded6c7292ba91ac3bb2764f51a3223ec0068fe5` |
| C++ headers | `72fbbbaabb8021d02094cb9806b1253739b59dc4ec2581dc4a7ec55991d0eb65` |
| enwik8 | `2b49720ec4d78c3c9fabaee6e4179a5e997302b3a70029f30f2d582218c024a8` |
| 1 GiB synthetic | `7ab0aa4ffa230d135bbcf875c0ad47e888e17885cca9c01373dcce348ecbd4b9` |

| Input | Source cache | Gzip (delay s / total s / RSS MiB / allocated MiB) | zstd (delay s / total s / RSS MiB / allocated MiB) |
| --- | --- | --- | --- |
| shakespeare.txt | cold | 0.255 / 0.256 / 6.31 / 2.05 | 0.078 / 0.079 / 7.55 / 2.31 |
| shakespeare.txt | warm | 0.246 / 0.247 / 6.33 / 2.05 | 0.074 / 0.075 / 7.74 / 2.31 |
| libstdcxx-headers.txt | cold | 0.326 / 0.327 / 6.20 / 2.16 | 0.163 / 0.165 / 7.71 / 2.33 |
| libstdcxx-headers.txt | warm | 0.322 / 0.323 / 6.31 / 2.16 | 0.167 / 0.168 / 7.16 / 2.33 |
| enwik8 | cold | 3.104 / 3.105 / 6.41 / 34.83 | 0.817 / 0.819 / 7.37 / 38.79 |
| enwik8 | warm | 3.076 / 3.078 / 6.36 / 34.83 | 0.819 / 0.821 / 7.85 / 38.79 |
| synthetic-1GiB.txt | cold | 6.827 / 6.882 / 6.12 / 147.87 | 3.121 / 3.159 / 7.29 / 118.67 |
| synthetic-1GiB.txt | warm | 6.772 / 6.820 / 6.08 / 147.87 | 3.029 / 3.057 / 7.36 / 118.67 |

On these inputs zstd shortened the wait before editing by about 2.0–3.8×. Peak RSS increased by 0.8–1.5 MiB. The synthetic snapshot shrank from 147.87 to 118.67 MiB. The three real-text fixtures occupied more space with zstd level 1.

See the [48 raw observations](zstd-cli-results.csv). Run the comparison with Python 3 and GNU time. Pass absolute or checkout-relative paths to both binaries and all corpora.

```sh
python3 docs/backup-evaluation/compare-cli.py target/backup-cli-trials \
  /path/to/gzip-build/sedx /path/to/zstd-build/sedx \
  /path/to/shakespeare.txt /path/to/libstdcxx-headers.txt \
  /path/to/enwik8 /path/to/synthetic-1GiB.txt
```

## Scheduling verification

Linux ran the generated shell installer against a local archive with scheduling explicitly declined and enabled, followed by another installation, status inspection, and disable. Separate native systemd trials used a custom store with spaces, percent and dollar signs, re-registration, disable and re-enable, actual activation by a timer while SedX was idle, and catch-up from a missed one-shot calendar event. The timer kept `Persistent=true`. The user cron fallback was exercised with a test crontab command, including preserving unrelated entries through registration and removal.

Rust code for macOS and Windows passed target type checks using host zstd metadata for the check only. Their native registration, executable updates, scheduled cleanup and removal run as a non-blocking integration step in GitHub Actions. Its first hosted run is pending. Sleep, logout and missed-run recovery need a native interactive test outside hosted CI. The Linux tests exercised inactive timers and catch-up. They did not suspend the host or log the user out.
