//! Tests that the streaming processor produces byte-exact output on both
//! small files (forced via --streaming) and large files (#[ignore]'d).

mod common;

use common::{read_file, sedx_isolated, write_file};
use sedx::cli::RegexFlavor;
use sedx::file_processor::StreamProcessor;
use sedx::parser::Parser;
use std::io::Cursor;
use tempfile::TempDir;

#[test]
fn forced_streaming_small_file_matches_in_memory() {
    let home = TempDir::new().unwrap();
    let dir = home.path();
    let input: String = (0..1000).map(|i| format!("line {} foo\n", i)).collect();

    let in_mem = write_file(dir, "mem.txt", &input);
    sedx_isolated(dir)
        .args(["--no-streaming", "s/foo/bar/", in_mem.to_str().unwrap()])
        .assert()
        .success();

    let streamed = write_file(dir, "stream.txt", &input);
    sedx_isolated(dir)
        .args(["--streaming", "s/foo/bar/", streamed.to_str().unwrap()])
        .assert()
        .success();

    let mem_out = read_file(&in_mem);
    let stream_out = read_file(&streamed);

    // Paths must agree on the output bytes.
    assert_eq!(mem_out, stream_out);

    // Positive check: the substitution actually ran (both paths broken the
    // same way would satisfy only the equality above).
    assert!(!mem_out.contains("foo"));
    assert_eq!(mem_out.matches("bar").count(), 1000);
}

#[test]
fn no_streaming_handles_small_non_streamable_commands() {
    let home = TempDir::new().unwrap();
    let dir = home.path();
    let file = write_file(dir, "change.txt", "alpha\nbravo\ncharlie\n");

    sedx_isolated(dir)
        .args(["--no-streaming", r"/bravo/c\BRAVO", file.to_str().unwrap()])
        .assert()
        .success();

    assert_eq!(read_file(&file), "alpha\nBRAVO\ncharlie\n");
}

#[test]
fn forced_streaming_last_line_delete_removes_only_final_line() {
    let home = TempDir::new().unwrap();
    let dir = home.path();
    let file = write_file(dir, "last-delete.txt", "alpha\nbravo\ncharlie\n");

    sedx_isolated(dir)
        .args(["--streaming", "$d", file.to_str().unwrap()])
        .assert()
        .success();

    assert_eq!(read_file(&file), "alpha\nbravo\n");
}

#[test]
fn streaming_last_line_quit_outputs_all_lines() {
    let parser = Parser::new(RegexFlavor::PCRE);
    let commands = parser.parse("$q").unwrap();
    let mut processor = StreamProcessor::new(commands);
    let mut output = Vec::new();

    processor
        .process_reader_to_writer(Cursor::new("alpha\nbravo\ncharlie\n"), &mut output, "stdin")
        .unwrap();

    assert_eq!(
        String::from_utf8(output).unwrap(),
        "alpha\nbravo\ncharlie\n"
    );
}

#[test]
fn streaming_clear_pattern_space_emits_empty_pattern_spaces() {
    let parser = Parser::new(RegexFlavor::PCRE);
    for script in ["z", "{ z }"] {
        let commands = parser.parse(script).unwrap();
        let mut processor = StreamProcessor::new(commands);
        let mut output = Vec::new();

        processor
            .process_reader_to_writer(Cursor::new("alpha\nbravo\ncharlie\n"), &mut output, "stdin")
            .unwrap();

        // GNU sed produces three empty lines, including when a group runs z.
        assert_eq!(output, b"\n\n\n", "script: {script}");
    }
}

#[test]
fn streaming_pattern_address_insert_append_and_change() {
    let parser = Parser::new(RegexFlavor::PCRE);
    let input = "alpha\nbravo\ncharlie\n";

    let commands = parser.parse(r"/bravo/i\BEFORE").unwrap();
    let mut processor = StreamProcessor::new(commands);
    let mut output = Vec::new();
    processor
        .process_reader_to_writer(Cursor::new(input), &mut output, "stdin")
        .unwrap();
    assert_eq!(
        String::from_utf8(output).unwrap(),
        "alpha\nBEFORE\nbravo\ncharlie\n"
    );

    let commands = parser.parse(r"/bravo/a\AFTER").unwrap();
    let mut processor = StreamProcessor::new(commands);
    let mut output = Vec::new();
    processor
        .process_reader_to_writer(Cursor::new(input), &mut output, "stdin")
        .unwrap();
    assert_eq!(
        String::from_utf8(output).unwrap(),
        "alpha\nbravo\nAFTER\ncharlie\n"
    );

    let commands = parser.parse(r"/bravo/c\REPLACED").unwrap();
    let mut processor = StreamProcessor::new(commands);
    let mut output = Vec::new();
    processor
        .process_reader_to_writer(Cursor::new(input), &mut output, "stdin")
        .unwrap();
    assert_eq!(
        String::from_utf8(output).unwrap(),
        "alpha\nREPLACED\ncharlie\n"
    );
}

#[test]
fn streaming_last_line_insert_append_and_change() {
    let parser = Parser::new(RegexFlavor::PCRE);
    let input = "alpha\nbravo\ncharlie\n";

    let commands = parser.parse(r"$i\BEFORE LAST").unwrap();
    let mut processor = StreamProcessor::new(commands);
    let mut output = Vec::new();
    processor
        .process_reader_to_writer(Cursor::new(input), &mut output, "stdin")
        .unwrap();
    assert_eq!(
        String::from_utf8(output).unwrap(),
        "alpha\nbravo\nBEFORE LAST\ncharlie\n"
    );

    let commands = parser.parse(r"$a\AFTER LAST").unwrap();
    let mut processor = StreamProcessor::new(commands);
    let mut output = Vec::new();
    processor
        .process_reader_to_writer(Cursor::new(input), &mut output, "stdin")
        .unwrap();
    assert_eq!(
        String::from_utf8(output).unwrap(),
        "alpha\nbravo\ncharlie\nAFTER LAST\n"
    );

    let commands = parser.parse(r"$c\LAST").unwrap();
    let mut processor = StreamProcessor::new(commands);
    let mut output = Vec::new();
    processor
        .process_reader_to_writer(Cursor::new(input), &mut output, "stdin")
        .unwrap();
    assert_eq!(String::from_utf8(output).unwrap(), "alpha\nbravo\nLAST\n");
}

#[test]
fn change_range_opened_on_last_line_requires_a_reached_endpoint() {
    let home = TempDir::new().unwrap();
    let dir = home.path().canonicalize().unwrap();
    let input = "a\nb\nc\n";

    for (script, change_type, expected) in [
        (r"$,/never/c\X", "deleted", "a\nb\n"),
        (r"$,/c/c\X", "deleted", "a\nb\n"),
        ("{ { $,/c/c\\X\n} }", "deleted", "a\nb\n"),
        (r"$,+2c\X", "deleted", "a\nb\n"),
        (r"$,+0c\X", "modified", "a\nb\nX\n"),
        (r"$,9c\X", "deleted", "a\nb\n"),
        (r"$,1c\X", "modified", "a\nb\nX\n"),
        (r"$,$c\X", "modified", "a\nb\nX\n"),
    ] {
        let file = write_file(&dir, "input", input);
        let preview = sedx_isolated(&dir)
            .args(["--streaming", "--dry-run", "--json", script])
            .arg(&file)
            .assert()
            .success();
        let json: serde_json::Value = serde_json::from_slice(&preview.get_output().stdout).unwrap();
        let report = &json["files"][0];
        assert_eq!(report["is_streaming"], true);
        let last_line = report["changes"]
            .as_array()
            .unwrap()
            .iter()
            .find(|change| change["line_number"] == 3)
            .unwrap();
        assert_eq!(last_line["change_type"], change_type, "{script}");
        assert_eq!(read_file(&file), input);

        for mode in ["--streaming", "--no-streaming"] {
            std::fs::write(&file, input).unwrap();
            sedx_isolated(&dir)
                .args([mode, "--force", "--no-backup", script])
                .arg(&file)
                .assert()
                .success();
            assert_eq!(read_file(&file), expected, "{mode} {script}");
        }

        sedx_isolated(&dir)
            .arg(script)
            .write_stdin(input)
            .assert()
            .success()
            .stdout(expected);
    }
}

#[test]
fn forced_streaming_accepts_pattern_address_insert_append_and_change() {
    let home = TempDir::new().unwrap();
    let dir = home.path();

    let insert = write_file(dir, "insert.txt", "alpha\nbravo\ncharlie\n");
    sedx_isolated(dir)
        .args(["--streaming", r"/bravo/i\BEFORE", insert.to_str().unwrap()])
        .assert()
        .success();
    assert_eq!(read_file(&insert), "alpha\nBEFORE\nbravo\ncharlie\n");

    let append = write_file(dir, "append.txt", "alpha\nbravo\ncharlie\n");
    sedx_isolated(dir)
        .args(["--streaming", r"/bravo/a\AFTER", append.to_str().unwrap()])
        .assert()
        .success();
    assert_eq!(read_file(&append), "alpha\nbravo\nAFTER\ncharlie\n");

    let change = write_file(dir, "change.txt", "alpha\nbravo\ncharlie\n");
    sedx_isolated(dir)
        .args([
            "--streaming",
            r"/bravo/c\REPLACED",
            change.to_str().unwrap(),
        ])
        .assert()
        .success();
    assert_eq!(read_file(&change), "alpha\nREPLACED\ncharlie\n");
}

#[test]
fn streaming_next_append_substitution_processes_pairs() {
    let parser = Parser::new(RegexFlavor::PCRE);
    let commands = parser.parse(r"N; s/\n/ /").unwrap();
    let mut processor = StreamProcessor::new(commands);
    let mut output = Vec::new();

    processor
        .process_reader_to_writer(Cursor::new("a\nb\nc\nd\n"), &mut output, "stdin")
        .unwrap();

    assert_eq!(String::from_utf8(output).unwrap(), "a b\nc d\n");
}

#[test]
fn streaming_next_append_at_eof_preserves_odd_final_line() {
    let parser = Parser::new(RegexFlavor::PCRE);
    let commands = parser.parse(r"N; s/\n/ /").unwrap();
    let mut processor = StreamProcessor::new(commands);
    let mut output = Vec::new();

    processor
        .process_reader_to_writer(Cursor::new("a\nb\nc\n"), &mut output, "stdin")
        .unwrap();

    assert_eq!(String::from_utf8(output).unwrap(), "a b\nc\n");
}

#[test]
fn streaming_print_first_line_records_side_effect_output() {
    let parser = Parser::new(RegexFlavor::PCRE);
    let commands = parser.parse("N; P").unwrap();
    let mut processor = StreamProcessor::new(commands);
    let mut output = Vec::new();

    let diff = processor
        .process_reader_to_writer(Cursor::new("a\nb\nc\nd\n"), &mut output, "stdin")
        .unwrap();

    assert_eq!(String::from_utf8(output).unwrap(), "a\nb\nc\nd\n");
    assert_eq!(diff.printed_lines, ["a", "c"]);
}

#[test]
fn streaming_print_line_number_and_filename_record_side_effect_output() {
    let parser = Parser::new(RegexFlavor::PCRE);

    let commands = parser.parse("=").unwrap();
    let mut processor = StreamProcessor::new(commands);
    let mut output = Vec::new();
    let diff = processor
        .process_reader_to_writer(Cursor::new("a\nb\n"), &mut output, "input.txt")
        .unwrap();
    assert_eq!(String::from_utf8(output).unwrap(), "a\nb\n");
    assert_eq!(diff.printed_lines, ["1", "2"]);

    let commands = parser.parse("/b/F").unwrap();
    let mut processor = StreamProcessor::new(commands);
    let mut output = Vec::new();
    let diff = processor
        .process_reader_to_writer(Cursor::new("a\nb\n"), &mut output, "input.txt")
        .unwrap();
    assert_eq!(String::from_utf8(output).unwrap(), "a\nb\n");
    assert_eq!(diff.printed_lines, ["input.txt"]);
}

#[test]
fn streaming_next_replaces_pattern_space_and_continues_script() {
    let parser = Parser::new(RegexFlavor::PCRE);
    let commands = parser.parse("n; s/.*/X/").unwrap();
    let mut processor = StreamProcessor::new(commands);
    let mut output = Vec::new();

    processor
        .process_reader_to_writer(Cursor::new("a\nb\nc\nd\n"), &mut output, "stdin")
        .unwrap();

    assert_eq!(String::from_utf8(output).unwrap(), "a\nX\nc\nX\n");
}

#[test]
fn streaming_next_at_eof_stops_before_later_commands() {
    let parser = Parser::new(RegexFlavor::PCRE);
    let commands = parser.parse("n; s/.*/X/").unwrap();
    let mut processor = StreamProcessor::new(commands);
    let mut output = Vec::new();

    processor
        .process_reader_to_writer(Cursor::new("a\nb\nc\n"), &mut output, "stdin")
        .unwrap();

    assert_eq!(String::from_utf8(output).unwrap(), "a\nX\nc\n");
}

#[test]
fn streaming_change_line_range_collapses_to_single_replacement() {
    let parser = Parser::new(RegexFlavor::PCRE);
    let commands = parser.parse(r"2,4c\REPLACED").unwrap();
    let mut processor = StreamProcessor::new(commands);
    let mut output = Vec::new();

    processor
        .process_reader_to_writer(
            Cursor::new("one\ntwo\nthree\nfour\nfive\n"),
            &mut output,
            "stdin",
        )
        .unwrap();

    assert_eq!(String::from_utf8(output).unwrap(), "one\nREPLACED\nfive\n");
}

#[test]
fn streaming_change_pattern_range_collapses_to_single_replacement() {
    let parser = Parser::new(RegexFlavor::PCRE);
    let commands = parser.parse(r"/start/,/end/c\REPLACED").unwrap();
    let mut processor = StreamProcessor::new(commands);
    let mut output = Vec::new();

    processor
        .process_reader_to_writer(
            Cursor::new("before\nstart\nmiddle\nend\nafter\n"),
            &mut output,
            "stdin",
        )
        .unwrap();

    assert_eq!(
        String::from_utf8(output).unwrap(),
        "before\nREPLACED\nafter\n"
    );
}

#[cfg(unix)]
#[test]
fn streaming_via_symlink_is_rejected() {
    use std::os::unix::fs::symlink;

    let home = TempDir::new().unwrap();
    let dir = home.path();
    let target = write_file(dir, "target.txt", "foo\nbar\nbaz\n");
    let link = dir.join("link.txt");
    symlink(&target, &link).unwrap();

    sedx_isolated(dir)
        .args(["--streaming", "s/bar/BAR/", link.to_str().unwrap()])
        .assert()
        .failure()
        .stderr(predicates::str::contains("symlink"));

    assert!(link.symlink_metadata().unwrap().file_type().is_symlink());
    assert_eq!(read_file(&target), "foo\nbar\nbaz\n");
}

/// Opt-in via `cargo test -- --ignored`. Generates a ~100 MB input file and
/// verifies that every line was transformed correctly. Takes ~5 s; the
/// #[ignore] keeps routine CI fast.
#[test]
#[ignore]
fn streaming_100mb_file_correctness() {
    let home = TempDir::new().unwrap();
    let dir = home.path();
    let path = dir.join("big.txt");

    // 1 million lines × ~100 bytes each ≈ 100 MB.
    let mut contents = String::with_capacity(100 * 1024 * 1024);
    for i in 0..1_000_000 {
        contents.push_str(&format!("line {:07} foo {:0>50}\n", i, "x"));
    }
    std::fs::write(&path, &contents).unwrap();

    sedx_isolated(dir)
        .args(["s/foo/bar/", path.to_str().unwrap()])
        .assert()
        .success();

    let result = std::fs::read_to_string(&path).unwrap();
    assert_eq!(result.matches(" foo ").count(), 0);
    assert_eq!(result.matches(" bar ").count(), 1_000_000);
}

#[test]
fn streaming_preference_falls_back_for_branches_and_file_io() {
    for mode in ["--streaming", "--force-streaming", "--no-streaming"] {
        for (script, expected) in [
            ("1b skip;s/2/B/;:skip", "1\nB\n"),
            ("r extra", "1\nextra\n2\nextra\n"),
            ("{ r extra\n}", "1\nextra\n2\nextra\n"),
            ("w copy", "1\n2\n"),
            ("{ w copy\n}", "1\n2\n"),
        ] {
            let home = TempDir::new().unwrap();
            let dir = home.path();
            write_file(dir, "extra", "extra\n");
            let file = write_file(dir, "input", "1\n2\n");
            let result = sedx_isolated(dir)
                .current_dir(dir)
                .timeout(std::time::Duration::from_secs(5))
                .args([mode, "--force", "--no-backup", "--json", script])
                .arg(&file)
                .assert()
                .success();
            let json: serde_json::Value =
                serde_json::from_slice(&result.get_output().stdout).unwrap();
            assert_eq!(json["files"][0]["is_streaming"], false, "{mode} {script}");
            assert_eq!(read_file(&file), expected, "{mode} {script}");
            if script.contains("w copy") {
                assert_eq!(read_file(&dir.join("copy")), "1\n2\n");
            }
        }
    }
}

#[test]
fn stepped_change_emits_only_when_the_range_closes() {
    let home = TempDir::new().unwrap();
    let dir = home.path();
    // GNU sed 4.10, LC_ALL=C: each step can open a continuous range.
    let input = "1\n2\n3\n4\n5\n6\n7\n";
    let deleted = "deleted";
    let modified = "modified";
    let ends_on_five = &[
        (1, deleted),
        (2, deleted),
        (3, deleted),
        (4, deleted),
        (5, modified),
        (7, modified),
    ][..];
    let ends_on_four = &[
        (1, deleted),
        (2, deleted),
        (3, deleted),
        (4, modified),
        (5, modified),
        (7, modified),
    ][..];
    let open_through_eof = (1..=7).map(|line| (line, deleted)).collect::<Vec<_>>();
    for (script, expected_edits, expected_output) in [
        (r"1~2,5c\X", ends_on_five, "X\n6\nX\n"),
        ("{ { 1~2,5c\\X\n} }", ends_on_five, "X\n6\nX\n"),
        (r"1~2,4c\X", ends_on_four, "X\nX\n6\nX\n"),
        ("{ { 1~2,4c\\X\n} }", ends_on_four, "X\nX\n6\nX\n"),
        (
            r"2~5,6c\X",
            &[
                (2, deleted),
                (3, deleted),
                (4, deleted),
                (5, deleted),
                (6, modified),
                (7, modified),
            ],
            "1\nX\nX\n",
        ),
        (
            r"5~2,4c\X",
            &[(5, modified), (7, modified)],
            "1\n2\n3\n4\nX\n6\nX\n",
        ),
        (r"1~2,10c\X", open_through_eof.as_slice(), ""),
        ("{ { 2~2,10c\\X\n} }", &open_through_eof[1..], "1\n"),
        (
            r"2~2,$c\X",
            &[
                (2, deleted),
                (3, deleted),
                (4, deleted),
                (5, deleted),
                (6, deleted),
                (7, modified),
            ],
            "1\nX\n",
        ),
        ("1,5{ 1~2,10c\\X\n}", &open_through_eof[..5], "6\n7\n"),
        ("1,5{ 1~2,$c\\X\n}", &open_through_eof[..5], "6\n7\n"),
        (
            "1,6{ 2,4{ 1~2,$c\\X\n} }; 6,7{ 1~2,$c\\Y\n}",
            &[(3, deleted), (4, deleted), (7, modified)],
            "1\n2\n5\n6\nY\n",
        ),
        (
            "/^[135]$/{ 1~2,$c\\X\n}",
            &[(1, deleted), (3, deleted), (5, deleted)],
            "2\n4\n6\n7\n",
        ),
    ] {
        let file = write_file(dir, "input", input);
        let preview = sedx_isolated(dir)
            .args(["--streaming", "--dry-run", "--json", script])
            .arg(&file)
            .assert()
            .success();
        let json: serde_json::Value = serde_json::from_slice(&preview.get_output().stdout).unwrap();
        let report = &json["files"][0];
        assert_eq!(report["is_streaming"], true);
        let edited: Vec<_> = report["changes"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|change| change["change_type"] != "unchanged")
            .map(|change| {
                (
                    change["line_number"].as_u64().unwrap(),
                    change["change_type"].as_str().unwrap(),
                )
            })
            .collect();
        let mut removed = 0;
        let expected_positions: Vec<_> = expected_edits
            .iter()
            .map(|&(source, kind)| {
                if kind == deleted {
                    removed += 1;
                    (source, kind)
                } else {
                    (source - removed, kind)
                }
            })
            .collect();
        assert_eq!(edited, expected_positions, "{script}");
        assert_eq!(read_file(&file), input);

        sedx_isolated(dir)
            .args(["--streaming", "--force", "--no-backup", script])
            .arg(&file)
            .assert()
            .success();
        assert_eq!(read_file(&file), expected_output, "{script}");
    }
}

#[test]
fn grouped_stepped_change_preserves_quiet_print_order() {
    let home = TempDir::new().unwrap();
    let input = "1\n2\n3\n4\n5\n6\n7\n";
    let file = write_file(home.path(), "input", input);
    let script = "p; 1,5{ 1~2,$c\\X\n}; p";
    let preview = sedx_isolated(home.path())
        .args(["--streaming", "-n", "--dry-run", "--json", script])
        .arg(&file)
        .assert()
        .success();

    let json: serde_json::Value = serde_json::from_slice(&preview.get_output().stdout).unwrap();
    let report = &json["files"][0];
    assert_eq!(report["is_streaming"], true);
    assert_eq!(
        report["printed_lines"],
        serde_json::json!(["1", "2", "3", "4", "5", "6", "6", "7", "7"])
    );
    assert_eq!(read_file(&file), input);

    sedx_isolated(home.path())
        .args(["--streaming", "-n", "--force", "--no-backup", script])
        .arg(&file)
        .assert()
        .success();
    assert_eq!(read_file(&file), "1\n2\n3\n4\n5\n6\n6\n7\n7\n");
}

#[test]
fn stepped_change_leaves_the_range_open_at_unterminated_eof() {
    let parser = Parser::new(RegexFlavor::PCRE);
    let commands = parser.parse(r"1~2,10c\X").unwrap();
    let mut processor = StreamProcessor::new(commands);
    let mut output = Vec::new();

    processor
        .process_reader_to_writer(&b"1\n2\n3"[..], &mut output, "reader")
        .unwrap();

    assert!(output.is_empty());
}

#[test]
fn reused_stream_processor_starts_with_closed_ranges() {
    let parser = Parser::new(RegexFlavor::PCRE);
    let commands = parser.parse("/OPEN/,/END/s/x/y/; /OPEN/,3s/a/b/").unwrap();
    let mut processor = StreamProcessor::new(commands);
    processor
        .process_reader_to_writer(Cursor::new("OPEN\n"), Vec::new(), "first")
        .unwrap();
    let mut output = Vec::new();
    processor
        .process_reader_to_writer(Cursor::new("xa\n"), &mut output, "second")
        .unwrap();
    assert_eq!(output, b"xa\n");
}

#[test]
fn stream_reader_validates_unreached_addresses_before_writing() {
    let parser = Parser::new(RegexFlavor::PCRE);
    let commands = parser.parse("999,/[bad/p").unwrap();
    let mut output = Vec::new();
    let error = StreamProcessor::new(commands)
        .process_reader_to_writer(Cursor::new("foo\n"), &mut output, "input")
        .err()
        .unwrap();
    assert!(error.to_string().contains("Invalid regex address"));
    assert!(output.is_empty());
}

#[test]
fn streaming_transliteration_updates_the_group_pattern_space() {
    // GNU sed on ab, ab, c (without terminal LF) emits bc, ab, c.
    let commands = Parser::new(RegexFlavor::BRE).parse("1{y;ab;bc;;}").unwrap();
    let mut processor = StreamProcessor::with_regex_flavor(commands, RegexFlavor::BRE);
    let mut output = Vec::new();

    processor
        .process_reader_to_writer(Cursor::new(b"ab\nab\nc"), &mut output, "stdin")
        .unwrap();

    assert_eq!(output, b"bc\nab\nc");
}

#[test]
fn streaming_report_keeps_print_and_context_order() {
    let home = TempDir::new().unwrap();
    let input = "keep\nfoo\nkeep\nfoo\nkeep\n".repeat(513);
    let path = write_file(home.path(), "report-input", &input);
    let script = "p; s/foo/bar/";
    let run = |json: bool| {
        let mut command = sedx_isolated(home.path());
        command.args(["-B", "--streaming", "--dry-run", "--context", "1"]);
        if json {
            command.arg("--json");
        }
        command.arg(script).arg(&path).assert().success()
    };

    let result = run(true);
    let report: serde_json::Value = serde_json::from_slice(&result.get_output().stdout).unwrap();
    let report = &report["files"][0];
    assert_eq!(
        report["printed_lines"],
        serde_json::json!(input.lines().collect::<Vec<_>>())
    );
    let changes = report["changes"].as_array().unwrap();
    assert_eq!(changes.len(), input.lines().count());
    for (index, (change, line)) in changes.iter().zip(input.lines()).enumerate() {
        let (kind, content, before) = if line == "foo" {
            ("modified", "bar", Some("foo"))
        } else {
            ("unchanged", "keep", None)
        };
        assert_eq!(
            *change,
            serde_json::json!({
                "line_number": index + 1,
                "change_type": kind,
                "content": content,
                "old_content": before,
            })
        );
    }
    assert_eq!(report["summary"]["total"], 1026);

    let result = run(false);
    let text = std::str::from_utf8(&result.get_output().stdout).unwrap();
    assert!(text.contains(&format!(
        "{input}{}\nL1: = keep\nL2: ~ bar\n",
        path.canonicalize().unwrap().display()
    )));
    assert!(text.ends_with("\nTotal: 1026 changes (1026 modified, 0 added, 0 deleted)\n"));
    assert_eq!(std::fs::read(path).unwrap(), input.as_bytes());
}

#[cfg(target_os = "linux")]
#[test]
fn print_spool_failure_preserves_pending_rewrite() {
    use std::{io, os::unix::process::CommandExt, process::Command};

    let home = TempDir::new().unwrap();
    let dir = home.path();
    let input = "foo\n".repeat(64);
    let path = write_file(dir, "input", &input);
    // The rewrite and its change spool fit. The explicit prints do not.
    let script = format!("{}s/foo/bar/", "p;".repeat(40));

    for json in [false, true] {
        let mut command = Command::new(env!("CARGO_BIN_EXE_sedx"));
        command
            .env("LC_ALL", "C")
            .env("NO_COLOR", "1")
            .env("SEDX_HOME", dir)
            .env("TMPDIR", dir)
            .args(["-B", "--streaming", "--no-backup", "--force"]);
        if json {
            command.arg("--json");
        }
        command.arg(&script).arg(&path);
        // SAFETY: Only async-signal-safe operations run before exec.
        unsafe {
            command.pre_exec(|| {
                let limit = libc::rlimit {
                    rlim_cur: 4096,
                    rlim_max: 4096,
                };
                if libc::signal(libc::SIGXFSZ, libc::SIG_IGN) == libc::SIG_ERR
                    || libc::setrlimit(libc::RLIMIT_FSIZE, &limit) != 0
                {
                    return Err(io::Error::last_os_error());
                }
                Ok(())
            });
        }
        let output = command.output().unwrap();
        assert_eq!(output.status.code(), Some(1));
        assert!(String::from_utf8_lossy(&output.stderr).contains("File too large"));
        if json {
            assert_eq!(
                serde_json::from_slice::<serde_json::Value>(&output.stdout).unwrap(),
                serde_json::json!({"expression": script, "files": []})
            );
        } else {
            assert!(output.stdout.is_empty());
        }
        assert_eq!(std::fs::read(&path).unwrap(), input.as_bytes());
        assert_eq!(std::fs::read_dir(dir).unwrap().count(), 1);
    }
}
