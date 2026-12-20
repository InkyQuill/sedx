use crate::terminal_text::visible;
use anyhow::{Context, Result};
use clap::{CommandFactory, FromArgMatches, Parser, Subcommand};
use std::ops::Range;

const LONG_VERSION: &str = concat!(
    env!("CARGO_PKG_VERSION"),
    "

Copyright (c) 2025 InkyQuill
License: MIT
Source: https://github.com/InkyQuill/sedx
Rust Edition: 2024"
);

#[derive(Parser)]
#[command(name = "sedx")]
#[command(about = "Sed-style file editing with previews and recoverable backups")]
#[command(
    long_about = "SedX is a modern replacement for GNU sed written in Rust.

With file arguments, sedx edits changed inputs and saves backups by default.
Use --dry-run to preview changes or --interactive to confirm the prepared edit.

FEATURES:
  • Automatic backups for changed input files by default
  • Dry-run mode to preview changes
  • Easy rollback with one command
  • Colored diff output
  • PCRE (modern regex) by default
  • Optional BRE/ERE mode for GNU sed compatibility
  • ~90% GNU sed compatibility

REGEX MODES:
  PCRE (default) - Modern Perl-compatible regex
  -E, --ere      - Extended Regular Expressions (like sed -E)
  -B, --bre      - Basic Regular Expressions (like GNU sed)

STDIN/STDOUT:
  When no files are specified, sedx reads from stdin and writes to stdout.
  This makes it compatible with pipelines like: cat file.txt | sedx 's/foo/bar/'

  Stdin filtering creates no input backups or file diffs.

EXAMPLES:
  sedx 's/foo/bar/g' file.txt              Replace all occurrences
  sedx 's/foo/bar/w matched.txt' file.txt Save each successful substitution to matched.txt
  cat file.txt | sedx 's/foo/bar/g'        Read from stdin, write to stdout
  echo 'test' | sedx 's/test/TEST/'        Pipe input
  sedx 's/(foo|baz)/bar/g' file.txt        PCRE: alternation (default)
  sedx -E 's/(foo|baz)/bar/g' file.txt     ERE: alternation
  sedx -B 's/\\(foo\\|baz\\)/bar/g' file.txt BRE: escaped metacharacters
  sedx '/error/s/test/fix/' file.txt       Only in lines matching 'error'
  sedx 'y/abc/ABC/' file.txt              Translate characters
  sedx '5,10d' file.txt                    Delete lines 5-10
  sedx '5c new text' file.txt             Replace the fifth line
  sedx '1i heading' file.txt             Insert text before the first line
  sedx '$a footer' file.txt              Append text after the last line
  sedx '{s/a/A/g; s/b/B/g}' file.txt      Multiple commands
  sedx rollback                         Restore the most recent backup"
)]
#[command(version = env!("CARGO_PKG_VERSION"))]
#[command(long_version = LONG_VERSION)]
#[command(propagate_version = true)]
struct Cli {
    /// Sed expression to execute (e.g., 's/old/new/g', '10d', '1,5p')
    #[arg(value_name = "EXPRESSION")]
    expression: Option<String>,

    /// Add an expression (can be used multiple times)
    #[arg(short = 'e', long = "expression", value_name = "EXPR")]
    #[arg(
        help = "Add a sed expression (can be specified multiple times)\nExpressions and script files are applied in argument order\nExample: sedx -e 's/foo/bar/' -e 's/baz/qux/' file.txt"
    )]
    expressions: Vec<String>,

    /// Read script from file
    #[arg(short = 'f', long = "file", value_name = "SCRIPT_FILE")]
    #[arg(
        help = "Read a sed script file (can be specified multiple times)\nExpressions and script files are applied in argument order\nSupports shebang: #!/usr/bin/sedx -f\nExample: sedx -f script.sed file.txt"
    )]
    script_files: Vec<String>,

    /// Files to process. Missing inputs are skipped and cause exit status 2
    #[arg(value_name = "FILE")]
    files: Vec<String>,

    /// Dry run mode (preview changes without applying)
    #[arg(short = 'd', long, alias = "dry-run")]
    #[arg(help = "Preview changes without modifying files.")]
    dry_run: bool,

    /// Interactive mode (ask before applying changes)
    #[arg(short = 'i', long)]
    #[arg(help = "Ask once before editing input files or writing script output files.")]
    interactive: bool,

    /// Number of context lines to show (default: 2)
    #[arg(long, value_name = "NUM")]
    #[arg(
        help = "Number of context lines to show around changes\nUse 0 to show only changed lines (equivalent to --no-context)"
    )]
    context: Option<usize>,

    /// Suppress default pattern-space output
    #[arg(short = 'n', long = "quiet", alias = "silent")]
    #[arg(
        help = "Suppress default pattern-space output\nIn file mode, pattern-space prints select text to save"
    )]
    quiet: bool,

    /// Set the default width of the l command (default: 70, 0 disables wrapping)
    #[arg(
        short = 'l',
        long = "line-length",
        value_name = "N",
        allow_hyphen_values = true
    )]
    line_length: Vec<String>,

    /// No context (show only changed lines)
    #[arg(long = "no-context", alias = "nc")]
    #[arg(help = "Show only changed lines without context\nEquivalent to --context=0")]
    no_context: bool,

    /// Request streaming for compatible file operations
    #[arg(long, alias = "force-streaming")]
    #[arg(
        help = "Request streaming for compatible files regardless of size\nStdin, branching and script file I/O use in-memory processing"
    )]
    streaming: bool,

    /// Disable streaming mode
    #[arg(long = "no-streaming")]
    #[arg(help = "Disable auto-detection and force in-memory processing")]
    no_streaming: bool,

    /// Prepare independent files concurrently, up to N workers (a positive integer)
    #[arg(long, value_name = "N", allow_negative_numbers = true)]
    jobs: Option<std::num::NonZeroUsize>,

    /// Use Basic Regular Expressions (BRE) - GNU sed compatible
    #[arg(short = 'B', long, conflicts_with = "ere")]
    #[arg(
        help = "Use Basic Regular Expressions (BRE)\nLike GNU sed: \\( \\), \\{ \\}, \\+, \\?, \\|"
    )]
    bre: bool,

    /// Use Extended Regular Expressions (ERE)
    #[arg(short = 'E', long, conflicts_with = "bre")]
    #[arg(help = "Use Extended Regular Expressions (ERE)\nLike sed -E: ( ), { }, +, ?, |")]
    ere: bool,

    /// Skip backup creation (requires --force)
    #[arg(long = "no-backup", requires = "force")]
    #[arg(
        help = "Skip creating a backup (requires --force)\n⚠️  USE WITH CAUTION: Changes cannot be undone!\nRecommended only for files under version control"
    )]
    no_backup: bool,

    /// Force dangerous operations (use with --no-backup)
    #[arg(long = "force", requires = "no_backup")]
    #[arg(
        help = "Force dangerous operations (required for --no-backup)\nConfirms you understand the risks"
    )]
    force: bool,

    /// Custom backup directory
    #[arg(long, global = true, value_name = "DIR")]
    #[arg(
        help = "Use custom directory for backups\nDefault: ~/.sedx/backups/\nUseful when backup partition is full"
    )]
    backup_dir: Option<String>,

    /// Emit machine-readable JSON diff output
    #[arg(long = "json")]
    #[arg(help = "Emit dry-run/apply diff output as JSON for scripts and CI pipelines")]
    json: bool,

    /// Subcommands
    #[command(subcommand)]
    command: Option<Commands>,
}

#[derive(Subcommand)]
enum Commands {
    /// Rollback a previous operation
    #[command(long_about = "Restore files from a backup.

Without an ID, restores the most recent backup.
For a specific backup, use its ID from the edit report or 'sedx backup list'.

EXAMPLES:
  sedx rollback                    Restore the most recent backup
  sedx rollback ID                 Replace ID with the backup ID")]
    Rollback {
        /// Backup ID to rollback (optional, defaults to last operation)
        #[arg(value_name = "ID")]
        id: Option<String>,
        /// Allow restoring an older unbound archive by full ID after verifying its provenance
        #[arg(long, requires = "id")]
        allow_legacy: bool,
    },

    /// Show operation history
    #[command(long_about = "Display a log of all sedx operations.

Shows timestamp, expression, files affected, and backup location for each operation.
The most recent operations appear first.

EXAMPLES:
  sedx history                    Show all operations
  sedx history | head -10         Show last 10 operations")]
    History,

    /// Show current backup status
    #[command(long_about = "Display backup directory location and disk usage.

Shows information about where backups are stored and how much disk space they use.
This helps with backup management and cleanup.

EXAMPLES:
  sedx status                     Show backup status")]
    Status,

    /// Manage backups
    #[command(long_about = "Manage SedX backups.

Provides subcommands for listing, restoring, removing, pruning, and scheduling backups.

EXAMPLES:
  sedx backup list                 List all backups
  sedx backup show <id>            Show backup details
  sedx backup restore <id>         Restore from backup
  sedx backup remove <id>          Remove a backup
  sedx backup prune --keep=5       Keep only 5 most recent backups
  sedx backup prune --keep-days=7  Keep only backups from last 7 days")]
    Backup {
        #[command(subcommand)]
        action: BackupAction,
    },

    /// Edit configuration file
    #[command(long_about = "Open configuration file in text editor.

Opens the SedX configuration file (~/.sedx/config.toml) in your default editor.
If the file doesn't exist, a default one will be created.

After saving and exiting, the configuration will be validated.
If there are any errors, they will be displayed and the file will not be updated.

CONFIGURATION OPTIONS:
  [backup]
    max_size_gb = 2              # Total snapshot size in decimal GB
    keep_days = 7                 # Maximum snapshot age
    keep_operations = 50          # Maximum snapshot count
    backup_dir = \"/path\"         # Custom backup directory (optional)

  [compatibility]
    mode = \"pcre\"                # Regex mode: pcre, ere, or bre
    show_warnings = true          # Show incompatibility warnings

  [processing]
    context_lines = 2             # Context lines to show (max 10)
    max_memory_mb = 100           # File size threshold for streaming (MiB)
    streaming = true              # Request streaming even below the size threshold
    debug = false                 # Enable debug logging

EXAMPLES:
  sedx config                     Edit configuration
  sedx config --show              Show current configuration
  sedx config --log-path          Show log file location without creating it")]
    Config {
        /// Show current configuration without editing
        #[arg(long = "show")]
        show: bool,

        /// Show log file path without creating it
        #[arg(long = "log-path")]
        log_path: bool,
    },
}

#[derive(Subcommand, Debug)]
pub enum BackupAction {
    /// List all backups
    #[command(long_about = "List all backups with details.

Shows backup ID, timestamp, expression, and files for each backup.
Most recent backups appear first.

OPTIONS:
  -v, --verbose    Show more details (file paths, sizes)

EXAMPLES:
  sedx backup list               List all backups
  sedx backup list -v            List with verbose output")]
    List {
        /// Show more details (file paths, sizes)
        #[arg(short, long)]
        verbose: bool,
    },

    /// Show backup details
    #[command(long_about = "Show detailed information about a specific backup.

Displays the full metadata for a backup including expression, timestamp,
and all files that were backed up.
Use a full ID or a unique prefix. Use sedx backup list to see full IDs.

EXAMPLES:
  sedx backup show 20250110-120000-abc123    Show specific backup")]
    Show {
        /// Full backup ID or unique prefix
        #[arg(value_name = "ID")]
        id: String,
    },

    /// Restore from a backup
    #[command(long_about = "Restore files from a backup.

Restores all files to their state at the time of the backup.
The backup is removed after successful restore.

EXAMPLES:
  sedx backup restore 20250110-120000-abc123    Restore from backup")]
    Restore {
        /// Backup ID
        #[arg(value_name = "ID")]
        id: String,
        /// Allow restoring an older unbound archive by full ID after verifying its provenance
        #[arg(long)]
        allow_legacy: bool,
    },

    /// Remove a backup
    #[command(long_about = "Remove a specific backup.

Permanently deletes a backup and frees disk space.
Use with caution - this cannot be undone.
Use a full ID or a unique prefix. Use sedx backup list to see full IDs.

EXAMPLES:
  sedx backup remove 20250110-120000-abc123    Remove backup")]
    Remove {
        /// Full backup ID or unique prefix
        #[arg(value_name = "ID")]
        id: String,

        /// Skip confirmation prompt
        #[arg(short, long)]
        force: bool,
    },

    /// Show storage usage, retention limits, and cleanup scheduling
    Status,
    /// Manage scheduled daily backup cleanup
    Schedule {
        #[command(subcommand)]
        action: ScheduleAction,
    },
    #[command(hide = true)]
    Maintenance {
        #[arg(long)]
        state_dir: std::path::PathBuf,
    },

    /// Delete old backups without confirmation
    #[command(long_about = "Delete old backups immediately without confirmation.

Without options this applies the configured age, size, and count limits.
Explicit options retain their original behavior.

OPTIONS:
  --keep=N         Keep only N most recent backups
  --keep-days=N    Keep only backups from last N days

EXAMPLES:
  sedx backup prune --keep=5                 Delete all but the 5 most recent backups
  sedx backup prune --keep-days=7            Delete backups older than 7 days
  sedx backup prune --keep=5 --force         Same as --keep=5 (--force has no effect)")]
    Prune {
        /// Number of recent backups to keep
        #[arg(long, value_name = "N")]
        keep: Option<usize>,

        /// Keep backups from last N days
        #[arg(long, value_name = "N")]
        keep_days: Option<usize>,

        /// Accepted for compatibility; has no effect
        #[arg(short, long)]
        force: bool,
    },
}

#[derive(Subcommand, Debug)]
pub enum ScheduleAction {
    /// Register or update daily cleanup for this backup directory
    Enable,
    /// Remove daily cleanup for this backup directory
    Disable,
    /// Show the registration and available scheduler information
    Status,
}

enum ScriptSource {
    Expression(String),
    File(String),
}

#[derive(Debug)]
pub(crate) struct FileJsonScriptReadError {
    #[allow(dead_code, reason = "read by the CLI binary")]
    pub(crate) expression: String,
}

impl std::fmt::Display for FileJsonScriptReadError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("Cannot load complete script")
    }
}

fn exit_cli_error(mut error: clap::Error) -> ! {
    use clap::error::ContextValue;

    let fields: Vec<_> = error
        .context()
        .filter_map(|(kind, value)| {
            let rendered = match value {
                ContextValue::String(value) => ContextValue::String(visible(value).into_owned()),
                ContextValue::Strings(values) => ContextValue::Strings(
                    values
                        .iter()
                        .map(|value| visible(value).into_owned())
                        .collect(),
                ),
                _ => return None,
            };
            Some((kind, rendered))
        })
        .collect();
    for (kind, rendered) in fields {
        error.insert(kind, rendered);
    }
    error.exit()
}

pub fn parse_args() -> Result<Args> {
    let mut matches = Cli::command()
        .try_get_matches()
        .unwrap_or_else(|error| exit_cli_error(error));
    let expression_indices: Vec<_> = matches
        .indices_of("expressions")
        .into_iter()
        .flatten()
        .collect();
    let file_indices: Vec<_> = matches
        .indices_of("script_files")
        .into_iter()
        .flatten()
        .collect();
    let cli = Cli::from_arg_matches_mut(&mut matches).unwrap_or_else(|error| exit_cli_error(error));

    match cli.command {
        Some(Commands::Rollback { id, allow_legacy }) => Ok(Args::Rollback {
            id,
            allow_legacy,
            backup_dir: cli.backup_dir,
        }),
        Some(Commands::History) => Ok(Args::History {
            backup_dir: cli.backup_dir,
        }),
        Some(Commands::Status) => Ok(Args::Status {
            backup_dir: cli.backup_dir,
        }),
        Some(Commands::Config { show, log_path }) => Ok(Args::Config { show, log_path }),
        Some(Commands::Backup { action }) => Ok(Args::Backup {
            action,
            backup_dir: cli.backup_dir,
        }),
        None => {
            let mut sources: Vec<_> = expression_indices
                .into_iter()
                .zip(cli.expressions.into_iter().map(ScriptSource::Expression))
                .chain(
                    file_indices
                        .into_iter()
                        .zip(cli.script_files.into_iter().map(ScriptSource::File)),
                )
                .collect();
            sources.sort_unstable_by_key(|(index, _)| *index);

            let mut script_file_ranges = Vec::new();
            let mut script_boundaries = Vec::new();
            let (expression, files) = if sources.is_empty() {
                let expression = cli.expression
                    .context("Missing sed expression. Usage: sedx 's/old/new/g' file.txt or sedx -f script.sed file.txt")?;
                (expression, cli.files)
            } else {
                let mut expression = String::new();
                // With -e or -f, the first positional argument is the first input file.
                let file_json = cli.json && cli.expression.is_some();
                for (index, (_, source)) in sources.into_iter().enumerate() {
                    let (fragment, from_file) = match source {
                        ScriptSource::Expression(fragment) => (fragment, false),
                        ScriptSource::File(path) => {
                            let fragment = std::fs::read_to_string(&path).with_context(|| {
                                format!("Failed to read script file: {}", visible(&path))
                            });
                            match fragment {
                                Ok(fragment) => (fragment, true),
                                Err(error) if file_json => {
                                    return Err(
                                        error.context(FileJsonScriptReadError { expression })
                                    );
                                }
                                Err(error) => return Err(error),
                            }
                        }
                    };
                    if index != 0 {
                        script_boundaries.push(expression.len());
                        expression.push('\n');
                    }
                    let start = expression.len();
                    expression.push_str(&fragment);
                    if from_file && !fragment.is_empty() {
                        script_file_ranges.push(start..expression.len());
                    }
                }
                (
                    expression,
                    cli.expression.into_iter().chain(cli.files).collect(),
                )
            };

            // Note: Empty files vector means read from stdin (like sed)

            // Determine context size
            let context = if cli.no_context {
                0
            } else {
                cli.context.unwrap_or(2)
            };

            // Determine streaming mode (auto-detect at 100MB)
            let streaming = if cli.no_streaming {
                false // Explicitly disabled
            } else if cli.streaming {
                true // Explicitly enabled
            } else {
                false // Auto-detect (will check file size in main.rs)
            };

            // Determine regex flavor
            let regex_flavor = if cli.bre {
                RegexFlavor::BRE
            } else if cli.ere {
                RegexFlavor::ERE
            } else {
                RegexFlavor::PCRE // Default
            };

            Ok(Args::Execute {
                expression,
                script_file_ranges,
                script_boundaries,
                files,
                dry_run: cli.dry_run,
                interactive: cli.interactive,
                context,
                streaming,
                no_streaming: cli.no_streaming,
                jobs: cli.jobs,
                regex_flavor,
                no_backup: cli.no_backup,
                backup_dir: cli.backup_dir,
                quiet: cli.quiet,
                list_width: cli
                    .line_length
                    .last()
                    .map_or(crate::parser::DEFAULT_LIST_WIDTH, |value| {
                        parse_line_length(value)
                    }),
                json: cli.json,
            })
        }
    }
}

// GNU sed parses a signed decimal prefix with strtoimax before using
// the result as an unsigned width.
fn parse_line_length(value: &str) -> usize {
    // C isspace includes vertical tab, which Rust's ASCII predicate omits.
    let value = value.trim_start_matches(|ch| matches!(ch, ' ' | '\t'..='\r'));
    let digits = value.strip_prefix(['+', '-']).unwrap_or(value);
    let tail = digits.trim_start_matches(|ch: char| ch.is_ascii_digit());
    if digits.len() == tail.len() {
        return 0;
    }
    let limit = if value.starts_with('-') {
        i64::MIN
    } else {
        i64::MAX
    };
    let width = value[..value.len() - tail.len()]
        .parse::<i64>()
        .unwrap_or(limit);
    usize::try_from(width as u64).unwrap_or(usize::MAX)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[allow(non_snake_case)] // BRE, ERE, and PCRE are well-known acronyms
#[allow(clippy::upper_case_acronyms)] // These are industry-standard acronyms
pub enum RegexFlavor {
    /// Basic Regular Expressions (GNU sed compatible)
    BRE,
    /// Extended Regular Expressions (sed -E compatible)
    ERE,
    /// Perl-Compatible Regular Expressions (modern, default)
    PCRE,
}

#[derive(Debug)]
pub enum Args {
    Execute {
        expression: String,
        #[allow(dead_code, reason = "retained for library callers")]
        script_file_ranges: Vec<Range<usize>>,
        script_boundaries: Vec<usize>,
        files: Vec<String>,
        dry_run: bool,
        interactive: bool,
        context: usize,
        streaming: bool,
        no_streaming: bool,
        jobs: Option<std::num::NonZeroUsize>,
        regex_flavor: RegexFlavor,
        no_backup: bool,
        backup_dir: Option<String>,
        quiet: bool,
        list_width: usize,
        json: bool,
    },
    Rollback {
        id: Option<String>,
        allow_legacy: bool,
        backup_dir: Option<String>,
    },
    History {
        backup_dir: Option<String>,
    },
    Status {
        backup_dir: Option<String>,
    },
    Backup {
        action: BackupAction,
        backup_dir: Option<String>,
    },
    Config {
        show: bool,
        log_path: bool,
    },
}
