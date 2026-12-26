//! Unified Command System (UCS)
//!
//! This module defines the unified command representation for supported sed
//! syntax.

use serde::{Deserialize, Serialize};
use std::sync::atomic::{AtomicU64, Ordering};

/// Text emitted by an insert, append or change command.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum CommandText {
    Utf8(String),
    Bytes(Vec<u8>),
}

impl From<Vec<u8>> for CommandText {
    fn from(bytes: Vec<u8>) -> Self {
        match String::from_utf8(bytes) {
            Ok(text) => Self::Utf8(text),
            Err(error) => Self::Bytes(error.into_bytes()),
        }
    }
}

impl CommandText {
    pub fn as_bytes(&self) -> &[u8] {
        match self {
            Self::Utf8(text) => text.as_bytes(),
            Self::Bytes(bytes) => bytes,
        }
    }

    pub fn as_str(&self) -> Result<&str, std::str::Utf8Error> {
        match self {
            Self::Utf8(text) => Ok(text),
            Self::Bytes(bytes) => std::str::from_utf8(bytes),
        }
    }
}

/// Unified command representation for sed operations.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum Command {
    /// Text substitution (sed: s/pattern/replacement/flags)
    Substitution {
        pattern: String,
        replacement: String,
        flags: SubstitutionFlags,
        range: Option<(Address, Address)>,
    },

    /// Positional character translation (sed: y/source/destination/).
    Transliterate {
        table: crate::transliteration::TranslationTable,
        range: Option<(Address, Address)>,
    },

    /// Delete lines (sed: 1,10d)
    Delete { range: (Address, Address) },

    /// Print lines (sed: 1,10p)
    Print { range: (Address, Address) },

    /// Quit processing (sed: 10q)
    Quit {
        address: Option<Address>,
        status: u8,
    },

    /// Quit without printing (sed: 10Q) - Phase 4
    QuitWithoutPrint {
        address: Option<Address>,
        status: u8,
    },

    /// Insert text before line (sed: 5i\text)
    Insert { text: CommandText, address: Address },

    /// Append text after line (sed: 5a\text)
    Append {
        text: CommandText,
        address: Address,
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        joins_next: bool,
    },

    /// An append or insert whose text introducer reached the end of the script.
    EmptyInsertion { address: Address },

    /// Change line (sed: 5c\text, 2,3c\text)
    Change {
        text: CommandText,
        range: (Address, Address),
    },

    /// Command group (sed: {s/foo/bar/; p})
    Group {
        commands: Vec<Command>,
        range: Option<(Address, Address)>,
    },

    /// Hold space operation: copy pattern space to hold space
    Hold { range: Option<(Address, Address)> },

    /// Hold append: append pattern space to hold space
    HoldAppend { range: Option<(Address, Address)> },

    /// Get: copy hold space to pattern space
    Get { range: Option<(Address, Address)> },

    /// Get append: append hold space to pattern space
    GetAppend { range: Option<(Address, Address)> },

    /// Exchange: swap pattern space and hold space
    Exchange { range: Option<(Address, Address)> },

    /// Next: print current pattern space, read next line, start new cycle (Phase 4)
    Next { range: Option<(Address, Address)> },

    /// Next with append: read next line and append to pattern space (Phase 4)
    NextAppend { range: Option<(Address, Address)> },

    /// Print first line: print up to first newline in pattern space (Phase 4)
    PrintFirstLine { range: Option<(Address, Address)> },

    /// Delete first line: delete up to first newline, restart cycle (Phase 4)
    DeleteFirstLine { range: Option<(Address, Address)> },

    /// Label definition (Phase 5): :label - defines a branch target
    Label { name: String },

    /// Branch (Phase 5): b \[label\] - unconditional branch to label
    /// If no label specified, branches to end of script
    /// Can have optional address/range: addr b or addr1,addr2 b label
    Branch {
        label: Option<String>,
        range: Option<(Address, Address)>,
    },

    /// Test branch (Phase 5): t \[label\] - branch if substitution made
    /// Branches to label if a substitution was made since last input
    /// Can have optional address/range: addr t or addr1,addr2 t label
    Test {
        label: Option<String>,
        range: Option<(Address, Address)>,
    },

    /// Test false branch (Phase 5): T \[label\] - branch if NO substitution
    /// Branches to label if NO substitution was made since last input
    /// Can have optional address/range: addr T or addr1,addr2 T label
    TestFalse {
        label: Option<String>,
        range: Option<(Address, Address)>,
    },

    /// Read file (Phase 5): r filename - read file and append contents to output
    /// Can have optional address: addr r filename
    ReadFile {
        filename: String,
        range: Option<Address>,
    },

    /// Write file (Phase 5): w filename - write pattern space to file
    /// Can have optional address: addr w filename
    WriteFile {
        filename: String,
        range: Option<Address>,
    },

    /// Read one line (Phase 5): R filename - read one line from file
    /// Can have optional address: addr R filename
    ReadLine {
        filename: String,
        range: Option<Address>,
    },

    /// Write first line (Phase 5): W filename - write first line of pattern space to file
    /// Can have optional address: addr W filename
    WriteFirstLine {
        filename: String,
        range: Option<Address>,
    },

    /// Print line number (Phase 5): = - print current line number to stdout
    /// Can have optional address: addr =
    PrintLineNumber { range: Option<Address> },

    /// List the escaped pattern space at the resolved display width.
    List {
        range: Option<Address>,
        width: usize,
    },

    /// Print filename (Phase 5): F - print current filename to stdout
    /// GNU sed extension
    PrintFilename { range: Option<Address> },

    /// Clear pattern space (Phase 5): z - clear pattern space (GNU sed extension)
    /// Sets pattern space to empty string
    ClearPatternSpace { range: Option<Address> },
}

/// The addresses attached to one command occurrence.
pub(crate) enum CommandAddress<'a> {
    Any,
    Single(&'a Address),
    Range(&'a Address, &'a Address),
}

impl<'a> CommandAddress<'a> {
    fn from_field(address: &'a Address) -> Self {
        match address {
            Address::Any => Self::Any,
            Address::Pair(start, end) => Self::Range(start, end),
            _ => Self::Single(address),
        }
    }
}

impl Address {
    pub(crate) fn needs_input_end(&self) -> bool {
        match self {
            Self::LastLine => true,
            Self::Negated(inner) | Self::RangeEnd(inner) => inner.needs_input_end(),
            _ => false,
        }
    }
}

impl Command {
    pub(crate) fn output_filename(&self) -> Option<&str> {
        match self {
            Self::WriteFile { filename, .. } | Self::WriteFirstLine { filename, .. } => {
                Some(filename)
            }
            Self::Substitution { flags, .. } => flags.write_filename.as_deref(),
            _ => None,
        }
    }

    pub(crate) fn address(&self) -> CommandAddress<'_> {
        use CommandAddress::{Any, Range, Single};
        let pair = match self {
            Self::Substitution { range, .. }
            | Self::Transliterate { range, .. }
            | Self::Group { range, .. }
            | Self::Hold { range }
            | Self::HoldAppend { range }
            | Self::Get { range }
            | Self::GetAppend { range }
            | Self::Exchange { range }
            | Self::Next { range }
            | Self::NextAppend { range }
            | Self::PrintFirstLine { range }
            | Self::DeleteFirstLine { range }
            | Self::Branch { range, .. }
            | Self::Test { range, .. }
            | Self::TestFalse { range, .. } => range.as_ref(),
            Self::Delete { range } | Self::Print { range } | Self::Change { range, .. } => {
                Some(range)
            }
            Self::Insert { address, .. }
            | Self::Append { address, .. }
            | Self::EmptyInsertion { address } => {
                return CommandAddress::from_field(address);
            }
            Self::Quit { address, .. } | Self::QuitWithoutPrint { address, .. } => {
                return address.as_ref().map_or(Any, Single);
            }
            Self::ReadFile { range, .. }
            | Self::ReadLine { range, .. }
            | Self::WriteFile { range, .. }
            | Self::WriteFirstLine { range, .. }
            | Self::List { range, .. }
            | Self::PrintLineNumber { range }
            | Self::PrintFilename { range }
            | Self::ClearPatternSpace { range } => {
                return range.as_ref().map_or(Any, CommandAddress::from_field);
            }
            Self::Label { .. } => return Any,
        };
        match pair {
            None => Any,
            Some((start, Address::RangeEnd(end))) => Range(start, end),
            Some((start, end)) if start == end => CommandAddress::from_field(start),
            Some((start, end)) => Range(start, end),
        }
    }
}

/// Substitution flags.
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
pub struct SubstitutionFlags {
    /// g - all occurrences (off by default)
    pub global: bool,

    /// p - print substituted lines
    pub print: bool,

    /// i - case-insensitive matching
    pub case_insensitive: bool,

    #[serde(default)]
    pub multiline: bool,

    /// N selects the Nth occurrence and Ng starts there. Default mode also accepts 0.
    pub nth: Option<usize>,

    /// w - write the pattern space after each successful substitution.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub write_filename: Option<String>,
}

/// Execution identity carried by clones of a parsed regex address.
#[derive(Debug, Clone, Copy)]
pub struct RegexOccurrence(u64);

impl Default for RegexOccurrence {
    fn default() -> Self {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        Self(NEXT.fetch_add(1, Ordering::Relaxed))
    }
}

impl PartialEq for RegexOccurrence {
    fn eq(&self, _other: &Self) -> bool {
        // Address equality compares syntax, independently of execution identity.
        true
    }
}

#[derive(Clone, Copy, Hash, Eq, PartialEq)]
pub(crate) enum AddressOccurrence {
    Parsed(u64),
    Legacy(usize),
}

/// Unified address representation
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum Address {
    /// An address pair held in a command field of type Address.
    Pair(Box<Address>, Box<Address>),

    /// An implicit address that selects every visit.
    Any,

    /// An explicit second address when both fields of the legacy pair are identical.
    RangeEnd(Box<Address>),

    /// End the range this many input lines after opening.
    Offset(usize),

    /// End the range at the next multiple of this line number.
    NextMultiple(usize),

    /// Specific line number (e.g., 10)
    LineNumber(usize),

    /// Regex pattern match (e.g., /foo/)
    Pattern(String),

    /// Regex after the comma of an explicit address range (e.g., /end/ in /start/,/end/).
    RangeEndPattern(String),

    /// Address with delimiter-dependent syntax or explicit GNU modifiers.
    Regex {
        source: String,
        sed_source: String,
        case_insensitive: bool,
        multiline: bool,
        range_end: bool,
        #[serde(skip)]
        occurrence: RegexOccurrence,
    },

    /// Special zero address used by 0,/regex/ and 0r.
    FirstLine,

    /// Last line (special address "$")
    LastLine,

    /// Negated address (e.g., !10, !/pattern/)
    Negated(Box<Address>),

    /// Relative offset (e.g., /pattern/,+5)
    Relative { base: Box<Address>, offset: isize },

    /// Step addressing (e.g., 1~2 for every 2nd line from line 1)
    Step { start: usize, step: usize },
}

#[derive(Clone, Copy)]
pub(crate) struct AddressPattern<'a> {
    pub source: &'a str,
    pub sed_source: &'a str,
    pub case_insensitive: bool,
    pub multiline: bool,
    pub occurrence: AddressOccurrence,
}

impl Address {
    pub(crate) fn pattern(&self) -> Option<AddressPattern<'_>> {
        match self {
            Self::Pattern(source) | Self::RangeEndPattern(source) => Some(AddressPattern {
                source,
                sed_source: source,
                case_insensitive: false,
                multiline: false,
                occurrence: AddressOccurrence::Legacy(source.as_ptr() as usize),
            }),
            Self::Regex {
                source,
                sed_source,
                case_insensitive,
                multiline,
                occurrence,
                ..
            } => Some(AddressPattern {
                source,
                sed_source,
                case_insensitive: *case_insensitive,
                multiline: *multiline,
                occurrence: AddressOccurrence::Parsed(occurrence.0),
            }),
            _ => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_command_equality() {
        let cmd1 = Command::Delete {
            range: (Address::LineNumber(1), Address::LineNumber(10)),
        };
        let cmd2 = Command::Delete {
            range: (Address::LineNumber(1), Address::LineNumber(10)),
        };
        assert_eq!(cmd1, cmd2);
    }

    #[test]
    fn test_address_types() {
        let line_addr = Address::LineNumber(42);
        let pattern_addr = Address::Pattern("foo".to_string());
        let first_addr = Address::FirstLine;
        let last_addr = Address::LastLine;
        let negated_addr = Address::Negated(Box::new(Address::LineNumber(5)));
        let relative_addr = Address::Relative {
            base: Box::new(Address::Pattern("start".to_string())),
            offset: 5,
        };
        let step_addr = Address::Step { start: 1, step: 2 };

        // All should compile and be valid
        assert!(matches!(line_addr, Address::LineNumber(42)));
        assert!(matches!(pattern_addr, Address::Pattern(_)));
        assert!(matches!(first_addr, Address::FirstLine));
        assert!(matches!(last_addr, Address::LastLine));
        assert!(matches!(negated_addr, Address::Negated(_)));
        assert!(matches!(relative_addr, Address::Relative { .. }));
        assert!(matches!(step_addr, Address::Step { .. }));
    }

    #[test]
    fn test_substitution_flags_default() {
        let flags = SubstitutionFlags::default();
        assert!(!flags.global);
        assert!(!flags.print);
        assert!(!flags.case_insensitive);
        assert!(flags.nth.is_none());
    }

    #[test]
    fn test_substitution_flags_custom() {
        let flags = SubstitutionFlags {
            global: true,
            print: false,
            case_insensitive: true,
            multiline: false,
            nth: Some(3),
            write_filename: None,
        };
        assert!(flags.global);
        assert!(!flags.print);
        assert!(flags.case_insensitive);
        assert_eq!(flags.nth, Some(3));
    }
}
