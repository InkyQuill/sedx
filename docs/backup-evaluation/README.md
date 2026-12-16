# Backup performance and retention evaluation

## Accepted direction

Prototype synchronous zstd level 1 with separately restorable snapshots and a user-level retention job. Keep gzip and legacy raw files readable. Add a filesystem clone fast path only if end-to-end trials on each supported filesystem justify its storage and portability costs. Revisit exact-content reuse if production-like traces show a high hit rate. Defer chained deltas and background compression until there is evidence that the extra state and failure recovery are worth maintaining.

The author approved independent zstd level 1 snapshots, configurable defaults of **7 days, 2 GB (2,000,000,000 bytes), and 50 operations**, and expiration of the last backup. If a snapshot alone exceeds the budget, abort before editing and preserve existing backups.

## Reproduce the experiments

Run from the root of this repository on Linux with Python 3, Rust/Cargo, GNU cp, zstd, Btrfs tools and an accessible systemd user manager. Use a Btrfs directory with several GiB free. The commands export the measured revision into a fresh trial directory and build both binaries there. The integrity fixture expects that revision's archive layout and rollback behavior. For the newer format and restore flow, see [Backup System](../ARCHITECTURE.md#backup_managerrs---backup-system).

```sh
(
  set -eu
  evaluation="$PWD/docs/backup-evaluation"
  mkdir -p target
  trial="$(mktemp -d "$PWD/target/backup-trial.XXXXXX")"
  mkdir "$trial/source"
  git archive --output="$trial/source.tar" e14a37bf48cd035a2e04a88218a19589eb568688
  tar -xf "$trial/source.tar" -C "$trial/source"
  cd "$trial/source"
  mkdir -p examples
  cp "$evaluation/create-backup.rs" examples/backup_probe.rs
  cargo build --release --locked --bin sedx --example backup_probe --target-dir "$trial/build"
  python3 "$evaluation/benchmark.py" "$trial/benchmark" \
    "$trial/build/release/sedx" "$trial/build/release/examples/backup_probe" \
    --mib 100 1024 1536 > "$trial/results.csv"
  python3 "$evaluation/integrity.py" "$trial/build/release/sedx" \
    "$trial/build/release/examples/backup_probe" "$trial"
  cargo test --locked --test backup_rollback --target-dir "$trial/build"
)
```

The seeded synthetic input has 1 KiB newline-terminated ASCII records with a structured prefix, 224 pseudo-random hex digits and repetitive padding. The three versions repeat the base, modify ten bytes halfway through it, and replace the pseudorandom field in every record. These sizes are 100 MiB, 1 GiB and 1.5 GiB. One observation per combination, with warm cache and no explicit cache eviction. Linux 7.3.8, Btrfs with transparent zstd:1, Ryzen 9 9950X3D, Python 3.14.10, Rust 1.100.1, zstd 1.6.0. The regular backup code was measured from `e14a37bf48cd035a2e04a88218a19589eb568688`.

The first time column measures the preparation phase until sedx is allowed to start. The second adds an actual forced streaming sedx edit with backup disabled, including its preview pass and rewrite. This splits a representative operation into two processes and does not instrument the exact first write in the original CLI. Peak RSS is the maximum among sequential child processes, including the editor. Source generation and prior-store setup are excluded. There is no crash-durability barrier inside the timings. The size column counts allocated file blocks after flushing, deduplicating hard-link inodes. For the clone it gives Btrfs exclusive bytes after the editor replaces the original, excluding filesystem metadata. Small allocation figures therefore depend on the filesystem and mount. Peak in-flight disk space is higher due to the staged edit and any staged backup.

Gzip is the actual sedx backup code. zstd runs one worker at level 1, copy forces materialization, and reflink requires a same-filesystem clone. Reuse compares a previous gzip stream against the source in 1 MiB blocks, links it on equality and calls normal gzip creation on the first mismatch. Delta writes changed 1 MiB blocks and positions against an existing raw base. Delta storage excludes that retained base, and the probe does not encode insert/delete alignment. Deferred compression has the copy or clone latency on the critical path and incurs a later read, compression and rewrite. Estimate its cost from those rows, allowing for transient coexistence of both representations.

[Raw measurements](results.csv)

## What the measurements show

At 1 GiB with a ten-byte change, gzip took 4.724 s before the edit phase and 5.598 s for both phases. zstd took 0.438 s and 1.292 s, with 118.262 MiB allocated versus 147.871 MiB for gzip. Peak RSS for both was 16.344 MiB including the editor. The result favors zstd on this corpus, including the case where every record changes.

For the unchanged 1 GiB version, stream comparison and linking took 0.713 s and added 0.004 MiB. On the ten-byte change, comparison plus the fresh gzip took 5.154 s. Across repeated edits to a single file, even small differences can remove the content-reuse benefit. The workload would need enough unchanged files per operation to justify reuse on top of a faster codec. Measure that hit rate before adding an index.

On the same small change, reflink took 0.049 s to prepare, but held about 1 GiB of exclusive extents after sedx replaced the file. The delta added about 1 MiB to its retained raw base for this change and about one full file when all records changed. Cloning can reduce waiting at the cost of retained bytes, and the block patch only saves space while depending on a base.

## Restore and pruning evidence

The observations below describe the measured revision.

The integrity fixture builds three genuine sedx point-in-time backups. Each has a stable file and a file with distinct bytes for that operation. It substitutes hard links for the stable gzip payload in the second and third operations and retains each operation's own metadata. Separate stores exercise removal by ID, manual count pruning, automatic count cleanup at 51 operations, and a real transient user timer executing age-based pruning. Every scenario removes the first name, restores the middle version and consumes it, edits the restored file, then restores the last version. Assertions check link counts and exact bytes. Aging the only remaining operation allows all backups to expire. The timer obtained exit status zero with only the temporary `SEDX_HOME` and was stopped after the trial. A real daily invocation, missed-run recovery after logout and non-Linux scheduling were not exercised.

The damaged-store trial overwrites a shared payload in place. Both restore attempts fail, keep their history entries and alter the destination before detecting the corruption. Removing a payload instead causes the current rollback to warn, exit successfully and consume the operation. These behaviors must be addressed before sharing payloads or enabling unattended deletion alongside restore. A fixture with a partial payload and no metadata stayed invisible to listing and survived age pruning. A forced link conflict preserved the occupied path and a subsequent independent gzip write produced the expected bytes. The existing backup integration suite covers legacy raw copies and legacy timestamp handling. Current metadata records source and stored paths in each entry and uses the `.gz` suffix for codec selection. Within one operation the current payload name derives from the basename, so two different files with that basename can overwrite the same payload. New writes need unique per-entry names.

## Design constraints

- Select the newest committed candidate for the same normalized source path. Record size and a content hash from the same immutable snapshot that will be edited. Use size as an early rejection and digest for lookup, and verify candidate integrity and byte equality against that snapshot when reusing. A path, size and mtime match is insufficient. On equal bytes, link an immutable backup payload into the new operation directory. Never use a hard link to a writable source or output file. On an unsupported filesystem, cross-volume target, missing or invalid candidate, or failed link, write a fresh independent compressed payload. Abort before editing if that write fails. A link saves writes and compression, but exact comparison still reads source and candidate. A hash index helps target lookups, but source hashing still reads the source.
- Make the backup from a stable read or clone. Detect source replacement or modification between capture and edit and restart or abort without touching the newer source. A clone is an independent file whose extents may remain shared. Its near-zero creation allocation can become retained old allocations after a full-file rewrite. Prefer measured post-edit size and account for temporary edit output when budgeting. Linux can probe reflink, macOS can probe APFS clonefile and Windows can probe volume-specific block cloning. A failed probe falls back to the portable writer. Explicitly version any new format, include codec and integrity metadata, and keep gzip and raw restore readers for older records. An optional asynchronous compressor must write a new payload and commit the metadata switch before retiring the raw copy.
- Serialize commit, prune and restore per store with an interprocess lock outside any operation directory. Keep protected transaction files separate from the history list. Stage payloads and metadata on the same filesystem, flush and atomically publish the completed operation, then allow source edits. A prune must not invalidate an in-flight candidate, restore or active edit. Hold the lock or use a recoverable pin through those operations. Recover abandoned staging on startup or maintenance under the lock. A restore should verify all required data and prepare all output files before replacing targets. A multi-file restore needs a journal or equivalent recovery for interrupted replacements, and should consume the operation only after success. An integrity error must keep metadata and the user's current data recoverable.
- Unlinking one operation path preserves other hard links. Corruption or truncation of the shared inode affects every reference, even though directory removal is safe. Replacing an immutable payload needs an atomic metadata update, with errors surfaced for affected restore points. Delta bases require reference tracking and verified reconstruction, and age pruning must retain the base or rebase dependents first. Fixed-size deltas can degenerate after insertions that shift blocks. Avoid a dependency chain per version until the workload warrants it.

## Retention and unattended execution

Apply a shared maintenance routine after a committed transaction and daily through the OS. Under the store lock, remove snapshots past seven days, then evict the oldest until configured byte and count limits both hold. Retain active operations until their edits finish. Count file allocations once per hard-linked file identity. For CoW clones, use a conservative full-allocation estimate when exclusive extent accounting is unavailable. Recalculate after each deletion because a shared file may release no data until its last reference is removed. Keep an estimate for staging and edit output in the free-space check, then check actual outcomes while writing. The current uncompressed-input calculation with a 60% free-space cutoff can reject a small compressed or reused snapshot. The existing 2 GiB warning is not a storage cap.

An operation larger than the total budget needs a safe default. Proposed behavior is to stage it while checking free space, measure the result and abort before editing if it cannot fit even by itself. Keep existing usable backups intact on failure. Let the user raise the budget or choose an explicit override before retrying. Do not iterate over deletions that cannot make room. Plan evictions under the lock and only prune healthy older entries after the next operation is committed. A stricter staging limit can fail early when the volume cannot support the temporary peak.

Offer installation of a user-scoped job with an opt-out. Pass an absolute executable and an explicit store path, including any nondefault path selected by the user. The current age-only CLI uses `SEDX_HOME/.sedx/backups` and cannot apply the proposed size policy or independently address an arbitrary `--backup-dir`. A maintenance entry point needs to accept the registered store path and shared policy. Make registration idempotent and update it when the executable or registered stores move. Provide status showing enablement, last result, next run when available and the store list. Support disable and re-enable, and remove registrations on uninstall. With scheduling unavailable or declined, keep maintenance on normal sedx use and allow a manual run. An offline machine cannot clean until it resumes.

- **Linux** uses a user systemd timer with `OnCalendar=daily` and `Persistent=true`. Inspect with `systemctl --user list-timers` and the service journal, disable and re-enable via `disable --now` and `enable --now`. Persistent catches missed ticks when the manager starts. Without lingering the user manager may not remain active after logout. Offer user crontab where appropriate, with explicit login/catch-up limitations. [systemd timer documentation](https://freedesktop.org/software/systemd/man/latest/systemd.timer.html)
- **macOS** uses a LaunchAgent with `StartCalendarInterval` and a run on login to catch shutdown gaps. Inspect with `launchctl print`, disable or re-enable with `bootout` or `bootstrap` in the user's GUI domain. Calendar events can run on wake after sleep. A user LaunchAgent needs an active user session. [Apple timed jobs documentation](https://developer.apple.com/library/archive/documentation/MacOSX/Conceptual/BPSystemStartup/Chapters/ScheduledJobs.html)
- **Windows** uses Task Scheduler with a daily trigger, `StartWhenAvailable`, no overlapping instances and least-privilege user execution. An interactive-token task waits for a user session. Verify support for a separate logged-out mode against account policy before offering it. Inspect with `Get-ScheduledTaskInfo` and toggle with `Disable-ScheduledTask` and `Enable-ScheduledTask`. [Microsoft Task Scheduler settings](https://learn.microsoft.com/en-us/windows/win32/taskschd/taskschedulerschema-startwhenavailable-settingstype-element)

Before shipping, repeat on representative manuscript data and cold caches, run shared-storage and low-space fault tests, and smoke-test each native scheduler after sleep, logout, and restart on clean profiles. The experiments evaluate candidates and the existing Linux CLI. They do not prove a future production implementation.

See the [follow-up CLI comparison](zstd-cli-comparison.md) for measurements of the implemented zstd snapshots.
