mod common;

use common::{read_file, sedx_isolated, write_file};
use sedx::{cli::RegexFlavor, file_processor::FileProcessor, parser::parse_sed_expression};
use tempfile::TempDir;

#[test]
fn negated_step_start_change_matches_gnu_sed() {
    let home = TempDir::new().unwrap();
    let dir = home.path();
    let five = "1\n2\n3\n4\n5\n";
    let eight = "1\n2\n3\n4\n5\n6\n7\n8\n";
    // Expected bytes from GNU sed 4.10 under LC_ALL=C.
    for (script, input, expected, modified) in [
        (r"1~2,4!c\X", five, five, &[][..]),
        (r"1~2,$!c\X", five, five, &[]),
        ("{ { 1~2,4!c\\X\n} }", five, five, &[]),
        ("{ { 1~2,$!c\\X\n} }", five, five, &[]),
        (r"1~2,4!c\X", eight, "1\n2\n3\n4\n5\nX\n7\nX\n", &[6, 8]),
        (r"2~3,7!c\X", eight, "X\n2\n3\n4\n5\n6\n7\n8\n", &[1]),
        (
            "4!{ { 1~2,4!c\\X\n} }",
            eight,
            "1\n2\n3\n4\nX\nX\n7\nX\n",
            &[5, 6, 8],
        ),
        (
            "2,7{ { 3~2,$!c\\X\n} }",
            eight,
            "1\nX\n3\n4\n5\n6\n7\n8\n",
            &[2],
        ),
        (r"3~2,$!c\X", "1\n2", "X\nX\n", &[1, 2]),
        (r"1~2,$!c\X", "", "", &[]),
    ] {
        for dialect in ["-B", "-E"] {
            sedx_isolated(dir)
                .env("LC_ALL", "C")
                .args([dialect, script])
                .write_stdin(input)
                .assert()
                .success()
                .stdout(expected)
                .stderr("");
            for (mode, streaming) in [("--streaming", true), ("--no-streaming", false)] {
                let file = write_file(dir, "step-change.txt", input);
                let preview = sedx_isolated(dir)
                    .env("LC_ALL", "C")
                    .args([dialect, mode, "--dry-run", "--json", script])
                    .arg(&file)
                    .assert()
                    .success()
                    .stderr("");
                let json: serde_json::Value =
                    serde_json::from_slice(&preview.get_output().stdout).unwrap();
                let report = &json["files"][0];
                assert_eq!(report["is_streaming"], streaming, "{script}");
                let changes: Vec<_> = report["changes"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .filter(|change| change["change_type"] != "unchanged")
                    .map(|change| {
                        assert_eq!(change["change_type"], "modified", "{mode} {script}");
                        assert_eq!(change["content"], "X", "{mode} {script}");
                        let number = change["line_number"].as_u64().unwrap();
                        assert_eq!(change["old_content"], number.to_string(), "{mode} {script}");
                        number
                    })
                    .collect();
                assert_eq!(changes, modified, "{mode} {script}");
                assert_eq!(std::fs::read(&file).unwrap(), input.as_bytes());
                sedx_isolated(dir)
                    .env("LC_ALL", "C")
                    .args([dialect, mode, "--force", "--no-backup", script])
                    .arg(&file)
                    .assert()
                    .success()
                    .stderr("");
                assert_eq!(
                    std::fs::read(&file).unwrap(),
                    expected.as_bytes(),
                    "{mode} {script}"
                );
            }
        }
    }
}

#[test]
fn negated_step_change_previews_preserve_source_lines_and_final_lf() {
    let home = TempDir::new().unwrap();
    let dir = home.path();
    let five = "1\n2\n3\n4\n5\n";
    let six = "1\n2\n3\n4\n5\n6\n";
    let eight = "1\n2\n3\n4\n5\n6\n7\n8\n";

    // Expected output bytes from GNU sed 4.10 under LC_ALL=C.
    for (script, input, quiet, expected, modified, deleted) in [
        (
            r"1~2,4!c\X",
            six,
            false,
            "1\n2\n3\n4\n5\nX\n",
            &[6][..],
            &[][..],
        ),
        (r"1~2,$!c\X", six, false, six, &[], &[]),
        (r"1~2,4!c\X", six, true, "X\n", &[6], &[1, 2, 3, 4, 5]),
        (
            "4!{ { 1~2,4!c\\X\n} }",
            five,
            true,
            "X\n",
            &[5],
            &[1, 2, 3, 4],
        ),
        (
            "4d; { { 1~2,4!c\\X\n} }",
            eight,
            false,
            "1\n2\n3\nX\nX\n7\nX\n",
            &[5, 6, 8],
            &[4],
        ),
        (r"2~2,$!c\X", "X", false, "X\n", &[1], &[]),
        (r"2~2,4!c\X", "X", false, "X\n", &[1], &[]),
        ("{ { 2~2,$!c\\X\n} }", "X", true, "X\n", &[1], &[]),
        ("{ { 2~2,4!c\\X\n} }", "X", false, "X\n", &[1], &[]),
        (r"2~2,$!c\X", "X\n", false, "X\n", &[], &[]),
        (r"2~2,4!c\X", "X\n", true, "X\n", &[], &[]),
    ] {
        for dialect in ["-B", "-E"] {
            let options = quiet.then_some("-n");
            sedx_isolated(dir)
                .env("LC_ALL", "C")
                .arg(dialect)
                .args(options)
                .arg(script)
                .write_stdin(input)
                .assert()
                .success()
                .stdout(expected)
                .stderr("");

            for mode in ["--streaming", "--no-streaming"] {
                let file = write_file(dir, "step-change.txt", input);
                let preview = sedx_isolated(dir)
                    .env("LC_ALL", "C")
                    .args([dialect, mode, "--dry-run", "--json"])
                    .args(options)
                    .arg(script)
                    .arg(&file)
                    .assert()
                    .success()
                    .stderr("");
                let json: serde_json::Value =
                    serde_json::from_slice(&preview.get_output().stdout).unwrap();
                let expected_modified: Vec<_> = modified
                    .iter()
                    .map(|&source| {
                        let output = source - deleted.iter().filter(|&&line| line < source).count();
                        (output, input.lines().nth(source - 1).unwrap())
                    })
                    .collect();
                let mut found_modified = Vec::new();
                let mut found_deleted = Vec::new();
                for change in json["files"][0]["changes"].as_array().unwrap() {
                    let number = change["line_number"].as_u64().unwrap() as usize;
                    match change["change_type"].as_str().unwrap() {
                        "modified" => {
                            assert_eq!(change["content"], "X", "{mode} {script}");
                            found_modified.push((number, change["old_content"].as_str().unwrap()));
                        }
                        "deleted" => {
                            let original = input.lines().nth(number - 1).unwrap();
                            assert_eq!(change["content"], original, "{mode} {script}");
                            found_deleted.push(number);
                        }
                        "unchanged" => {}
                        kind => panic!("unexpected {kind} in {mode} {script}"),
                    }
                }
                assert_eq!(found_modified, expected_modified, "{mode} {script}");
                assert_eq!(found_deleted, deleted, "{mode} {script}");
                assert_eq!(std::fs::read(&file).unwrap(), input.as_bytes());

                sedx_isolated(dir)
                    .env("LC_ALL", "C")
                    .args([dialect, mode, "--force", "--no-backup"])
                    .args(options)
                    .arg(script)
                    .arg(&file)
                    .assert()
                    .success()
                    .stderr("");
                assert_eq!(
                    std::fs::read(&file).unwrap(),
                    expected.as_bytes(),
                    "{mode} {script}"
                );
            }
        }
    }
}

#[test]
fn no_streaming_pattern_range_delete_removes_middle_lines() {
    let home = TempDir::new().unwrap();
    let dir = home.path();
    let file = write_file(dir, "range.txt", "AAA\nSTART\nBBB\nEND\nCCC\n");

    sedx_isolated(dir)
        .args([
            "--no-backup",
            "--force",
            "--no-streaming",
            "/START/,/END/d",
            file.to_str().unwrap(),
        ])
        .assert()
        .success();

    assert_eq!(read_file(&file), "AAA\nCCC\n");
}

#[test]
fn change_uses_the_effective_range_end_in_memory() {
    let home = TempDir::new().unwrap();
    let dir = home.path();
    for (script, input, expected) in [
        (
            r"4,2c\replacement",
            "one\ntwo\nthree\nfour\nfive\n",
            "one\ntwo\nthree\nreplacement\nfive\n",
        ),
        (
            r"/MARK/,/MARK/c\replacement",
            "before\nMARK\nmiddle\nMARK\nafter\n",
            "before\nreplacement\nafter\n",
        ),
        (
            "{ /MARK/,/MARK/c\\replacement\n}",
            "MARK\nfirst\nMARK\ngap\nMARK\nsecond\nMARK\nafter\n",
            "replacement\ngap\nreplacement\nafter\n",
        ),
        (
            r"/MARK/,/MARK/!c\replacement",
            "before\nMARK\nmiddle\nMARK\nafter\n",
            "replacement\nMARK\nmiddle\nMARK\nreplacement\n",
        ),
    ] {
        sedx_isolated(dir)
            .args(["--no-streaming", script])
            .write_stdin(input)
            .assert()
            .success()
            .stdout(expected);

        let file = write_file(dir, "change.txt", input);
        sedx_isolated(dir)
            .args([
                "--no-streaming",
                "--force",
                "--no-backup",
                script,
                file.to_str().unwrap(),
            ])
            .assert()
            .success();
        assert_eq!(read_file(&file), expected, "{script}");
    }
}

#[test]
fn duplicate_pattern_ranges_do_not_share_in_memory_state() {
    let home = TempDir::new().unwrap();
    sedx_isolated(home.path())
        .args(["-n", "--no-streaming", "/START/,/END/p; /START/,/END/p"])
        .write_stdin("AAA\nSTART\nBBB\nEND\nCCC\n")
        .assert()
        .success()
        .stdout("START\nSTART\nBBB\nBBB\nEND\nEND\n");
}

#[test]
fn duplicate_line_ranges_do_not_share_in_memory_state() {
    let home = TempDir::new().unwrap();
    sedx_isolated(home.path())
        .args(["-n", "--no-streaming", "2,4p; 2,4p"])
        .write_stdin("a\nb\nc\nd\ne\n")
        .assert()
        .success()
        .stdout("b\nb\nc\nc\nd\nd\n");
}

#[test]
fn grouped_duplicate_pattern_ranges_do_not_share_in_memory_state() {
    let home = TempDir::new().unwrap();
    sedx_isolated(home.path())
        .args(["-n", "--no-streaming", "{ /START/,/END/p; /START/,/END/p }"])
        .write_stdin("AAA\nSTART\nBBB\nEND\nCCC\n")
        .assert()
        .success()
        .stdout("START\nSTART\nBBB\nBBB\nEND\nEND\n");
}

#[test]
fn grouped_duplicate_line_ranges_do_not_share_in_memory_state() {
    let home = TempDir::new().unwrap();
    sedx_isolated(home.path())
        .args(["-n", "--no-streaming", "{ 2,4p; 2,4p }"])
        .write_stdin("one\ntwo\nthree\nfour\nfive\n")
        .assert()
        .success()
        .stdout("two\ntwo\nthree\nthree\nfour\nfour\n");
}

#[test]
fn grouped_same_pattern_range_uses_normal_in_memory_range_state() {
    let home = TempDir::new().unwrap();
    sedx_isolated(home.path())
        .args(["-n", "--no-streaming", "{ /MARK/,/MARK/p }"])
        .write_stdin("before\nMARK\nmiddle\nMARK\nafter\n")
        .assert()
        .success()
        .stdout("MARK\nmiddle\nMARK\n");
}

#[test]
fn same_pattern_range_uses_normal_in_memory_range_state() {
    let home = TempDir::new().unwrap();
    sedx_isolated(home.path())
        .args(["-n", "--no-streaming", "/MARK/,/MARK/p"])
        .write_stdin("before\nMARK\nmiddle\nMARK\nafter\n")
        .assert()
        .success()
        .stdout("MARK\nmiddle\nMARK\n");
}

#[test]
fn reversed_line_range_matches_only_start_line_in_memory() {
    let home = TempDir::new().unwrap();
    sedx_isolated(home.path())
        .args(["-n", "--no-streaming", "4,2p"])
        .write_stdin("one\ntwo\nthree\nfour\nfive\n")
        .assert()
        .success()
        .stdout("four\n");
}

#[test]
fn stdin_uses_in_memory_ranges_even_with_streaming_requested() {
    let home = TempDir::new().unwrap();
    sedx_isolated(home.path())
        .args(["--streaming", "/START/,/END/d"])
        .write_stdin("AAA\nSTART\nBBB\nEND\nCCC\n")
        .assert()
        .success()
        .stdout("AAA\nCCC\n");
}

#[test]
fn nested_group_addresses_and_sibling_ranges_are_independent() {
    let home = TempDir::new().unwrap();
    sedx_isolated(home.path())
        .args([
            "-n",
            "{ { /MARK/,/MARK/p; /outside/p }; { /MARK/,/MARK/p } }",
        ])
        .write_stdin("outside\nMARK\nmiddle\nMARK\nafter\n")
        .assert()
        .success()
        .stdout("outside\nMARK\nMARK\nmiddle\nmiddle\nMARK\nMARK\n");
}

#[test]
fn mixed_ranges_and_negation_include_the_correct_boundaries() {
    let home = TempDir::new().unwrap();
    let input = "before\nOPEN\nOPEN\nCLOSE\ngap\nOPEN\ninside\nCLOSE\nafter\n";
    for (script, expected) in [
        (
            "/OPEN/,/CLOSE/p",
            "OPEN\nOPEN\nCLOSE\nOPEN\ninside\nCLOSE\n",
        ),
        ("2,/CLOSE/p", "OPEN\nOPEN\nCLOSE\n"),
        ("2,/OPEN/p", "OPEN\nOPEN\n"),
        ("/OPEN/,4p", "OPEN\nOPEN\nCLOSE\nOPEN\n"),
        (
            "/OPEN/,$p",
            "OPEN\nOPEN\nCLOSE\ngap\nOPEN\ninside\nCLOSE\nafter\n",
        ),
        ("/OPEN/,+2p", "OPEN\nOPEN\nCLOSE\nOPEN\ninside\nCLOSE\n"),
        ("/OPEN/,/CLOSE/!p", "before\ngap\nafter\n"),
        (
            "4,2!p",
            "before\nOPEN\nOPEN\ngap\nOPEN\ninside\nCLOSE\nafter\n",
        ),
    ] {
        sedx_isolated(home.path())
            .args(["-n", script])
            .write_stdin(input)
            .assert()
            .success()
            .stdout(expected);
    }
}

#[test]
fn same_line_branch_reentry_can_close_an_open_regex_range() {
    let home = TempDir::new().unwrap();
    sedx_isolated(home.path())
        .args([
            "-n",
            ":again; /MARK/,/MARK|mark/p; /MARK/{s/MARK/mark/; b again}",
        ])
        .write_stdin("outside\nMARK\nmiddle\nMARK\nafter\n")
        .assert()
        .success()
        .stdout("MARK\nmark\nMARK\nmark\n");
}

#[test]
fn grouped_and_ungrouped_ranges_edit_and_print_across_files() {
    let home = TempDir::new().unwrap();
    let dir = home.path();
    for script in [
        "/OPEN/,/CLOSE/s/item/changed/; /OPEN/,/CLOSE/p; /DROP/,/STOP/d",
        "{ /OPEN/,/CLOSE/{s/item/changed/; p}; /DROP/,/STOP/{d} }",
    ] {
        let first = write_file(dir, "first", "item\nDROP\nitem\nSTOP\nOPEN\nitem\n");
        let second = write_file(dir, "second", "item\nOPEN\nitem\nCLOSE\nitem\n");
        sedx_isolated(dir)
            .args(["--no-backup", "--force", "--no-streaming", script])
            .arg(&first)
            .arg(&second)
            .assert()
            .success()
            .stdout(format!(
                "{}\nOPEN\nchanged\n{}\nOPEN\nchanged\nCLOSE\n",
                first.display(),
                second.display(),
            ));
        assert_eq!(read_file(&first), "item\nOPEN\nchanged\n");
        assert_eq!(read_file(&second), "item\nOPEN\nchanged\nCLOSE\nitem\n");
    }
}

#[test]
fn reusing_a_file_processor_discards_open_ranges() {
    let home = TempDir::new().unwrap();
    let first = write_file(home.path(), "first", "OPEN\nitem\n");
    let second = write_file(home.path(), "second", "item\nOPEN\nitem\nCLOSE\n");
    let commands = parse_sed_expression("{/OPEN/,/CLOSE/{s/item/changed/; p}}").unwrap();
    let mut processor = FileProcessor::with_regex_flavor(commands, RegexFlavor::PCRE);
    processor.apply_to_file(&first).unwrap();
    processor.apply_to_file(&second).unwrap();
    assert_eq!(read_file(&first), "OPEN\nchanged\n");
    assert_eq!(read_file(&second), "item\nOPEN\nchanged\nCLOSE\n");
}

#[test]
fn range_edits_and_quiet_prints_match_across_files_and_stdin() {
    let home = TempDir::new().unwrap();
    let dir = home.path();
    let input = "a\nb\nc\nb\ne\n";
    use Action::*;
    #[derive(Clone, Copy)]
    enum Action {
        Edit,
        Print,
        EditAndPrint,
    }
    for (action, script, expected) in [
        (Edit, "4,2d", "a\nb\nc\ne\n"),
        (Edit, "4,2!d", "b\n"),
        (Edit, r"4,2c\X", "a\nb\nc\nX\ne\n"),
        (Edit, "{ 4,2c\\X\n}", "a\nb\nc\nX\ne\n"),
        (Edit, r"/c/,+1c\X", "a\nb\nX\ne\n"),
        (Edit, r"/c/,1c\X", "a\nb\nX\nb\ne\n"),
        (Edit, r"2,4!c\X", "X\nb\nc\nb\nX\n"),
        (Print, "4,2p", "b\n"),
        (EditAndPrint, "s/b/B/;4,2p", "B\n"),
        (Print, "2!{ /a/,2p; }", "a\n"),
        (Edit, r"/b/,/b/c\X", "a\nX\ne\n"),
        (Print, "2,3p;2,3p", "b\nb\nc\nc\n"),
        (Print, "/b/,/b/p", "b\nc\nb\n"),
        (
            Print,
            "{ { /b/,/b/p; }; { /b/,/b/p; }; }",
            "b\nb\nc\nc\nb\nb\n",
        ),
        (Print, "{2,/c/p; /c/,4p;}", "b\nc\nc\nb\n"),
        (Print, "2,+2p", "b\nc\nb\n"),
        (Print, "2,4!p", "a\ne\n"),
        (Print, "/c/,$p", "c\nb\ne\n"),
    ] {
        let quiet = (!matches!(action, Edit)).then_some("-n");
        sedx_isolated(dir)
            .args(quiet)
            .arg(script)
            .write_stdin(input)
            .assert()
            .success()
            .stdout(expected);
        for (mode, streaming) in [("--streaming", true), ("--no-streaming", false)] {
            let file = write_file(dir, "input.txt", input);
            let preview = sedx_isolated(dir)
                .args(quiet)
                .args([mode, "--dry-run", "--json", script])
                .arg(&file)
                .assert()
                .success();
            let json: serde_json::Value =
                serde_json::from_slice(&preview.get_output().stdout).unwrap();
            let report = &json["files"][0];
            assert_eq!(report["is_streaming"], streaming, "{script}");
            if quiet.is_some() {
                assert_eq!(
                    report["printed_lines"],
                    serde_json::json!(expected.lines().collect::<Vec<_>>()),
                    "{mode} {script}"
                );
            } else {
                assert!(
                    report["summary"]["total"].as_u64().unwrap() > 0,
                    "{mode} {script}"
                );
            }
            assert_eq!(std::fs::read(&file).unwrap(), input.as_bytes());
            sedx_isolated(dir)
                .args(quiet)
                .args([mode, "--force", "--no-backup", script])
                .arg(&file)
                .assert()
                .success();
            assert_eq!(
                std::fs::read(file).unwrap(),
                expected.as_bytes(),
                "{mode} {script}"
            );
        }
    }
}

#[test]
fn hold_space_reads_preserve_file_bytes_and_print_snapshots() {
    let home = TempDir::new().unwrap();
    let dir = home.path();
    for (script, input, rewritten, prints) in [
        ("s/a/X/p;g", "aa\n", "\n", &["Xa"][..]),
        ("s/a/X/p;G", "aa\n", "Xa\n\n", &["Xa"][..]),
        ("G;s/a/X/p", "aa\n", "Xa\n\n", &["Xa\n"][..]),
        ("z;G", "aa\n", "\n\n", &[][..]),
        ("h;z;G", "aa\n", "\naa\n", &[][..]),
        ("z;g;p", "aa\n", "\n", &[""][..]),
        ("z;G;p", "aa\n", "\n\n", &["\n"][..]),
        ("h;z;g;p", "aa\n", "aa\n", &["aa"][..]),
        ("h;z;G;p", "aa\n", "\naa\n", &["\naa"][..]),
        ("h;s/a/b/;g;p", "aa\n", "aa\n", &["aa"][..]),
        ("h;s/a/b/;G;p", "aa\n", "ba\naa\n", &["ba\naa"][..]),
        (
            "h;z;h;s/^/b/;p;g;p;G;p",
            "aa\n",
            "\n\n",
            &["b", "", "\n"][..],
        ),
        ("x;G;p;x;g;p", "aa\n", "\naa\n", &["\naa", "\naa"][..]),
        (
            "1h;2g;3G;p",
            "aa\nbb\ncc\n",
            "aa\naa\ncc\naa\n",
            &["aa", "aa", "cc\naa"][..],
        ),
        ("2g;2G;p", "aa\n", "aa\n", &["aa"][..]),
        ("/wrong/{g;G};p", "aa\n", "aa\n", &["aa"][..]),
    ] {
        for script in [
            script.to_owned(),
            format!("{{ {script} }}"),
            format!("1,3{{ {script} }}"),
        ] {
            for (mode, streaming) in [("--streaming", true), ("--no-streaming", false)] {
                for quiet in [false, true] {
                    let file = write_file(dir, "hold.txt", input);
                    let quiet_flag = quiet.then_some("-n");
                    let context = format!("{mode} {quiet_flag:?} {script}");
                    for dry_run in [true, false] {
                        let output = sedx_isolated(dir)
                            .args([mode, "--json", "--force", "--no-backup"])
                            .args(quiet_flag)
                            .args(dry_run.then_some("--dry-run"))
                            .arg(&script)
                            .arg(&file)
                            .assert()
                            .success();
                        let json: serde_json::Value =
                            serde_json::from_slice(&output.get_output().stdout).unwrap();
                        let report = &json["files"][0];
                        assert_eq!(report["is_streaming"], streaming, "{context}");
                        assert_eq!(
                            report["printed_lines"],
                            serde_json::json!(prints),
                            "{context}"
                        );
                        let expected = if dry_run {
                            input.to_owned()
                        } else if quiet && prints.is_empty() {
                            String::new()
                        } else if quiet {
                            format!("{}\n", prints.join("\n"))
                        } else {
                            rewritten.to_owned()
                        };
                        assert_eq!(
                            std::fs::read(&file).unwrap(),
                            expected.as_bytes(),
                            "{context}"
                        );
                    }
                }
            }
        }
    }
}
