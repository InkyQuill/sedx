# Security review: SedX (ZCode)

## Scope and method

- Code reviewed: `main` at `d46025e`. All non-test code under `src/` was read
  (about 17,000 lines). Build, release and packaging files were reviewed by a
  helper agent; every finding taken from it was spot-checked against the files.
- Binary used for experiments: `target/release/sedx`, rebuilt from this commit.
  Reference: GNU sed 4.10 at `/usr/sbin/sed`.
- Experiments ran in temporary directories with a separate `SEDX_HOME`, every
  command under `timeout`, nothing with real root, no real user files touched.
- Fuzzing: `cargo +nightly fuzz run` for 150 s per target against the existing
  corpus (parser: 54.6M executions, execution: 1.9M executions).
- `cargo audit`: 148 dependencies, 0 vulnerabilities, 0 warnings.

Labels: **Reproduced** means the output below was observed. **Code** means read
in the source with certainty but not executed. **Not tested** means reasoned
only.

Limitations: Kandev was not available in this session, so related cards were
not searched. macOS and Windows code paths were read, not run. The races in
finding 15 were not attempted. Fuzzing was short; the project's own suite
remains the reference.

## Result

No memory-safety problem was found: every `unsafe` block has a valid
justification, the fuzz targets produced no crashes, and the path policy
refused every symlink, device and traversal case I tried. The problems are in
what the tool does with valid input: stored backups are too readable, the
backup store is trusted without checks, the interactive confirmation does not
cover script output files, and several paths use memory or CPU without bound.

| # | Severity | Area | Finding | Status |
|---|---|---|---|---|
| 1 | Medium | Backups | Private files are stored as world-readable backup payloads | Reproduced |
| 2 | Medium | Backups | The backup store is trusted: a planted archive redirected `rollback` onto an unrelated file | Reproduced |
| 3 | Medium | Script outputs | `-i` confirmation and failure handling do not cover `w` files in default mode | Reproduced |
| 4 | Medium | Preview | Terminal control bytes from file content reach the preview, history and errors unescaped | Reproduced |
| 5 | Medium | Memory | stdin is buffered completely (300 MB in, 4.0 GB RSS) and produces nothing until EOF | Reproduced |
| 6 | Medium | CPU | Regex error diagnostics are quadratic (400 KB script takes 18 s) | Reproduced |
| 7 | Medium-Low | Parsing | `r`/`R` filenames are split at `;` and trimmed, so other commands run and other files are read | Reproduced |
| 8 | Low | Memory | Streaming preview costs about 196 bytes of RAM and 80 bytes of scratch per changed line | Reproduced |
| 9 | Low | Regex | glibc regex compile grows without bound on stacked `+` in `-E`/`-B`; GNU sed shares it | Reproduced |
| 10 | Low | Logging | `/var/log/.sedx_test_write` follows symlinks and truncates the target when run privileged | Reproduced (namespace) |
| 11 | Low | Config | `sedx config` silently replaces a malformed config with defaults | Reproduced |
| 12 | Low | Crashes | Full copies of the input stay behind in `.sedx-rewrite-*` and `.tmp*`; never cleaned | Reproduced |
| 13 | Low | Backups | `backup remove --force` with an ambiguous prefix removes the first match | Reproduced |
| 14 | Low | Durability | Rewritten file is not synced; the in-memory path truncates in place | Code, Reproduced |
| 15 | Low | Path policy | Check-then-use races on parent directories (narrow; partly mitigated) | Not tested |
| 16 | Low | Automation | `--json` with a parse error prints nothing on stdout in default mode | Reproduced |
| 17 | Low | Release | Unpinned Actions, `curl \| sh` in the release workflow, no release-profile settings | Verified |
| 18 | Low | Packaging | `contrib/` recipes disable or placeholder integrity; completion installer names wrong files | Verified |
| 19 | Low | Tooling | The execution fuzz harness runs the `w` flag and writes into its working directory; its unit test fails | Reproduced |
| 20 | Info | Misc | Broken pipe, unbounded metadata read, unused disk-space setting, log path ignores `SEDX_HOME` | Mixed |

## Scripts used below

Each script is explained once here.

**Script W**: `s/a/b/w out.txt`. Input: a file `in.txt` containing one line `a`.
`s` substitutes. `/a/` is the text to find and `/b/` the replacement. There is
no address, so it applies to every line. `/w out.txt` is a flag on `s`: after a
successful substitution, append the resulting line to `out.txt`. GNU sed opens
`out.txt` for writing when the script starts, which empties an existing file.

**Script R**: `r notes;w target.txt`. Input: a file `in2.txt` containing one line
`a`. In GNU sed, `r` reads a file and appends its content after the current
line. The filename is everything up to the end of the script line, so the name
is literally `notes;w target.txt`. That file does not exist, so nothing is
appended. `w FILE` writes the current line to FILE.

**Script M**: `s/a/b/g`. `s` substitutes, `/a/` is the text to find and `/b/`
the replacement. `g` replaces every occurrence on a line, not only the first.
Without `g`, `s/a/b/` replaces only the first occurrence on each line.

**Script E**: `s/two/TWO/` on a file whose first line contains escape bytes.

**Script X**: `s/` followed by `a{` repeated N times, then `2}/X/`. `{` normally
starts a counted repeat such as `{2}`. Here every `{` is followed by `a`, so the
pattern is invalid and the regex compiler rejects it. GNU sed in basic mode
treats such a `{` as a literal and runs normally.

**Script N**: with `-E`, `s/(AO\]z++++…+/X/g`. `\]` is a literal `]`. Each `+`
means "one or more of the preceding item".

## Findings

### Backups

#### 1. Medium: private files are stored as world-readable backup payloads

**Where**: `src/backup_manager.rs:127` (`fs::File::create_new`), `:876`
(`fs::create_dir`), `:835` (staging directory); `src/path_policy.rs:65`
(`fs::create_dir` for the store directories).

**What**: backup payloads and their directories get the process umask's default
mode. Nothing copies the original file's mode. GNU sed's `-i.bak` keeps the
original mode because it renames the file.

**Reproduced**: a `0600` file containing `secret-api-key`, edited with
`sedx 's/secret/SECRET/' proj/s.txt`:

```
drwxr-xr-x .sedx/backups/20261217-122702465-80188d00
drwxr-xr-x .sedx/backups/20261217-122702465-80188d00/payloads
-rw-r--r-- .sedx/backups/20261217-122702465-80188d00/payloads/file-0.zst
```

With `umask 000` the directories are `0777` and the payload `0666`.
`zstd -dc file-0.zst` prints `secret-api-key`. A custom `--backup-dir` behaves
the same. `operation.json` is correctly `0600`.

**Impact**: on a multi-user machine, any user who can traverse the path to the
store can read every backed-up file: `.env`, keys, credentials. This holds
wherever the home directory is traversable and always for a shared
`--backup-dir`. On this machine `~` is `0700`, which hides the default store.

**Fix**: create payload files with mode `0600` and archive directories with
`0700` (set permissions explicitly, as `ScratchBudget::rewrite_directory`
already does at `src/batch_resources.rs:29-33`), then narrow to the original
file's mode. Create the store itself with `0700`. Regression: back up a `0600`
file and `stat` the payload.

#### 2. Medium: the backup store is trusted without checks

**Where**: `src/backup_manager.rs:1237-1341` (`validate_restore_entries`; the
legacy branch at `:1283-1311` passes no binding), `:535-559` (`decode` without
integrity), `:1360-1402` (latest = newest recorded timestamp), `:711-728`
(store creation without a permission check).

**What**: `rollback` and `backup restore` write to whatever absolute path an
archive's `operation.json` names, with whatever content its payload holds.
Archives in the current zstd format are bound to their destination by an
unkeyed BLAKE3 hash, which detects corruption but not forgery. Archives with
`format_version: 0` (legacy) are accepted with no hash and no binding at all:
a directory with a raw file named after the target is enough. sedx also never
warns when the store is writable by others.

**Reproduced**: store `chmod 777`. `sedx --backup-dir STORE status` printed no
warning. A directory `STORE/20991231-235959deadbeef/` containing a plain file
`.bashrc` with `export PATH=/tmp/attacker/bin` and an `operation.json` with
`"format_version": 0` and a year-2099 timestamp, then:

```
$ sedx --backup-dir STORE rollback
Restored: …/home/.bashrc
Backup 20991231-235959deadbeef removed after restore
✅ Rollback complete
```

The victim's `.bashrc` now holds the attacker's line. Tampering with only the
path of a current-format archive was rejected (`Unexpected backup directory
layout`), as intended.

**Impact**: anyone who can write to the store gets file overwrite as the
victim, which is code execution at the next shell start. The default store is
not writable by others, so this needs a shared store: `--backup-dir` on shared
storage, or a group-writable directory.

**Fix**: refuse stores that are writable by group or others or not owned by the
current user, as OpenSSH does for its config. Reject legacy archives unless an
explicit flag allows them, or at least require the destination to match the
archive ID. For a planted archive, restoring the newest by recorded timestamp
is what makes the far-future date win; consider showing the destination list
before an ID-less `rollback`. Regression: the three-file legacy archive above
must be refused.

#### 13. Low: ambiguous backup-ID prefix removes the first match

**Where**: `src/main.rs:983-991` (`backup show`), `:999-1014` (`backup remove`).

**Reproduced**: two backups `20261217-122910135-…` and `20261217-122911338-…`.
`sedx backup remove 20261217-1229 --force` printed `Backup removed.` and
deleted the older one. `backup restore` and `rollback` require exact IDs, so
the subcommands disagree.

**Fix**: apply `validate_backup_id` and exact matching in `show`/`remove`, or
fail on more than one match.

### Script output files and the confirmation

#### 3. Medium: `-i` confirmation and failure handling do not cover `w` files

**Where**: `src/main.rs:332-342` (outputs are staged only with `--jobs`),
`:478` (`finish()` flushes them before the prompt), `:504-540` (prompt);
`src/file_processor/in_memory.rs:995-1008` and `:537-561` (open and truncate
during preparation).

**What**: without `--jobs`, a `w` target is truncated and written while the
preview is being prepared. That happens before the user answers the prompt and
whether or not the run later fails. `w` targets are never backed up.

**Reproduced** with Script W and `out.txt` containing `PRECIOUS`:

| Command | Answer or outcome | `in.txt` | `out.txt` |
|---|---|---|---|
| `sedx -i 's/a/b/w out.txt' in.txt` | answered N, "Operation cancelled." | `a` | `b` |
| `sedx -i --jobs 1 's/a/b/w out.txt' in.txt` | answered N | `a` | `PRECIOUS` |
| `sedx -i 'w out.txt' in.txt` | "No changes to apply.", no prompt | `a` | `a` |
| `sedx 'w out.txt' x1.txt x2.txt` (second file invalid UTF-8) | exit 1, error on `x2.txt` | unchanged | `a` |

**Impact**: the help text for `-i` says "Ask for confirmation before applying
each change". For script outputs the answer is ignored and the old content is
unrecoverable. The `--jobs` path already does this correctly by staging and
publishing after the prompt.

**Fix**: stage script outputs whenever `interactive` is set, as `--jobs` does,
and treat them as pending work for the prompt. For failing runs, publish only
after every operand was prepared. GNU sed truncates `w` files at script start,
so decide and document whether the non-interactive default keeps that. With
dry-run, outputs were correctly left untouched.

#### 4. Medium: terminal control bytes reach the preview, history and errors

**Where**: `src/diff_formatter.rs:229-258` (change lines), `:179-185` (printed
lines), `:435-465` (history and dry-run header), `src/parser/errors.rs:44`,
`src/regex_error.rs:301`.

**Reproduced** with Script E on a file containing
`one\x1b[2K\r\x1b[31mFAKE\x1b[0m two`:

```
$ sedx --dry-run 's/two/TWO/' esc.txt | od -c
L   1   :       ~       o   n   e 033   [   2   K  \r 033   [   3   1   m   F   A   K   E 033   [   0   m       T   W   O
```

`--json` escapes the same bytes as `\u001b`, and `l` escapes them as GNU sed
does. Plain previews, `history`, and error messages do not.

**Impact**: `-i` asks the user to approve what the preview shows. A file can
erase its own diff line, overwrite the `L1: ~` prefix with a carriage return,
recolor text, or change the terminal title. GNU sed has no preview, so this
surface is SedX's own.

**Fix**: escape C0, DEL and ESC when formatting preview, history and error
lines, at least on the lines printed above the confirmation prompt. JSON
already correct. Regression: the file above must print `\x1b` visibly.

#### 7. Medium-Low: `r`/`R` filenames are split and trimmed

**Where**: `src/parser/mod.rs:431` (filename read to end of line only for
`w`/`W`, or for `r`/`R` when the address has a comma), `src/parser/io.rs:37`,
`:112` (`filename_part.trim()`).

**Reproduced** with Script R:

```
GNU sed -B 'r notes;w target.txt' in2.txt   -> prints a, creates no file
sedx    -B 'r notes;w target.txt' in2.txt   -> prints a, creates target.txt containing a
```

`r side;p` reads `side` and runs `p` where GNU reads a file named `side;p`.
`r side ` (trailing space) reads `side` where GNU reads `side `.

**Impact**: a script reviewed under GNU rules as "only reads files" writes a
file under sedx, and reads files GNU would not open. This is item 5 of
`review-deepseek.md`; it is still open on `main`. The project rule is that a
familiar script must not silently gain a different meaning.

**Fix**: read `r`/`R` filenames to the end of the physical line, as the commit
`86cf9de` did for `w`/`W`, without trimming. Regression: Script R must create
no file.

### Resource use

#### 5. Medium: stdin is buffered completely

**Where**: `src/main.rs:177-186` (`read_to_end`), `src/file_processor/in_memory.rs:742-749`
(second full copy as `String`), `:907-911` (one owned `String` per line),
`:49-57`, `:192`, `:799` (further copies per line and per output).

**Reproduced** with Script M on 300 MB in 28.6M lines:

| Tool | Time | Peak RSS |
|---|---|---|
| GNU sed | 11.0 s | 11.9 MB |
| sedx | 18.6 s | 4.0 GB |
| sedx `--streaming` | 18.3 s | 4.0 GB |

`yes | sedx 's/y/n/' | head -c 20` printed nothing and was killed at 6 s; GNU
sed printed immediately. In file mode with `--no-streaming`, 2.5M lines (5 MB)
peaked at 1.30 GB and 10M lines (20 MB) aborted under a 4 GB limit.

**Impact**: `tail -f log | sedx …` never produces output. Any pipeline or CI
job that feeds a large or untrusted stream through the default mode can
exhaust memory. Scripts with branching or file I/O always use this processor.

**Fix**: route stdin through `StreamProcessor::process_reader_to_writer` when
`can_use_streaming` is true. For the rest, keep one byte buffer and a table of
line offsets instead of per-line `String`s.

#### 8. Low: streaming preview cost per changed line

**Where**: `src/file_processor/streaming.rs:546-549` and `:720-730` (each
changed line serialized as JSON to a scratch file), `:586-595` (all records
read back), `src/main.rs:735-756` (all changes kept in a `Vec`).

**Reproduced**, 20 MB file of 10M lines, `--dry-run 's/a/b/'` (replaces the
first `a` on each line): 1.96 GB peak RSS, 6.35 s (GNU sed 0.56 s). An
unchanged file stays at 12 MB, so the cost is 196 bytes per changed line. A
2 MB file with 1M changed lines wrote 83 MB of temporary files next to the
input.

**Fix**: format each change into the report spool as it is found; the text
report only needs `context` lines of look-behind and look-ahead. See
`optimization-zcode.md`, item 3.

#### 6. Medium: quadratic regex error diagnostics

**Where**: `src/regex_error.rs:495` (`let rest: String = chars[i..].iter().collect();`
inside a loop over every character).

**Reproduced** with Script X, input `abc`, default mode (also `-E`):

| N | sedx | GNU sed |
|---|---|---|
| 25,000 | 0.28 s | 0.01 s |
| 100,000 | 4.56 s | 0.05 s |
| 200,000 | 18.21 s | 0.09 s |

Memory stays flat, so this is pure CPU. A 1 MB script projects to about two
minutes.

**Impact**: a script from an untrusted source stalls the tool in an error path.

**Fix**: test prefixes on the `chars` slice without collecting
(`chars[i..].starts_with(&['{', '0'])`), or take the position from the
`regex::Error` message. Regression: time Script X at N=200,000 under 1 s.

#### 9. Low: glibc regex compile grows without bound on stacked quantifiers

**Where**: `src/file_processor/common/locale_regex.c:9-32`.

**Reproduced** with Script N and 36 `+` signs, 2-byte input: GNU sed `-E`
reached 42.6 GB RSS in 21 s (killed); sedx `-E` reached a 6 GB address-space
cap in 1.9 s and then failed. This is the input saved by libFuzzer as
`fuzz/artifacts/execution/oom-2eccbdac…`.

**Impact**: a pattern of about 50 bytes exhausts memory. GNU sed behaves the
same because both use glibc's compiler, so this is inherited and GNU parity
argues for keeping it. This is a product choice: whether to reject a
quantifier that directly follows another quantifier before calling glibc.

**Fix if you choose to guard**: reject such patterns with a clear error and
record the deviation from GNU sed in the specification. Either way, add the
saved input as a known case.

#### 12. Low: scratch copies stay after a crash

**Where**: `src/batch_resources.rs:15-54` (`.sedx-rewrite-*` in the edited
file's directory), `src/file_processor/streaming.rs:546-549` (`.tmp*` in the
same directory). Only `.backup-*` staging directories in the store are cleaned
(`src/backup_manager.rs:947`).

**Reproduced**: 300 MB file, `sedx 's/a/b/'`, SIGKILL after 0.4 s. Left
behind: `.sedx-rewrite-SDPEN5` (288 MB, a full copy of the input),
`.tmp42Na7s` (66 MB), `.tmpYmdHXX`. A later sedx run did not remove them.

**Impact**: full copies of edited files remain in project directories after a
crash or power loss, are not covered by the scratch budget, and can be packed
into archives by accident.

**Fix**: at start, remove `.sedx-rewrite-*` and sedx-owned `.tmp*` files older
than the process start in directories being edited, after the same symlink
checks. Document the manual cleanup meanwhile.

### Local use and robustness

#### 10. Low: `/var/log/.sedx_test_write` follows symlinks

**Where**: `src/logger.rs:85-96` (`fs::write` to a fixed path), `:101-109`
(`config --log-path` always runs the probe), `:69-82`.

**Reproduced** in a private mount and user namespace with `/var/log` replaced
by a scratch directory and a symlink `.sedx_test_write -> victim.txt`:

```
$ sedx config --log-path
/var/log/sedx.log
victim.txt: "IMPORTANT DATA" -> ""
```

**Impact**: a user who can create files in `/var/log` (member of a group that
owns it) can make a privileged `sedx config --log-path`, or any run with
`debug = true`, truncate an arbitrary file. The probe also ignores
`SEDX_HOME`, so it touches the real `/var/log` from isolated runs.

**Fix**: test writability with `access(W_OK)` on the directory, or create the
log itself with `O_NOFOLLOW`. Remove the side effect from `--log-path`.

#### 11. Low: `sedx config` replaces a malformed config silently

**Where**: `src/config.rs:276-295`, `:224-235` (`fs::write`, not atomic),
`:160-171` (`create_dir_all`, follows symlinks; the loader at `:245-270` does
not).

**Reproduced**: a config with a custom `backup_dir` and `keep_days = 3` plus
one invalid line. `EDITOR=true sedx config` printed `Configuration validated
successfully.` and the file now holds the defaults. `load_config`'s own comment
says invalid configuration is reported "to prevent silent policy changes".

**Impact**: one typo moves backups to the default location and restores the
default retention, with no message.

**Fix**: report the parse error and keep the file. Make `config_file_path` use
`create_directory` and write through a temp file like the loader.

#### 14. Low: durability and file identity

**Where**: no `sync_all` outside `backup_manager.rs`; `src/file_processor/streaming.rs:112-129`
(`Replace` renames, `InPlace` truncates and copies).

**What**: the backup is synced before the edit, the rewritten file is never
synced before it replaces the input. The in-memory processor truncates the
input in place, so a crash or `ENOSPC` mid-copy leaves a partial file.

**Reproduced** with a hard-linked file `f1`/`f2`: `--streaming` gave `f1` a new
inode with one link and `f2` kept the old content (GNU `sed -i` behavior);
`--no-streaming` kept the inode and both names show the new content. The same
script has different file effects depending on the processor.

**Fix**: `sync_all` the rewritten temp file before the rename or truncation and
fsync the parent directory after. Prefer the rename strategy for both
processors, or document the difference.

#### 15. Low: check-then-use races on parent directories

**Where**: `src/path_policy.rs:55-86` (`lstat` of each component), `:184-191`
and `:482-504` (path-based open afterwards), `src/file_processor/in_memory/staged_outputs.rs:152-176`.

**What**: each parent component is checked with `symlink_metadata`, then the
full path is opened. Only the last component is protected at open time
(`O_NOFOLLOW`, `O_EXCL`). A concurrent replacement of a parent directory by a
symlink can redirect one open.

**Why Low**: the edit path re-opens the target at apply time and compares
device, inode and bytes with the snapshot (`streaming.rs:77-91`), and staged
outputs are created relative to a verified directory descriptor. The window
matters for the direct `w` path and for the rename in `apply_restore`, and the
attacker needs write access to a parent directory of the target.

**Fix**: on Linux, open with `openat2` and `RESOLVE_NO_SYMLINKS`, or walk
components by descriptor. `review-kimi.md` rates this Medium; I kept Low
because of the identity checks above.

#### 20. Info: smaller items

- Broken pipe: `seq 300000 | sedx p | head -n 1` prints `Error: Broken pipe
  (os error 32)` and exits 1; GNU sed exits 141 silently.
- `read_archive_metadata` (`src/backup_manager.rs:1343-1348`) and the config
  loader read whole files with no size limit. Part of finding 2's trust
  problem.
- `src/disk_space.rs` is unused and `max_disk_usage_percent` is never enforced;
  the only disk limits are `max_size_gb`, `available_space / 2` and the store
  inventory.
- `get_log_path` uses `dirs::home_dir()`, not `sedx_home()`; `/var/log/sedx.log`
  is created with default mode when writable.
- `backup_schedule.rs:238-249` writes the whole crontab to `crontab -` before
  reading its output, which can deadlock if the output exceeds the pipe.

### Automation

#### 16. Low: `--json` with a parse error prints nothing

**Where**: `src/main.rs:209-215` (error returned directly when `jobs.is_none()`).

**Reproduced**: `sedx --json 's/a/' ok.txt` gave 0 bytes on stdout and exit 1.
With `--jobs 1` it gave `{"expression":"s/a/","files":[]}`.

**Fix**: send this path through `report_empty_failure` too.

### Build, release and tooling

#### 17. Low: release pipeline

- `.github/workflows/ci.yml:31,34,40,111,114,117` and `release.yml:27-212`
  pin actions by tag (`actions/checkout@v4`, `dtolnay/rust-toolchain@stable`,
  `actions/upload-artifact@v5`); only `release-please.yml:20` uses a commit
  SHA. The release jobs hold `contents: write` and the crates.io token.
- `release.yml:36` installs cargo-dist with
  `curl … cargo-dist-installer.sh | sh`, with no checksum.
- `ci.yml` has no `permissions:` block; `release.yml` also triggers on
  `pull_request`.
- `Cargo.toml` has no `[profile.release]`: overflow checks are off, and PIE,
  RELRO and stack protector depend on the toolchain defaults (present in the
  local binary).

**Fix**: pin to SHAs with Dependabot; download cargo-dist with a pinned SHA256;
add `permissions: contents: read`; add `[profile.release]` with
`overflow-checks = true` and explicit LTO settings.

#### 18. Low: packaging recipes

- `contrib/homebrew/sedx.rb:9` ships `sha256 "PLACEHOLDER_SHA256"` at version
  0.2.6-alpha (project is 1.2.0).
- `contrib/arch/PKGBUILD:14` uses `sha256sums=('SKIP')`.
- `contrib/rpm/sedx.spec:35` and `contrib/snap/snapcraft.yaml:29-30` build
  without `--locked`.
- `completions/install.sh:40,73,108` copy `bash.sedx`, `zsh.sedx`, `fish.sedx`;
  the files are `sedx.bash`, `sedx.zsh`, `sedx.fish`. It uses `sudo` and appends
  to `~/.bashrc`/`~/.zshrc`.
- `tests/tools/benchmark.sh:7` uses the fixed path `/tmp/sedx_benchmarks`.
- `Makefile:125`: `make clean` deletes the tracked `completions/` directory.

#### 19. Low: fuzz harness writes into its working directory

**Where**: `fuzz/src/lib.rs:96-98` (the allowlist accepts any `Substitution`,
including one with the `w` flag), `fuzz/src/lib.rs:274-276`.

**Reproduced**: after a 150 s run, 146 files named by fuzzed scripts sat in
`fuzz/` (4.7 KB in total). One input, `s/a/b/w zzzz-probe`, created
`zzzz-probe` containing `b` in the current directory. The harness's own test
fails:

```
thread 'tests::execution_rejects_nested_side_effects_and_unbounded_cycles' panicked at src/lib.rs:275:13:
assertion failed: check_execution(...).is_none()
```

**Impact**: fuzzing can create or truncate files named by the fuzzer in
whatever directory it starts in, including tracked files under `fuzz/`.

**Fix**: reject `Substitution` whose `flags.write_filename.is_some()` in
`execution_allowed`. Commit `53a7fe9` added the flag after the allowlist was
written.

## What held up

- **Path policy**: refused a symlinked input, a symlinked parent, a `w` target
  that is a symlink or a read-only file (both modes), a FIFO, a device as `r`
  source, `w /dev/stdout`, a backup directory through a symlink, and a restore
  destination that had become a symlink. `--dry-run` left `w` targets untouched.
- **Backup IDs**: character allowlist, no traversal, rename with no-replace,
  store lock, journal and staged renames for restore. A tampered
  current-format archive was rejected.
- **Script language**: no `e` or `v` command, so no script can run a program.
  The only `Command::new` calls are the editor for `sedx config` and the
  scheduler registration, which passes values through the environment.
- **Regex denial of service at match time**: 13 classic backtracking patterns
  on 40- and 400-character lines completed in 1 to 7 ms on GNU sed and sedx in
  `-B`, `-E` and default mode, in `C` and `C.UTF-8`. Not a proof for all
  patterns.
- **Fuzzing**: parser target 54.6M executions with no crash, timeout or OOM;
  execution target 1.9M executions, no crash, one OOM (finding 9).
- **Parser**: nesting capped at 128 on every recursive path (200,000 `{`
  through `-f` rejected in 1 ms); numeric addresses saturate; a helper agent
  reported 4,000 random scripts with no panic.
- **Dependencies**: `cargo audit` clean; no git or path sources in
  `Cargo.lock`.
- **Unsafe code**: 34 uses; the C shim bounds its reads by length, asserts its
  64-byte buffer against `MB_CUR_MAX`, and `REG_STARTEND` keeps matching inside
  the buffer.

## Housekeeping

No tracked file was changed. I removed 147 scratch files that the fuzz harness
created under `fuzz/` (finding 19). The git-ignored fuzz corpus grew by 12,233
entries and gained the OOM artifact named in finding 9. The other untracked
reports (`review-deepseek.md`, `review-kimi.md`, `optimization-kimi.md`) were
not modified.

## Suggested order

1. Findings 1 and 3: small changes, direct data exposure and data loss.
2. Finding 2: store permission check and legacy archive policy.
3. Finding 4: escape control bytes before the prompt.
4. Findings 5, 6, 8: see `optimization-zcode.md` for measurements and design.
5. Finding 7: parser fix with a GNU differential regression.
6. The rest as independent follow-ups.
