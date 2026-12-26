# In-memory processor memory profile

Measured on Linux x86-64 (CachyOS 7.4.0, Rust 1.100.1, GNU sed 4.10).
Both binaries were built with `cargo build --release --locked` in the same
disk-backed target directory. The baseline was
`26b34a15879003759fc7a72d9a98cd782cf3c849`.

## Workloads

Use an isolated `SEDX_HOME` and a temporary directory on disk. For each size,
write `b"a\n" * size` to `input` and use the same path and bytes for both
binaries. For the unterminated case, omit the last LF. Discard stdout and
measure each process separately. The table uses the median of three runs of
Linux `wait4` peak RSS and monotonic wall time. GNU `time -v` provides the
same RSS unit, KiB. The RSS runs used the standard allocator directly.

```sh
LC_ALL=C NO_COLOR=1 SEDX_HOME="$scratch/home" \
  /usr/bin/time -v "$sedx" -B --dry-run --no-streaming "$expression" "$scratch/input" >/dev/null
```

`-B` selects BRE, `--dry-run` leaves the input in place, and
`--no-streaming` selects the in-memory processor. Omit the last option
for the branch workload to exercise automatic selection. The single quotes
below protect the expressions from the shell. In `s/pattern/replacement/`,
`s` starts a substitution and the slashes delimit its pattern and replacement.
With these expressions each substitution stops after the first match in a
record.

| Workload | Expression and effect |
| --- | --- |
| No matches | `'s/z/b/'` substitutes the first `z` in each row with `b`. The input contains only `a`, so the output bytes equal the input. |
| Every row | `'s/a/b/'` substitutes the first `a` with `b` in each row, yielding repeated `b\n`. |
| Sparse | `'1s/a/b/;50000s/a/b/;$s/a/b/'` applies that substitution only at rows 1 and 50,000 and at the last row (`$`). Semicolons separate commands. When the input has exactly 50,000 rows, the second and third addresses target the same row and the third substitution has no match. |
| Branch fallback | `'s/a/b/;t end;d;:end'` substitutes `a`, then `t` jumps to the label `:end` on success. The jump skips `d`, which would delete the row. The repeated `a` input produces repeated `b\n`. The JSON report confirms in-memory execution. |
| Explicit prints | `'s/a/b/p;p'` substitutes `a`. The substitution flag `p` prints on success, and the standalone `p` prints again. Each input record becomes `b\n`, with two separate `b` entries in the SedX file report. |
| No final LF | `'s/a/b/'` on the same input without its last LF produces `b` rows, also without a final LF. |
| Quit, deleted suffix | `'1q'` exits after outputting the first row. The rewritten bytes are `b"a\n"`. The diff attributes every later deletion to its original row. |

For a two-row input `b"a\na"`, the dense and branch scripts yield
`b"b\nb"`, the no-match script yields `b"a\na"`, and the quit script
yields `b"a\n"`. The same bytes were observed with GNU sed (default BRE,
`LC_ALL=C`) and SedX. On `b"a\n"`, the explicit-print script yields
`b"b\nb\nb\n"` on both programs' stdin route. The substitution flag
and standalone print produce two copies, followed by automatic output.
In SedX file mode the expected and observed rewritten bytes are `b"b\n"`
and the two explicit copies are in `printed_lines`.

## Peak RSS and wall time

| Workload | Records | Peak RSS before → after (KiB) | Wall time before → after (ms) |
| --- | ---: | ---: | ---: |
| No matches | 50,000 | 24,528 → 16,740 | 18.7 → 14.5 |
| Every row | 50,000 | 30,684 → 20,084 | 31.9 → 22.4 |
| Sparse | 50,000 | 25,108 → 18,828 | 17.9 → 10.2 |
| Branch fallback | 50,000 | 30,708 → 20,584 | 32.1 → 21.3 |
| Explicit prints | 50,000 | 42,032 → 26,212 | 47.3 → 28.8 |
| No final LF | 50,000 | 30,676 → 20,376 | 32.3 → 20.4 |
| Quit, deleted suffix | 50,000 | 20,360 → 18,240 | 11.5 → 8.9 |
| No matches | 125,000 | 53,652 → 29,612 | 43.6 → 33.3 |
| Every row | 125,000 | 68,284 → 39,268 | 77.2 → 48.7 |
| Sparse | 125,000 | 53,616 → 32,872 | 39.4 → 23.0 |
| Branch fallback | 125,000 | 68,692 → 39,628 | 82.8 → 51.0 |
| Explicit prints | 125,000 | 96,264 → 53,128 | 112.1 → 73.1 |
| No final LF | 125,000 | 68,316 → 39,936 | 76.3 → 49.4 |
| Quit, deleted suffix | 125,000 | 41,004 → 36,320 | 25.4 → 19.3 |
| No matches | 250,000 | 101,236 → 55,028 | 85.0 → 65.6 |
| Every row | 250,000 | 133,216 → 72,784 | 150.9 → 100.6 |
| Sparse | 250,000 | 102,692 → 62,024 | 78.1 → 41.7 |
| Branch fallback | 250,000 | 132,668 → 72,964 | 156.0 → 102.3 |
| Explicit prints | 250,000 | 187,536 → 100,664 | 223.6 → 144.3 |
| No final LF | 250,000 | 133,060 → 72,300 | 155.5 → 93.8 |
| Quit, deleted suffix | 250,000 | 76,192 → 63,636 | 50.5 → 36.3 |
| No matches | 500,000 | 199,868 → 104,576 | 196.3 → 126.4 |
| Every row | 500,000 | 264,792 → 154,464 | 317.9 → 227.8 |
| Sparse | 500,000 | 201,456 → 115,004 | 157.8 → 85.4 |
| Branch fallback | 500,000 | 264,032 → 154,480 | 340.5 → 198.1 |
| Explicit prints | 500,000 | 374,836 → 211,792 | 471.6 → 282.9 |
| No final LF | 500,000 | 264,244 → 154,048 | 306.6 → 182.3 |
| Quit, deleted suffix | 500,000 | 146,364 → 119,700 | 99.4 → 70.5 |

- No matches grew by 393 → 196 bytes of peak RSS per additional record between 50,000 and 250,000 records.
- Every row grew by 525 → 270 bytes of peak RSS per additional record between 50,000 and 250,000 records.

## Retained allocations and fallback

A separate Linux allocator-interposition run tracked the usable bytes of live
allocations at each allocation or release and attributed them to their call
sites. Cumulative requested bytes include reallocations at their requested
size. These measures exclude the tracer's own bookkeeping and allocator
metadata. They measure heap use and can differ from process RSS.

| Workload at 250,000 records | Peak live heap before → after (bytes) | Allocation and reallocation calls before → after | Cumulative requested before → after (bytes) |
| --- | ---: | ---: | ---: |
| No matches | 92,318,520 → 42,704,048 | 3,000,647 → 1,750,635 | 135,363,404 → 111,746,510 |
| Every row | 119,878,008 → 62,603,000 | 6,999,782 → 2,999,710 | 419,841,239 → 205,291,033 |
| Sparse | 93,486,240 → 51,093,304 | 3,000,794 → 750,735 | 241,718,916 → 127,526,484 |
| Quit, deleted suffix | 65,472,680 → 55,296,304 | 1,999,695 → 999,617 | 162,851,921 → 131,328,533 |

At the baseline no-match heap peak, about 17.2 MiB belonged to per-record
origin vectors, 7.6 MiB to fallback line indexes, 5.7 MiB to cloned strings,
and 42.3 MiB to live vector storage grown through the allocator. The dense
peak likewise retained 17.2 MiB in origin vectors and 11.4 MiB in cloned
strings. The processor now indexes records in the shared input buffer,
represents one-to-one output origins inline, releases emitted records during
rendering, and passes borrowed gap slices into diff construction. The formatter
borrows report rows and visits context ranges directly.

The baseline fallback was also profiled directly with the same
`TextDiff::from_lines` call used by SedX. Each input contained 5,000 copies of
`a` plus LF. The comparison text was identical, changed to `b` at record
1,001 only, or changed to `b` at every record. Peak live heap for the whole
harness was 222,632, 222,632 and 702,184 bytes respectively, with 1, 3 and 1
diff operations. Single traced runs took 0.19, 0.20 and 0.38 ms for the diff
call. The equal-text LF fast path avoids building those indexes. Unequal
texts and inputs containing CR still use the same fallback algorithm.
Public reports still own their strings, including changed text present
in both `changes` and `all_lines`.

## Functional verification

The release comparison ran 486 checks across BRE and ERE in the C locale.
It compared GNU sed stdin and edit bytes, and compared the base and task
binaries' JSON and text previews at context sizes zero and three. It covered
automatic selection and forced streaming where supported, explicit prints,
repeated rows, adjacent changes, inserts, deletes, multiline input,
empty records, CRLF, bare CR, long rows, and files without a final LF.
It checked preview file timestamps, no-op timestamps and rollback of modified
files. An additional selection check on `b"a\na\na\na\n"` found four
modified rows with both workloads described above. The JSON flag
`is_streaming` was true for the dense substitution and false for the branch
workload, with both default selection and an explicit `--streaming` request.
The regression in `tests/diff_output.rs` checks the source position
of a deletion and the output positions of two modified repeated rows.

The full suite needs `SEDX_REQUIRE_GNU_SED=1` for the side-file fixture
that asserts the result of a GNU in-place edit. On December 26 the legacy
backup coexistence test failed on both the base and task binaries because
the fixture dated December 14 had exceeded the default seven-day retention.
Both binaries passed that test with the realtime clock shifted eight days
back for the test process and its children. The monotonic clock and the
system clock were unaffected.

The full all-targets, all-features run under those conditions passed 1,025
tests with two ignored. The live GNU differential suite passed 87 tests with
the real clock. Formatting, strict Clippy, documentation and the doc test
also passed.
