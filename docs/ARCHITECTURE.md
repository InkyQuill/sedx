# SedX Architecture

SedX implements sed in Rust. See the [product goals](../README.md#product-direction) and the [current CLI specification](SPECIFICATION.md).

## Overview

GNU sed defines command behavior. The parser and both processors should agree with it for equivalent inputs and regex dialects. A mismatch is a compatibility gap even when both processors agree with each other.

Modern regex syntax belongs in dialect handling. File safety, disk budgets, previews and automation belong in the CLI, storage and reporting layers. Explain should describe the same parsed script that execution uses. Diagnostics should point back to the user's expression. These features must preserve the script language.

## High-Level Architecture

```
User Input (CLI)
       |
       v
+-------------+
|  cli.rs     |  Parse arguments, determine regex flavor
+-------------+
       |
       v
+-------------+
|  parser.rs  |  Convert sed expression to Command list
+-------------+
       |
       v
+------------------+
| Regex compilation|  Select the backend for the requested dialect
+------------------+
       |
       v
    +-------+-------+
    |               |
    v               v
+---------+    +-----------+
| In-Memory|    |Streaming  |
|Processor|    |Processor  |
+---------+    +-----------+
    |               |
    v               v
+----------------------------+
|  backup_manager.rs         |  Create/restore backups
+----------------------------+
       |
       v
+------------------+
| diff_formatter.rs|  Generate human-readable output
+------------------+
       |
       v
   User Output
```

## Regular expressions in scripts

The parser uses one boundary scanner for address and substitution patterns.
The scanner skips bracket expressions, including a leading literal closing
bracket and nested POSIX bracket elements. Replacement text is scanned
separately because brackets there are ordinary text.

GNU sed 4.10 reads bracket expressions and delimited fields in
`sed/compile.c` (`snarf_char_class` and `match_slash`), parses address modifiers
in `compile_address`, and expands GNU byte and control escapes in
`normalize_text`. `sed/regexp.c` selects regex syntax and matching flags in
`compile_regex_1`, normalizes the source before compiling it in
`compile_regex`, and searches with byte offsets in `match_regex`.

The parser removes delimiter quoting outside bracket expressions. In BRE
and ERE it leaves regex syntax and replacement references for
`file_processor/common/sed_regex.rs`. Preflight normalizes numeric and
control escapes and caches compiled patterns by source and modifiers.
Replacement normalization quotes generated ampersands and backslashes
before expanding references. The regex engine caches compiled patterns and tracks the last expression
actually searched for reuse by empty patterns. One CLI invocation shares
that history across input files and processor selection. Streaming lookahead
restores the incoming history before the output pass. Capture references in
explicit substitutions are checked during preflight. An address validates
the requested captures the first time a substitution reuses that occurrence.
Later reuse of a prepared expression expands a missing capture to empty text.
BRE and ERE field scanning rejects an unescaped newline in an address,
substitution pattern or replacement. The modern scanner retains its own
escape rules.

`SubstitutionEngine::matches_pattern` tests one regex address against
the current pattern space. It returns a fallible boolean. Processors
choose when to test the start and end and maintain their own range state.
The cycle model stores a BRE/ERE byte as one scalar of the same value.
This is reversible for every byte, including NUL, CR and invalid UTF-8.
Both backends receive the decoded byte slice. Captures index that slice.
Origin tracking converts edited byte spans back to storage offsets.
Only textual reports use lossy UTF-8 conversion.

On Linux with glibc the C shim selects GNU regex syntax, including
embedded NUL in patterns, and restores the previous syntax under a
compile lock. A thread-local locale follows the environment with C as
fallback. Searches use REG_STARTEND and retain the whole match and nine
capture spans. Replacement case changes use the same thread-local locale
for character decoding and conversion. GNU regex supports search backreferences, locale collation
and the longest match at the earliest start. The live differential suite
checks competing captures, invalid bytes and locale changes against
GNU sed 4.10. A C compiler is required for this target.

Other targets use Rust regex over byte slices. This keeps macOS and
Windows builds independent of GNU libc. The fallback uses Unicode rules
for UTF locales and byte rules otherwise. It lacks GNU collation and
search backreferences, requires valid UTF-8 in the normalized pattern
and uses the first successful alternative. Replacement case changes
currently cover ASCII. The default modern mode uses Rust regex on UTF-8
text. Explain has no CLI entry point in this revision.

## Core Modules

### cli.rs - Command-Line Interface

**Responsibilities:**
- Parse command-line arguments using `clap`
- Determine regex flavor (PCRE/ERE/BRE)
- Route to subcommands (execute/rollback/history/status/config/backup)

**Key Types:**
```rust
pub enum RegexFlavor {
    PCRE,  // Perl-Compatible (default)
    ERE,   // Extended (-E flag)
    BRE,   // Basic (-B flag)
}

pub enum Args {
    Execute { expression, files, dry_run, interactive, ... },
    Rollback { id },
    History,
    Status,
    // ... backup subcommands
}
```

### command.rs - Unified Command System

**Responsibilities:**
- Define the `Command` enum representing all sed operations
- Define the `Address` enum for all addressing modes
- Define `SubstitutionFlags` for substitution command options

**Key Commands:**
- `Substitution` - Text replacement with flags (g, i, nth)
- `Delete` - Delete lines in range
- `Print` - Print lines in range
- `Quit` / `QuitWithoutPrint` - Stop processing
- `Insert` / `Append` / `Change` - Add/modify lines
- `Group` - Command grouping with `{...}`
- `Hold` / `HoldAppend` / `Get` / `GetAppend` / `Exchange` - Hold space operations
- `Next` / `NextAppend` / `PrintFirstLine` / `DeleteFirstLine` - Multi-line pattern space
- `Label` / `Branch` / `Test` / `TestFalse` - Flow control (Phase 5)
- `ReadFile` / `WriteFile` / `ReadLine` / `WriteFirstLine` - File I/O (Phase 5)
- `PrintLineNumber` / `PrintFilename` / `ClearPatternSpace` - Additional commands (Phase 5)

**Address Types:**
- `LineNumber(usize)` - Specific line (1-indexed)
- `Pattern(String)` - Regex pattern match
- `FirstLine` - Special address "0"
- `LastLine` - Special address "$"
- `Negated(Box<Address>)` - Inverted match with "!"
- `Offset` and `NextMultiple` - Range endpoints counted from the opening visit (`+N` and `~N`)
- `Step { start, step }` - Stepping (e.g., `1~2` for every 2nd line)

Both processors flatten command visits and use the same address transition
logic in `file_processor/common.rs`. Each command occurrence has its own range
state. Group selection skips its body as a unit, and a branch can jump to a
label inside a group. The result of the current visit determines whether
`c` emits replacement text.

### src/parser/ - Expression Parsing

The parser turns scripts into commands and addresses, retaining BRE and
ERE search syntax until preflight. The default mode supports Rust capture
references. See [Regular expressions in scripts](#regular-expressions-in-scripts).

### Streaming Capability Checks

**Responsibilities:**
- Determine if a command set can execute in streaming mode
- Identify commands requiring full file buffering

This logic currently lives in the binary routing layer rather than a separate
`capability.rs` module.

**Examples that require in-memory processing:**
- Flow control commands (`b`, `t`, `T`)
- File I/O commands (`r`, `w`, `R`, `W`)

**Streamable Ranges:**
- Line-to-line: `1,10`
- Pattern-to-pattern: `/start/,/end/`
- Mixed: `/start/,10` or `5,/end/`
- Relative: `/start/,+5`
- Stepping: `1~2`

### file_processor.rs - File Processing

**Dual Architecture:**

#### In-Memory Mode (FileProcessor)

Used when requested, when streaming is unsupported, or below the size threshold when streaming is not otherwise requested:
- Loads entire file into `Vec<String>`
- Handles commands that require in-memory processing
- Generates full diff with context
- Two processing modes:
  - **Batch-based**: Apply all commands to all lines at once (faster)
  - **Cycle-based**: Process each line through command cycle (GNU sed compatible)

**CycleState Structure:**
```rust
struct CycleState {
    pattern_space: String,       // Current line(s) being processed
    hold_space: String,          // Secondary buffer
    line_num: usize,             // Current line number
    deleted: bool,               // Line marked for deletion
    side_effects: Vec<String>,   // Output from p/P commands
    file_reads: Vec<String>,     // Output from r/R commands
    stdout_outputs: Vec<String>, // Output from =/F commands
    current_filename: String,    // For F command
    line_iter: LineIterator,     // For n/N lookahead
    substitution_made: bool,     // For t/T commands
}
```

#### Streaming Mode (StreamProcessor)

For streamable scripts selected by the CLI, configuration or size threshold:
- Avoids loading the entire input up front
- Line-by-line processing with `BufReader`
- Sliding window diff context (VecDeque)

**Streaming State:**
```rust
pub struct StreamProcessor {
    commands: Vec<Command>,
    hold_space: String,
    current_line: usize,
    context_buffer: VecDeque<(usize, String, ChangeType)>,  // Sliding window
    context_size: usize,                                     // Default: 2
    pattern_range_states: HashMap<(String, String), PatternRangeState>,
    mixed_range_states: HashMap<MixedRangeKey, MixedRangeState>,
    dry_run: bool,
}
```

**Pattern Range State Machine:**
```rust
enum PatternRangeState {
    LookingForStart,                  // Before /start/ matches
    InRange,                          // Between /start/ and /end/
    WaitingForLineNumber { ... },     // For /start/,10
    CountingRelativeLines { ... },    // For /start/,+5
}
```

**Atomic File Writes:**
```rust
let temp_file = NamedTempFile::new_in(parent_dir)?;
// Write to temp file
temp_file.persist(file_path)?;  // Atomic rename (POSIX)
```

### backup_manager.rs - Backup System

**Directory Structure:**
```
~/.sedx/backups/
├── 20250125-120000000-00abc123/
│   ├── operation.json    # Metadata (expression, timestamp, files)
│   └── payloads/
│       ├── file-0.zst    # Original bytes, zstd level 1
│       └── file-1.zst
├── 20250125-130000000-00def456/
│   └── ...
```

**Backup lifecycle**

1. Both processors save the source bytes and prepare the rewrite.
2. With the store locked, SedX streams the original snapshot to independent zstd payloads, verifies size and checksums, and writes version 2 metadata.
3. SedX publishes the complete archive atomically and verifies the input set again before applying the first rewrite.
4. The edit retains the lock through its final rewrite and automatic pruning.

**Rollback**

1. Validate metadata, archive membership and target paths.
2. Record the restore ID and transaction token. Use the token to identify temporary files beside each target.
3. Decode and validate the full operation before recording readiness. A crash before readiness leaves originals untouched and the next mutating store operation cleans the staged files and abandoned temporary journal records under the store lock.
4. Record the expected contents and permissions of each target before and after the restore. An atomic replacement consumes its staged file, so recovery checks pending targets against their previous state and completed targets against their restored state. Require read and write access to pending targets, and compare their checksums. On Unix, compare file identity and timestamps and account for link count changes confirmed by the journal. A conflict stops recovery before it replaces any remaining targets. Retire the snapshot after all targets are restored, then clear the journal.

**Backup Metadata:**
```rust
pub struct BackupMetadata {
    pub id: String,
    pub format_version: u32,
    pub timestamp: jiff::Timestamp,
    pub expression: String,
    pub files: Vec<FileBackup>,
}

pub struct FileBackup {
    pub original_path: PathBuf,
    pub backup_path: PathBuf,
}
```

See [temporary disk and backup budgets](BATCH_RESOURCES.md#how-the-limits-are-calculated) and [apply and interruption](SPECIFICATION.md#apply-and-interruption).

### config.rs - Configuration Management

**Config File Location:** `~/.sedx/config.toml`

**Structure:**
```toml
[backup]
max_size_gb = 2                  # Total backup budget in decimal GB
keep_days = 7
keep_operations = 50
backup_dir = "/custom/path"      # Optional custom location

[compatibility]
mode = "pcre"                    # Default regex flavor
show_warnings = true             # Show compatibility warnings

[processing]
context_lines = 2                # Diff context (max: 10)
max_memory_mb = 100              # Streaming threshold and buffered stdin limit
streaming = true                 # Request streaming even below the threshold
```

### diff_formatter.rs - Output Formatting

**Responsibilities:**
- Format human-readable diffs with color
- Display operation history
- Format dry-run headers

**Change Types:**
- `Modified` (yellow) - Line content changed
- `Added` (green) - New line inserted
- `Deleted` (red) - Line removed
- `Unchanged` (default) - Context line

## Data Flow

### Expression Execution Flow

```
1. CLI Parsing
   sedx 's/foo/bar/g' file.txt
   -> Args::Execute { expression: "s/foo/bar/g", files: ["file.txt"], ... }

2. Expression Parsing
   parser.parse("s/foo/bar/g")
   -> vec![Command::Substitution { pattern: "foo", replacement: "bar", ... }]

3. Regex Compilation
   For PCRE: "foo" -> Regex::new("foo")
   For BRE: "\(foo\)" -> convert to "(foo)" -> Regex::new("(foo)")

4. File Processing Decision
   File size: 50 MiB, below the 100 MiB threshold
   Commands are streamable and processing.streaming = true
   -> Use streaming mode

5. Apply Commands
   For each line:
   - Check if line is in range
   - Apply substitution if matches pattern
   - Collect changes

6. Generate Diff
   changes = [LineChange { line_number: 5, change_type: Modified, ... }]

7. Format Output
   Print colored diff showing changes with context
```

### Backup Creation Flow

```
1. Pre-Processing Check
   Can commands modify files?
   -> commands_can_modify_files() returns true

2. Disk Space Check
   Total file size: 150MB
   Free disk space: 500GB
   Usage: 0.03% < 60% threshold
   -> OK to proceed

3. Create Staging Directory
   ~/.sedx/backups/.backup-<random>/

4. Compress Files
   Stream the original content to the staging directory's payloads/file-0.zst

5. Write Metadata
   operation.json: { id: "...", format_version: 2, timestamp: "...", expression: "...", files: [...] }

6. Publish Backup, Apply Changes, and Prune Old Backups
   Publish the validated archive, apply prepared rewrites and enforce the retention limits

7. Display Result
   "Backup created: 20250125-143022000-a1b2c3d4"
   "Rollback with: sedx rollback 20250125-143022000-a1b2c3d4"
```

## Regex System

### Flavor Comparison

| Feature | PCRE (default) | ERE (-E) | BRE (-B) |
|---------|----------------|----------|----------|
| Grouping | `(foo\|bar)` | `(foo\|bar)` | `\(foo\|bar\)` |
| Repetition | `+`, `?`, `{n,m}` | `+`, `?`, `{n,m}` | `\+`, `\?`, `\{n,m\}` |
| Alternation | `a\|b\|c` | `a\|b\|c` | `a\|b\|c` (escaped) |
| Backreferences (pattern) | Unsupported | Linux glibc | Linux glibc |
| Capture references (replacement) | `$1`, `$2` | `\1`, `\2` | `\1`, `\2` |

The internal name `PCRE` denotes the default PCRE-style syntax. Rust's regex engine does not provide full PCRE support. See [regex migration](MIGRATION_GUIDE.md#regex-syntax).

**Conversion Examples:**
```bash
# BRE mode
sedx -B 's/\(foo\)\(bar\)/\2\1/' file.txt

# ERE mode
sedx -E 's/(foo)(bar)/\2\1/' file.txt

# PCRE mode (default)
sedx 's/(foo)(bar)/$2$1/' file.txt
# Already PCRE format
```

## Streaming Architecture

### Memory Efficiency

**In-Memory Mode:**
- Memory: O(n) where n = file size
- Decoded lines, transformed output and diff data add overhead.

**Streaming Mode:**
- Memory depends on line length, pattern and hold space, context and retained output. Scripts can accumulate text across cycles.
- Profile the actual script and reporting mode. The selection threshold does not cap memory use.

### Streaming Implementation

**Chunk-based approach (completed chunks 1-11):**
1. Basic streaming infrastructure (BufReader/BufWriter, temp files)
2. Substitution command with flags
3. Delete and Print commands
4-5. Insert, Append, Change, Quit commands
6. Simple diff generation
7. Sliding window diff with context
8. Pattern ranges with state machine
9. Hold space operations
10. Command grouping with ranges
11. Flow control, File I/O, additional commands

**State Tracking:**
- Pattern ranges use `HashMap<(String, String), PatternRangeState>`
- Mixed ranges use `HashMap<MixedRangeKey, MixedRangeState>`
- Each command tracks its own range state independently

**Sliding Window Diff:**
```rust
// Before change: accumulate context lines
context_buffer.push_back((line_num, line, Unchanged));

// On change: flush buffer + add changed line
flush_buffer_to_changes(changes);
changes.push(LineChange { ...Modified... });

// After change: read next N lines for context
for _ in 0..context_size {
    read_next_line_as_context();
}
```

## Cycle-Based Processing

GNU sed processes each line through a "cycle" - running all commands for that line before moving to the next. SedX implements this for compatibility with flow control and hold space operations.

**Cycle Flow:**
```
For each input line:
1. Read line into pattern_space
2. Reset substitution_made = false
3. Set program_counter = 0
4. While program_counter < commands.len():
   a. Execute command at program_counter
   b. Handle CycleResult:
      - Continue -> program_counter += 1
      - DeleteLine -> break (skip output)
      - RestartCycle -> program_counter = 0
      - Branch(idx) -> program_counter = idx
      - Quit(code) -> exit processing
5. Output pattern_space (unless deleted or -n flag)
6. Read next line
```

**Flow Control Commands:**
- `:label` - Define branch target (no-op in execution)
- `b [label]` - Unconditional branch to label (or end if no label)
- `t [label]` - Branch if substitution_made is true, then reset flag
- `T [label]` - Branch if substitution_made is false

## Testing Strategy

### Unit Tests
- Located in each module's `#[cfg(test)]` section
- Test parsing, address resolution, conversion logic
- Run with `cargo test`

### Integration Tests
- Rust integration-test binaries under `tests/`
- Run with `cargo test` (included automatically)

**Test Binaries:**
- `command_coverage` - Core sed command coverage
- `diff_output` - Diff formatting
- `pipeline` - stdin/stdout pipeline mode
- `atomic_writes` - Atomic write and permission preservation
- `backup_rollback` - Backup and rollback functionality
- `streaming` - Large file streaming
- `regex_flavors` - PCRE/ERE/BRE regex modes
- `errors` - Error handling and edge cases

### Memory Profiling
```bash
# Test with large file
/usr/bin/time -v ./target/release/sedx --streaming --dry-run 's/foo/bar/g' large_file.txt
```

## Performance Considerations

1. **Streaming Threshold**: The default threshold is 100 MiB. By default `processing.streaming = true` requests streaming for compatible scripts even below it.
2. **Regex Compilation**: Patterns compiled once, reused for all lines
3. **Atomic Writes**: Uses `tempfile` crate for safe file updates
4. **Backup Overhead**: File copies add O(n) time but enable rollback
5. **Context Size**: Larger context uses more memory in streaming mode

## Future Directions

1. **Parallel preparation**: The [evaluation](PARALLEL_PREPARATION.md) supports
   an opt-in follow-up for independent files, with ordered serial apply and
   whole-operation resource bounds. The CLI currently processes files sequentially.
2. **Backup Performance and Retention**: See the [backup evaluation](backup-evaluation/README.md) for measurements and design options.
3. **Integrations**: Evaluate external workflows using stdin, stdout, scripts and JSON. Keep the GNU sed command language intact.

## References

- GNU sed manual: https://www.gnu.org/software/sed/manual/
- PCRE syntax: https://www.pcre.org/current/doc/html/pcre2syntax.html
- Rust regex crate: https://docs.rs/regex/
