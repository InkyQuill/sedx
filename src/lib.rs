//! SedX: Safe, modern replacement for GNU sed
//!
//! This library exposes SedX's core functionality for integration, property-based and fuzz tests.
//! The main binary is at src/main.rs.

pub mod backup_manager;
mod batch_resources;
pub mod bre_converter;
pub mod cli;
pub mod command;
pub mod config;
pub mod diff_formatter;
pub mod disk_space;
pub mod ere_converter;
pub mod file_processor;
pub mod logger;
mod metadata_limits;
pub mod parser;
mod path_policy;
pub mod regex_error;
mod terminal_text;
mod transliteration;

// Re-export commonly used types for convenience
pub use backup_manager::{BackupManager, BackupMetadata, FileBackup};
pub use cli::RegexFlavor;
pub use command::{Address, Command, SubstitutionFlags};
pub use file_processor::{
    ChangeType, FileDiff, FileProcessor, FileReport, LineChange, StreamProcessor,
};
pub use parser::Parser;
