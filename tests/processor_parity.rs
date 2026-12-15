mod common;

use common::{read_file, sedx_isolated, write_file};
use sedx::{cli::RegexFlavor, file_processor::FileProcessor, parser::parse_sed_expression};
use tempfile::TempDir;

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
            "/OPEN/,/CLOSE/!!p",
            "OPEN\nOPEN\nCLOSE\nOPEN\ninside\nCLOSE\n",
        ),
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
fn same_line_branch_reentry_does_not_close_a_new_regex_range() {
    let home = TempDir::new().unwrap();
    sedx_isolated(home.path())
        .args([
            "-n",
            ":again; /MARK/,/MARK|mark/p; /MARK/{s/MARK/mark/; b again}",
        ])
        .write_stdin("outside\nMARK\nmiddle\nMARK\nafter\n")
        .assert()
        .success()
        .stdout("MARK\nmark\nmiddle\nMARK\n");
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
