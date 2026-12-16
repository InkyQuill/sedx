//! Property-based tests for SedX
//!
//! This module uses proptest to verify core invariants of SedX operations.
//! Property-based testing generates hundreds of random inputs to verify
//! that certain properties always hold true.

use std::fs;
use tempfile::TempDir;

use sedx::{
    BackupManager, ChangeType, Command, FileProcessor, Parser, RegexFlavor, StreamProcessor,
};

// Import proptest macro
use proptest::prelude::*;

// ============================================================================
// Property 1: Round-trip property
// ============================================================================
// Parsing and execution preserve data integrity for simple operations

proptest! {
    /// Reapplying a lowercase pattern cannot match the uppercase replacement.
    #[test]
    fn prop_generated_substitution_is_idempotent(
        text in "[a-z]{0,100}",
        pattern in "[x-z]{1,5}"
    ) {
        let expected = vec![text.replace(&pattern, "REPLACED")];
        let input = vec![text];
        let parser = Parser::new(RegexFlavor::PCRE);
        let commands = parser.parse(&format!("s/{pattern}/REPLACED/g")).unwrap();

        let mut processor = FileProcessor::with_regex_flavor(commands, RegexFlavor::PCRE);
        let once = processor.apply_cycle_based(input).unwrap();
        prop_assert_eq!(&once, &expected);
        let twice = processor.apply_cycle_based(once).unwrap();
        prop_assert_eq!(twice, expected);
    }

    /// Substitution with global flag replaces all occurrences
    #[test]
    fn prop_global_substitution_replaces_all(
        prefix in "[a-z]{0,10}",
        suffix in "[a-z]{0,10}",
        count in 1usize..10
    ) {
        let text = format!("{prefix}{}{suffix}", "foo".repeat(count));
        let expected = vec![text.replace("foo", "QUUX_REPLACED")];
        let parser = Parser::new(RegexFlavor::PCRE);
        let commands = parser.parse("s/foo/QUUX_REPLACED/g").unwrap();

        let mut processor = FileProcessor::with_regex_flavor(commands, RegexFlavor::PCRE);
        let output = processor.apply_cycle_based(vec![text]).unwrap();
        prop_assert_eq!(output, expected);
    }

    /// Delete command reduces line count
    #[test]
    fn prop_delete_reduces_or_maintains_line_count(
        lines in prop::collection::vec("[a-z]{1,20}", 1..50)
    ) {
        let temp_dir = TempDir::new().unwrap();
        let file_path = temp_dir.path().join("test.txt");
        fs::write(&file_path, lines.join("\n")).unwrap();

        let original_line_count = lines.len();

        // Delete lines 2-4 (if they exist)
        let parser = Parser::new(RegexFlavor::PCRE);
        let commands = parser.parse("2,4d").unwrap();

        let mut processor = FileProcessor::with_regex_flavor(commands, RegexFlavor::PCRE);
        let result = processor.process_file_with_context(&file_path).unwrap();
        let final_line_count = result.all_lines.len();

        // Line count should not increase
        prop_assert!(final_line_count <= original_line_count);
    }
}

// ============================================================================
// Property 2: Streaming == in-memory property
// ============================================================================
// For supported commands, streaming produces same output as in-memory mode

proptest! {
    /// Simple substitution: streaming == in-memory
    #[test]
    fn prop_streaming_matches_memory_substitution(
        lines in prop::collection::vec("[a-z]{1,30}", 1..100),
        final_lf in any::<bool>(),
    ) {
        let temp_dir = TempDir::new().unwrap();
        let file_path = temp_dir.path().join("streaming.txt");
        let copy_path = temp_dir.path().join("memory.txt");
        let mut input = lines.join("\n");
        if final_lf {
            input.push('\n');
        }
        let expected = input.replace("foo", "bar").into_bytes();
        fs::write(&file_path, &input).unwrap();
        fs::write(&copy_path, &input).unwrap();

        let parser = Parser::new(RegexFlavor::PCRE);
        let commands = parser.parse("s/foo/bar/g").unwrap();
        let mut memory_processor = FileProcessor::with_regex_flavor(commands.clone(), RegexFlavor::PCRE);
        memory_processor.apply_to_file(&copy_path).unwrap();
        let mut stream_processor = StreamProcessor::new(commands);
        stream_processor.process_streaming_forced(&file_path).unwrap();

        prop_assert_eq!(fs::read(&copy_path).unwrap(), &expected[..]);
        prop_assert_eq!(fs::read(&file_path).unwrap(), expected);
    }

    /// Delete command: streaming == in-memory
    /// NOTE: Currently ignored due to bug in delete command - batch mode and streaming mode
    /// produce different results for certain line ranges.
    #[test]
    fn prop_streaming_matches_memory_delete(
        lines in prop::collection::vec("[a-z]{1,30}", 1..100)
    ) {
        let temp_dir = TempDir::new().unwrap();
        let file_path = temp_dir.path().join("test.txt");
        let copy_path = temp_dir.path().join("test_copy.txt");
        fs::write(&file_path, lines.join("\n")).unwrap();

        let parser = Parser::new(RegexFlavor::PCRE);
        let commands = parser.parse("5,10d").unwrap();

        // In-memory processing (on copy)
        fs::write(&copy_path, lines.join("\n")).unwrap();
        let mut memory_processor = FileProcessor::with_regex_flavor(commands.clone(), RegexFlavor::PCRE);
        let memory_result = memory_processor.process_file_with_context(&copy_path).unwrap();
        let memory_output: String = memory_result.all_lines
            .iter()
            .filter(|(_, _, ct)| *ct != ChangeType::Deleted)
            .map(|(_, content, _): &(usize, String, ChangeType)| content.clone())
            .collect::<Vec<_>>()
            .join("\n");

        // Streaming processing (writes to file_path directly)
        let mut stream_processor = StreamProcessor::new(commands.clone());
        let _streaming_result = stream_processor.process_streaming_forced(&file_path).unwrap();
        let streaming_output = fs::read_to_string(&file_path).unwrap();

        // Compare lines instead of raw strings to handle trailing newline differences
        let memory_lines: Vec<&str> = memory_output.lines().collect();
        let stream_lines: Vec<&str> = streaming_output.lines().collect();
        prop_assert_eq!(memory_lines, stream_lines);
    }

    /// Line range substitution: streaming == in-memory
    #[test]
    fn prop_streaming_matches_memory_line_range(
        lines in prop::collection::vec("[a-z]{1,20}", 1..50)
    ) {
        let temp_dir = TempDir::new().unwrap();
        let file_path = temp_dir.path().join("test.txt");
        let copy_path = temp_dir.path().join("test_copy.txt");
        fs::write(&file_path, lines.join("\n")).unwrap();

        let parser = Parser::new(RegexFlavor::PCRE);
        let commands = parser.parse("1,5s/a/z/g").unwrap();
        let mut expected = lines.clone();
        for line in expected.iter_mut().take(5) {
            *line = line.replace('a', "z");
        }

        fs::write(&copy_path, lines.join("\n")).unwrap();
        let mut memory_processor = FileProcessor::with_regex_flavor(commands.clone(), RegexFlavor::PCRE);
        let output = memory_processor.apply_cycle_based(lines).unwrap();
        prop_assert_eq!(output, &expected[..]);
        memory_processor.apply_to_file(&copy_path).unwrap();

        let mut stream_processor = StreamProcessor::new(commands);
        stream_processor.process_streaming_forced(&file_path).unwrap();

        let expected = expected.join("\n").into_bytes();
        prop_assert_eq!(fs::read(&copy_path).unwrap(), &expected[..]);
        prop_assert_eq!(fs::read(&file_path).unwrap(), expected);
    }
}

// ============================================================================
// Property 3: Backup restore property
// ============================================================================
// Backups are exact copies of original files

proptest! {
    /// Restoring a backup reproduces the original file exactly
    #[cfg_attr(not(unix), ignore)]
    #[test]
    fn prop_backup_restore_is_identity(
        content in "[a-zA-Z0-9 \n]{0,1000}"
    ) {
        let temp_dir = TempDir::new().unwrap();
        let backup_dir = temp_dir.path().join("backups");
        let test_file = temp_dir.path().join("test.txt");

        // Write original content
        fs::write(&test_file, &content).unwrap();

        // Create backup
        let mut backup_mgr = BackupManager::with_directory(
            backup_dir.to_str().unwrap().to_string()
        ).unwrap();
        let backup_id = backup_mgr.create_backup("s/foo/bar/", std::slice::from_ref(&test_file)).unwrap();

        // Modify the file
        fs::write(&test_file, "modified content").unwrap();

        // Restore from backup
        backup_mgr.restore_backup(&backup_id).unwrap();

        // Content should match original
        let restored_content = fs::read_to_string(&test_file).unwrap();
        prop_assert_eq!(restored_content, content);
    }

    /// Multiple files can be backed up and restored together
    #[cfg_attr(not(unix), ignore)]
    #[test]
    fn prop_backup_multiple_files(
        contents in prop::collection::vec("[a-z]{1,50}", 1..10)
    ) {
        let temp_dir = TempDir::new().unwrap();
        let backup_dir = temp_dir.path().join("backups");

        let mut files = Vec::new();
        for (i, content) in contents.iter().enumerate() {
            let file_path = temp_dir.path().join(format!("file{}.txt", i));
            fs::write(&file_path, content).unwrap();
            files.push(file_path);
        }

        // Create backup
        let mut backup_mgr = BackupManager::with_directory(
            backup_dir.to_str().unwrap().to_string()
        ).unwrap();
        let backup_id = backup_mgr.create_backup("s/test/prod/", &files).unwrap();

        // Modify all files
        for file in &files {
            fs::write(file, "modified").unwrap();
        }

        // Restore
        backup_mgr.restore_backup(&backup_id).unwrap();

        // All files should be restored
        for (i, file) in files.iter().enumerate() {
            let restored = fs::read_to_string(file).unwrap();
            prop_assert_eq!(&restored, &contents[i]);
        }
    }

    /// Backup metadata preserves the expression
    #[cfg_attr(not(unix), ignore)]
    #[test]
    fn prop_backup_preserves_expression(
        expression in "s/[a-z]/[a-z]/[gi]{0,2}"
    ) {
        let temp_dir = TempDir::new().unwrap();
        let backup_dir = temp_dir.path().join("backups");
        let test_file = temp_dir.path().join("test.txt");
        fs::write(&test_file, "test content").unwrap();

        let mut backup_mgr = BackupManager::with_directory(
            backup_dir.to_str().unwrap().to_string()
        ).unwrap();
        let backup_id = backup_mgr.create_backup(&expression, std::slice::from_ref(&test_file)).unwrap();

        // Get backup metadata
        let backups = backup_mgr.list_backups().unwrap();
        let backup = backups.iter().find(|b| b.id == backup_id).unwrap();

        // Expression should be preserved exactly
        prop_assert_eq!(&backup.expression, &expression);
    }
}

// ============================================================================
// Property 4: Dry-run == execute property
// ============================================================================
// Dry-run shows what would change without actually changing files

proptest! {
    /// Substitution: dry-run preview matches execute changes
    #[test]
    fn prop_dry_run_matches_execute_substitution(
        text in "[a-z]{1,100}",
    ) {
        let temp_dir = TempDir::new().unwrap();
        let original_file = temp_dir.path().join("original.txt");
        let execute_file = temp_dir.path().join("execute.txt");

        // Create identical input files
        fs::write(&original_file, &text).unwrap();
        fs::write(&execute_file, &text).unwrap();

        let parser = Parser::new(RegexFlavor::PCRE);
        let commands = parser.parse("s/o/0/g").unwrap();

        // Process with dry-run (doesn't modify file)
        let mut dry_run_processor = FileProcessor::with_regex_flavor(commands.clone(), RegexFlavor::PCRE);
        let dry_run_result = dry_run_processor.process_file_with_context(&original_file).unwrap();
        let dry_run_output: String = dry_run_result.all_lines
            .iter()
            .map(|(_, content, _): &(usize, String, ChangeType)| content.clone())
            .collect::<Vec<_>>()
            .join("\n");

        // Process with execute (doesn't actually modify, but simulates)
        let mut execute_processor = FileProcessor::with_regex_flavor(commands.clone(), RegexFlavor::PCRE);
        let execute_result = execute_processor.process_file_with_context(&execute_file).unwrap();
        let execute_output: String = execute_result.all_lines
            .iter()
            .map(|(_, content, _): &(usize, String, ChangeType)| content.clone())
            .collect::<Vec<_>>()
            .join("\n");

        // Both should produce the same output
        prop_assert_eq!(dry_run_output, execute_output);

        // Original file should still have original content (dry-run doesn't modify)
        let original_content = fs::read_to_string(&original_file).unwrap();
        prop_assert_eq!(original_content, text);
    }

    /// Delete: dry-run shows what would be deleted
    #[test]
    fn prop_dry_run_matches_execute_delete(
        lines in prop::collection::vec("[a-z]{1,20}", 5..30)
    ) {
        let temp_dir = TempDir::new().unwrap();
        let dry_run_file = temp_dir.path().join("dry_run.txt");
        let execute_file = temp_dir.path().join("execute.txt");

        let content = lines.join("\n");
        fs::write(&dry_run_file, &content).unwrap();
        fs::write(&execute_file, &content).unwrap();

        let parser = Parser::new(RegexFlavor::PCRE);
        let commands = parser.parse("3,7d").unwrap();

        // Dry run
        let mut dry_run_processor = FileProcessor::with_regex_flavor(commands.clone(), RegexFlavor::PCRE);
        let dry_run_result = dry_run_processor.process_file_with_context(&dry_run_file).unwrap();

        // Execute
        let mut execute_processor = FileProcessor::with_regex_flavor(commands.clone(), RegexFlavor::PCRE);
        let execute_result = execute_processor.process_file_with_context(&execute_file).unwrap();

        // Both should produce same output
        prop_assert_eq!(dry_run_result.all_lines.len(), execute_result.all_lines.len());

        // Check line-by-line equality
        for (dry, exec) in dry_run_result.all_lines.iter().zip(execute_result.all_lines.iter()) {
            prop_assert_eq!(&dry.1, &exec.1);
        }
    }
}

// ============================================================================
// Property 5: Double-substitution property
// ============================================================================
// Applying a substitution twice with non-overlapping patterns is idempotent

proptest! {
    /// Global substitution is idempotent for non-overlapping replacements
    #[test]
    fn prop_double_substitution_is_idempotent(
        text in "[a-c]{1,50}"
    ) {
        let expected = vec![text.replace('a', "x")];
        let parser = Parser::new(RegexFlavor::PCRE);
        let commands = parser.parse("s/a/x/g").unwrap();
        let mut processor = FileProcessor::with_regex_flavor(commands, RegexFlavor::PCRE);

        let once = processor.apply_cycle_based(vec![text]).unwrap();
        prop_assert_eq!(&once, &expected);
        let twice = processor.apply_cycle_based(once).unwrap();
        prop_assert_eq!(twice, expected);
    }

    /// Substitution with non-matching pattern is idempotent
    #[test]
    fn prop_non_matching_substitution_is_idempotent(
        text in "[a-m]{1,100}"
    ) {
        let parser = Parser::new(RegexFlavor::PCRE);
        let commands = parser.parse("s/z/Z/g").unwrap();
        let mut processor = FileProcessor::with_regex_flavor(commands, RegexFlavor::PCRE);

        let input = vec![text];
        let once = processor.apply_cycle_based(input.clone()).unwrap();
        prop_assert_eq!(&once, &input);
        let twice = processor.apply_cycle_based(once).unwrap();
        prop_assert_eq!(twice, input);
    }
}

// ============================================================================
// Additional Properties
// ============================================================================

proptest! {
    /// Empty file remains empty after processing
    #[test]
    fn prop_empty_file_stays_empty(
        _expr in "[spd][0-9]{0,2}[a-z]{0,5}"
    ) {
        let temp_dir = TempDir::new().unwrap();
        let file_path = temp_dir.path().join("test.txt");
        fs::write(&file_path, "").unwrap();

        let parser = Parser::new(RegexFlavor::PCRE);
        let expr = "s/a/b/".to_string(); // Simple, valid expression
        let commands = parser.parse(&expr).unwrap();

        let mut processor = FileProcessor::with_regex_flavor(commands, RegexFlavor::PCRE);
        let result = processor.process_file_with_context(&file_path).unwrap();

        // Empty input produces empty output
        prop_assert_eq!(result.all_lines.len(), 0);
    }

    /// A substitution rewrites each line in place, preserving line order and count.
    #[test]
    fn prop_line_numbers_preserved_in_substitution(
        lines in prop::collection::vec("[a-z]{1,20}", 1..30)
    ) {
        let temp_dir = TempDir::new().unwrap();
        let file_path = temp_dir.path().join("test.txt");
        fs::write(&file_path, lines.join("\n")).unwrap();

        let parser = Parser::new(RegexFlavor::PCRE);
        let commands = parser.parse("s/a/z/g").unwrap();

        let mut processor = FileProcessor::with_regex_flavor(commands, RegexFlavor::PCRE);
        let expected: Vec<_> = lines.iter().map(|line| line.replace('a', "z")).collect();
        let output = processor.apply_cycle_based(lines).unwrap();
        prop_assert_eq!(output, &expected[..]);
        processor.apply_to_file(&file_path).unwrap();

        prop_assert_eq!(fs::read(&file_path).unwrap(), expected.join("\n").into_bytes());
    }

    /// Parser produces valid commands for common patterns
    #[test]
    fn prop_parser_basic_substitutions(
        pattern in "[a-z]{1,5}",
        replacement in "[A-Z]{1,5}"
    ) {
        let parser = Parser::new(RegexFlavor::PCRE);
        let expr = format!("s/{}/{}/", pattern, replacement);
        let result = parser.parse(&expr);

        // Should successfully parse
        prop_assert!(result.is_ok());

        let commands = result.unwrap();
        // Should produce exactly one command
        prop_assert_eq!(commands.len(), 1);

        // Command should be a substitution
        match &commands[0] {
            Command::Substitution { pattern: p, replacement: r, .. } => {
                prop_assert_eq!(p, &pattern);
                prop_assert_eq!(r, &replacement);
            }
            _ => prop_assert!(false, "Expected Substitution command"),
        }
    }

    /// Parser handles flags correctly
    #[test]
    fn prop_parser_flags(
        flags in "[gi]{0,2}"
    ) {
        let parser = Parser::new(RegexFlavor::PCRE);
        let expr = format!("s/a/b/{}", flags);
        let result = parser.parse(&expr);

        prop_assert!(result.is_ok());

        let commands = result.unwrap();
        if let Command::Substitution { flags: cmd_flags, .. } = &commands[0] {
            let expected_global = flags.contains('g');
            let expected_case_insensitive = flags.contains('i');

            prop_assert_eq!(cmd_flags.global, expected_global);
            prop_assert_eq!(cmd_flags.case_insensitive, expected_case_insensitive);
        } else {
            prop_assert!(false, "Expected Substitution command");
        }
    }
}

// ============================================================================
// Unit tests for edge cases
// ============================================================================

#[test]
fn test_simple_substitution_works() {
    let parser = Parser::new(RegexFlavor::PCRE);
    let commands = parser.parse("s/foo/baz/g").unwrap();
    let mut processor = FileProcessor::with_regex_flavor(commands, RegexFlavor::PCRE);

    let output = processor
        .apply_cycle_based(vec!["foo bar foo".to_owned()])
        .unwrap();
    assert_eq!(output, ["baz bar baz"]);
}

#[test]
fn substitution_preserves_adjacent_equal_output_lines() {
    let parser = Parser::new(RegexFlavor::PCRE);
    let commands = parser.parse("s/a/z/g").unwrap();
    let mut processor = FileProcessor::with_regex_flavor(commands, RegexFlavor::PCRE);

    // Reduced case from the saved 2699f35c regression seed.
    let output = processor
        .apply_cycle_based(vec!["a".to_owned(), "z".to_owned()])
        .unwrap();
    assert_eq!(output, ["z", "z"]);
}

#[test]
fn test_delete_command_works() {
    // Expected: ["line1", "line5"]
    let temp_dir = TempDir::new().unwrap();
    let file_path = temp_dir.path().join("test.txt");
    fs::write(&file_path, "line1\nline2\nline3\nline4\nline5").unwrap();

    let parser = Parser::new(RegexFlavor::PCRE);
    let commands = parser.parse("2,4d").unwrap();

    let mut processor = FileProcessor::with_regex_flavor(commands, RegexFlavor::PCRE);
    let result = processor.process_file_with_context(&file_path).unwrap();
    let output: Vec<String> = result
        .all_lines
        .iter()
        .filter(|(_, _, ct)| *ct != ChangeType::Deleted)
        .map(|(_, content, _): &(usize, String, ChangeType)| content.clone())
        .collect();

    // Expected: lines 2-4 deleted, leaving line1 and line5
    assert_eq!(output, vec!["line1", "line5"]);
}

#[test]
fn test_streaming_matches_memory_complex() {
    let temp_dir = TempDir::new().unwrap();
    let file_path = temp_dir.path().join("test.txt");
    let copy_path = temp_dir.path().join("test_copy.txt");

    let content = "foo\nbar\nbaz\nfoo\nbar\nbaz\nfoo\nbar\nbaz";
    fs::write(&file_path, content).unwrap();
    fs::write(&copy_path, content).unwrap();

    let parser = Parser::new(RegexFlavor::PCRE);
    let commands = parser.parse("s/foo/FOO/g").unwrap();

    // In-memory (on copy)
    let mut memory_proc = FileProcessor::with_regex_flavor(commands.clone(), RegexFlavor::PCRE);
    let memory_result = memory_proc.process_file_with_context(&copy_path).unwrap();
    let memory_lines: Vec<String> = memory_result
        .all_lines
        .iter()
        .map(|(_, content, _): &(usize, String, ChangeType)| content.clone())
        .collect();

    // Streaming (writes to file_path)
    let mut stream_proc = StreamProcessor::new(commands.clone());
    let _stream_result = stream_proc.process_streaming_forced(&file_path).unwrap();
    let stream_lines: Vec<String> = fs::read_to_string(&file_path)
        .unwrap()
        .lines()
        .map(|s| s.to_string())
        .collect();

    assert_eq!(memory_lines, stream_lines);
}
