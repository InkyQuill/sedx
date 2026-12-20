//! One end-to-end smoke test per `Command` variant. Catches parser↔executor
//! wiring bugs that unit tests cannot reach.

mod common;

use common::{read_file, sedx_isolated, write_file};
use tempfile::TempDir;

#[test]
fn pattern_address_insert_modifies_file() {
    // Regression: pattern-address i\/a\/c used to be routed to a streaming
    // path that silently dropped the command. Now routed to in-memory.
    let home = TempDir::new().unwrap();
    let input = home.path();
    let file = write_file(input, "in.txt", "alpha\nbravo\ncharlie\n");

    sedx_isolated(home.path())
        .args([r"/bravo/i\INSERTED", file.to_str().unwrap()])
        .assert()
        .success();

    assert_eq!(read_file(&file), "alpha\nINSERTED\nbravo\ncharlie\n");
}

#[test]
fn substitution_first_match_only_by_default() {
    common::sedx()
        .arg("s/foo/X/")
        .write_stdin("foo foo foo\n")
        .assert()
        .success()
        .stdout("X foo foo\n");
}

#[test]
fn slash_delimited_substitution_respects_pattern_addresses() {
    for (address, input, expected) in [
        ("/a/", "az\nbz\n", "aX\nbz\n"),
        ("/é/", "éz\nbz\n", "éX\nbz\n"),
        ("/és/", "ész\nbz\n", "ésX\nbz\n"),
    ] {
        common::sedx()
            .arg(format!("{address}s/z/X/"))
            .write_stdin(input)
            .assert()
            .success()
            .stdout(expected);
    }
}

#[test]
fn slash_delimited_substitution_with_unicode_address_in_both_file_modes() {
    let home = TempDir::new().unwrap();
    for mode in ["--streaming", "--no-streaming"] {
        let file = write_file(home.path(), "in.txt", "éz\nbz\n");

        sedx_isolated(home.path())
            .args([mode, "/é/s/z/X/"])
            .arg(&file)
            .assert()
            .success();

        assert_eq!(read_file(&file), "éX\nbz\n", "{mode}");
    }
}

#[test]
fn substitution_global_flag_replaces_all() {
    common::sedx()
        .arg("s/foo/X/g")
        .write_stdin("foo foo foo\n")
        .assert()
        .success()
        .stdout("X X X\n");
}

#[test]
fn substitution_case_insensitive_flag() {
    common::sedx()
        .arg("s/foo/X/i")
        .write_stdin("FOO Foo foo\n")
        .assert()
        .success()
        .stdout("X Foo foo\n");
}

#[test]
fn substitution_nth_match_flag() {
    common::sedx()
        .arg("s/foo/X/2")
        .write_stdin("foo foo foo\n")
        .assert()
        .success()
        .stdout("foo X foo\n");
}

#[test]
fn delete_by_line_range() {
    common::sedx()
        .arg("2,3d")
        .write_stdin("a\nb\nc\nd\n")
        .assert()
        .success()
        .stdout("a\nd\n");
}

#[test]
fn print_with_quiet_emits_only_addressed_lines() {
    common::sedx()
        .args(["-n", "2,3p"])
        .write_stdin("a\nb\nc\nd\n")
        .assert()
        .success()
        .stdout("b\nc\n");
}

#[test]
fn quit_prints_then_stops() {
    // `q` is a read-only command: it prints lines up to the quit point but
    // must NOT modify the file on disk.
    use tempfile::TempDir;
    let home = TempDir::new().unwrap();
    let original = "line 1\nline 2\nline 3\n";
    let file = common::write_file(home.path(), "in.txt", original);
    let output = common::sedx_isolated(home.path())
        .args(["2q", file.to_str().unwrap()])
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();
    let stdout = String::from_utf8_lossy(&output);
    // The printed output must contain the lines seen up to the quit point.
    assert!(
        stdout.contains("line 1"),
        "stdout should contain 'line 1', got: {stdout:?}"
    );
    assert!(
        stdout.contains("line 2"),
        "stdout should contain 'line 2', got: {stdout:?}"
    );
    // File on disk must be completely unchanged.
    assert_eq!(
        common::read_file(&file),
        original,
        "q is read-only: file must not be modified"
    );
}

#[test]
fn quit_without_print_stops_without_emitting_current_line() {
    common::sedx()
        .arg("2Q")
        .write_stdin("a\nb\nc\nd\n")
        .assert()
        .success()
        .stdout("a\n");
}

#[test]
fn insert_before_line() {
    use tempfile::TempDir;
    let home = TempDir::new().unwrap();
    let file = common::write_file(home.path(), "in.txt", "a\nb\nc\n");
    common::sedx_isolated(home.path())
        .args([r"2i\INSERTED", file.to_str().unwrap()])
        .assert()
        .success();
    assert_eq!(common::read_file(&file), "a\nINSERTED\nb\nc\n");
}

#[test]
fn stdin_insert_before_line() {
    common::sedx()
        .arg(r"2i\INSERTED")
        .write_stdin("a\nb\nc\n")
        .assert()
        .success()
        .stdout("a\nINSERTED\nb\nc\n");
}

#[test]
fn append_after_line() {
    use tempfile::TempDir;
    let home = TempDir::new().unwrap();
    let file = common::write_file(home.path(), "in.txt", "a\nb\nc\n");
    common::sedx_isolated(home.path())
        .args([r"2a\APPENDED", file.to_str().unwrap()])
        .assert()
        .success();
    assert_eq!(common::read_file(&file), "a\nb\nAPPENDED\nc\n");
}

#[test]
fn stdin_append_after_line() {
    common::sedx()
        .arg(r"2a\APPENDED")
        .write_stdin("a\nb\nc\n")
        .assert()
        .success()
        .stdout("a\nb\nAPPENDED\nc\n");
}

#[test]
fn change_single_line() {
    use tempfile::TempDir;
    let home = TempDir::new().unwrap();
    let file = common::write_file(home.path(), "in.txt", "a\nb\nc\n");
    common::sedx_isolated(home.path())
        .args([r"2c\REPLACED", file.to_str().unwrap()])
        .assert()
        .success();
    assert_eq!(common::read_file(&file), "a\nREPLACED\nc\n");
}

#[test]
fn stdin_change_single_line() {
    common::sedx()
        .arg(r"2c\REPLACED")
        .write_stdin("a\nb\nc\n")
        .assert()
        .success()
        .stdout("a\nREPLACED\nc\n");
}

#[test]
fn change_range_collapses_to_single_line() {
    // 2,3c\TEXT replaces both lines with one TEXT line (GNU-sed compatible).
    use tempfile::TempDir;
    let home = TempDir::new().unwrap();
    let file = common::write_file(home.path(), "in.txt", "a\nb\nc\nd\n");
    common::sedx_isolated(home.path())
        .args([r"2,3c\REPLACED", file.to_str().unwrap()])
        .assert()
        .success();
    assert_eq!(common::read_file(&file), "a\nREPLACED\nd\n");
}

#[test]
fn stdin_change_range_collapses_to_single_line() {
    common::sedx()
        .arg(r"2,3c\REPLACED")
        .write_stdin("a\nb\nc\nd\n")
        .assert()
        .success()
        .stdout("a\nREPLACED\nd\n");
}

#[test]
fn group_runs_inner_commands_in_order() {
    common::sedx()
        .arg("{s/a/A/g; s/b/B/g}")
        .write_stdin("ab\nba\n")
        .assert()
        .success()
        .stdout("AB\nBA\n");
}

#[test]
fn hold_copy_and_get() {
    // h at line 1 → hold="a"; g at line 3 → pattern = "a".
    common::sedx()
        .arg("1h; 3g")
        .write_stdin("a\nb\nc\n")
        .assert()
        .success()
        .stdout("a\nb\na\n");
}

#[test]
fn hold_append_and_get() {
    // H at 1,2 builds up hold space; g at 3 copies it back into pattern space.
    // GNU sed always adds the separator, including when hold space is empty.
    common::sedx()
        .arg("1,2H; 3g")
        .write_stdin("a\nb\nc\n")
        .assert()
        .success()
        .stdout("a\nb\n\na\nb\n");
}

#[test]
fn get_append_appends_hold_to_pattern() {
    // h at 1 → hold="a"; G at 3 → pattern="c\na".
    common::sedx()
        .arg("1h; 3G")
        .write_stdin("a\nb\nc\n")
        .assert()
        .success()
        .stdout("a\nb\nc\na\n");
}

#[test]
fn exchange_swaps_pattern_and_hold() {
    // 1h → hold="a"; 2x → pattern="a", hold="b"; 3x → pattern="b", hold="c".
    common::sedx()
        .arg("1h; 2x; 3x")
        .write_stdin("a\nb\nc\n")
        .assert()
        .success()
        .stdout("a\na\nb\n");
}

#[test]
fn next_advances_to_next_line() {
    // N appends next line to pattern space; s then operates across both.
    common::sedx()
        .arg(r"N; s/\n/ /")
        .write_stdin("a\nb\nc\nd\n")
        .assert()
        .success()
        .stdout("a b\nc d\n");
}

#[test]
fn print_first_line_of_pattern_space() {
    // Build 2-line pattern space with N, then P prints first line only.
    common::sedx()
        .arg("N; P; d")
        .write_stdin("a\nb\nc\nd\n")
        .assert()
        .success()
        .stdout("a\nc\n");
}

#[test]
fn delete_first_line_of_pattern_space_consumes_pairs() {
    // GNU sed: N at EOF must print pattern space, not drop it.
    // N;D on a 4-line file: pairs (a,b)→D keeps b, (b→c)… until pattern_space="d".
    // When N hits EOF on the last unpaired line, pattern space is flushed and script ends.
    common::sedx()
        .arg("N; D")
        .write_stdin("a\nb\nc\nd\n")
        .assert()
        .success()
        .stdout("d\n");
}

#[test]
fn n_at_eof_on_odd_input_prints_last_line() {
    // N; s/\n/ /  on 3 lines: a+N→"a\nb"→subst→"a b" (prints), then
    // pattern space = "c", N hits EOF → GNU sed flushes "c" and ends.
    common::sedx()
        .arg(r"N; s/\n/ /")
        .write_stdin("a\nb\nc\n")
        .assert()
        .success()
        .stdout("a b\nc\n");
}

#[test]
fn label_and_unconditional_branch() {
    // b skips to :end, so the second s/ is never applied to line 1.
    common::sedx()
        .arg(r":top; b end; s/a/A/; :end")
        .write_stdin("a\n")
        .assert()
        .success()
        .stdout("a\n");
}

#[test]
fn test_branch_fires_after_substitution() {
    // t end branches when the preceding s/ succeeded. Line "foo" matches
    // and skips the second s/. Line "bar" doesn't match → both s/ run.
    common::sedx()
        .arg(r"s/foo/FOO/; t end; s/bar/BAR/; :end")
        .write_stdin("foo\nbar\n")
        .assert()
        .success()
        .stdout("FOO\nBAR\n");
}

#[test]
fn test_false_branch_fires_when_no_substitution() {
    common::sedx()
        .arg(r"s/zzz/XXX/; T end; s/.*/unreachable/; :end")
        .write_stdin("abc\n")
        .assert()
        .success()
        .stdout("abc\n");
}

#[test]
fn read_file_appends_contents_after_address() {
    use tempfile::TempDir;
    let home = TempDir::new().unwrap();
    let data = common::write_file(home.path(), "extra.txt", "X1\nX2\n");

    common::sedx_isolated(home.path())
        .arg(format!("2r {}", data.to_str().unwrap()))
        .write_stdin("a\nb\nc\n")
        .assert()
        .success()
        .stdout("a\nb\nX1\nX2\nc\n");
}

#[test]
fn file_mode_read_file_appends_contents_after_address() {
    use tempfile::TempDir;
    let home = TempDir::new().unwrap();
    let dir = home.path();
    let input = common::write_file(dir, "in.txt", "a\nb\nc\n");
    let data = common::write_file(dir, "extra.txt", "X1\nX2\n");

    common::sedx_isolated(dir)
        .args([
            &format!("2r {}", data.to_str().unwrap()),
            input.to_str().unwrap(),
        ])
        .assert()
        .success();

    assert_eq!(common::read_file(&input), "a\nb\nX1\nX2\nc\n");
}

#[test]
fn write_file_captures_pattern_space() {
    use tempfile::TempDir;
    let home = TempDir::new().unwrap();
    let dir = home.path();
    let input = common::write_file(dir, "in.txt", "alpha\nbravo\n");

    common::sedx_isolated(dir)
        .current_dir(dir)
        .args(["/bravo/w captured.txt", input.to_str().unwrap()])
        .assert()
        .success();

    assert_eq!(common::read_file(&dir.join("captured.txt")), "bravo\n");
}

#[test]
fn read_line_reads_one_line_per_match() {
    use tempfile::TempDir;
    let home = TempDir::new().unwrap();
    let data = common::write_file(home.path(), "data.txt", "Z1\nZ2\nZ3\n");

    common::sedx_isolated(home.path())
        .arg(format!("R {}", data.to_str().unwrap()))
        .write_stdin("a\nb\nc\n")
        .assert()
        .success()
        .stdout("a\nZ1\nb\nZ2\nc\nZ3\n");
}

#[test]
fn file_mode_read_line_reads_one_line_per_match() {
    use tempfile::TempDir;
    let home = TempDir::new().unwrap();
    let dir = home.path();
    let input = common::write_file(dir, "in.txt", "a\nb\nc\n");
    let data = common::write_file(dir, "data.txt", "Z1\nZ2\nZ3\n");

    common::sedx_isolated(dir)
        .args([
            &format!("R {}", data.to_str().unwrap()),
            input.to_str().unwrap(),
        ])
        .assert()
        .success();

    assert_eq!(common::read_file(&input), "a\nZ1\nb\nZ2\nc\nZ3\n");
}

#[test]
fn write_first_line_captures_first_line_of_pattern_space() {
    use tempfile::TempDir;
    let home = TempDir::new().unwrap();
    let dir = home.path();
    let out = dir.join("first.txt");
    let input = common::write_file(dir, "in.txt", "a\nb\nc\nd\n");

    common::sedx_isolated(dir)
        .args([
            &format!("N; W {}", out.to_str().unwrap()),
            input.to_str().unwrap(),
        ])
        .assert()
        .success();

    // N joins pairs into pattern space; W writes only the first line of each.
    assert_eq!(common::read_file(&out), "a\nc\n");
}

#[test]
fn print_line_number_emits_1_indexed_number() {
    common::sedx()
        .arg("=")
        .write_stdin("a\nb\nc\n")
        .assert()
        .success()
        .stdout("1\na\n2\nb\n3\nc\n");
}

#[test]
fn print_filename_emits_current_input_path() {
    use tempfile::TempDir;
    let home = TempDir::new().unwrap();
    let dir = home.path();
    let input = common::write_file(dir, "named.txt", "only\n");

    common::sedx_isolated(dir)
        .args(["--dry-run", "F", input.to_str().unwrap()])
        .assert()
        .success()
        .stdout(predicates::str::contains("named.txt"));
}

#[test]
fn clear_pattern_space_drops_content() {
    // z clears, so the following s/ has nothing to match; line becomes empty.
    common::sedx()
        .arg("z; s/^$/CLEARED/")
        .write_stdin("anything\n")
        .assert()
        .success()
        .stdout("CLEARED\n");
}

#[test]
fn substitution_bytes_match_across_processors() {
    let home = TempDir::new().unwrap();
    for (flavor, script, input, expected) in [
        ("", "s/a/X/2g", "aaa\n", "aXX\n"),
        ("", r"s/(a)/[$1]/2g", "aaa\n", "a[a][a]\n"),
        ("", r"s/(a)/[$&]/12", "aaa\n", "aaa\n"),
        ("", r"s&foo&$\&&", "foo\n", "$&\n"),
        ("", r"s1(a)1$\11", "a\n", "$1\n"),
        ("", r"s2(a)2$1\22", "a\n", "a2\n"),
        ("", r"s1(a)1\x24\1\\n\1\n1", "a\n", "$1\\n1\n\n"),
        ("", r"s}(a)}${1\}}", "a\n", "${1}\n"),
        ("", r"s/(a)/$01:${01}:$0:$&x/", "a\n", "a:a:a:ax\n"),
        ("", r"s/foo/$\&/", "foo\n", "$&\n"),
        (
            "",
            r"s/foo/$&:$$&:$$\&:$$$\&:\$\&/",
            "foo\n",
            "foo:$&:$&:$$&:$&\n",
        ),
        ("", r"s/foo/$\&\//", "foo\n", "$&/\n"),
        ("", r"s/(a)/$\1/", "a\n", "$a\n"),
        ("", r"s/(a)/$\1/2g", "aaa\n", "a$a$a\n"),
        ("", r"s/(a)/$\1\//", "a\n", "$a/\n"),
        (
            "",
            r"s/(a)/$\10_:$$\1:$$$\1:\$\1:$1\1:$\0/",
            "a\n",
            "$a0_:$a:$$a:$a:aa:$a\n",
        ),
        ("-B", r"s/\(a\)/$\1/", "a\n", "$a\n"),
        ("-E", r"s/(a)/$\1/", "a\n", "$a\n"),
        ("-B", r"s/\(a\)/\x24\1/", "a\n", "$a\n"),
        ("-E", r"s/(a)/\x24\1/", "a\n", "$a\n"),
        ("-E", r"s/(a)/\x241/", "a\n", "$1\n"),
        ("-E", r"s/(a)/\u0024&/2g", "aaa\n", "a0024a0024a\n"),
        ("-E", r"s/(a)/\x26\1/", "a\n", "&a\n"),
        (
            "",
            r"s/(a)/\x24$1:$\x31:$1\x32:$$\x24/",
            "a\n",
            "$a:$1:a2:$$\n",
        ),
        ("-E", r"s/(a)/\x24\1\//", "a\n", "$a/\n"),
        ("-B", r"s/foo/$\&/", "foo\n", "$&\n"),
        ("-E", r"s/foo/$\&/", "foo\n", "$&\n"),
        ("-E", r"s&(a)&\1\&&", "a\n", "a&\n"),
        ("-B", r"s1\(a\)1&\11", "a\n", "a1\n"),
        ("", r"s/^/X/1g", "abc\n", "Xabc\n"),
        ("", r"s§a\§b§x\§y;z§;s/z/Z/", "a§b\n", "x§y;Z\n"),
        ("-E", r"s/(a)/\10_\1x/2i", "aAa\n", "aA0_Axa\n"),
        ("-E", r"s/foo/[&]\n\\n/", "foo\n", "[foo]\n\\n\n"),
        ("-B", r"s/\(a\)/\&\1$1/g", "aa\n", "&a$1&a$1\n"),
        ("-B", r"s/\\/X/g", "a\\b\n", "aXb\n"),
        ("-B", r"s|a\|b|X|", "a|b\n", "X\n"),
        ("-E", r"s|a\|b|X|", "a|b\n", "X|b\n"),
        (
            "-E",
            r"s/(a)/[\1]/10g",
            "aaaaaaaaaaa\n",
            "aaaaaaaaa[a][a]\n",
        ),
        ("", r"s/(a)/[$1]/10", "aaaaaaaaaa\n", "aaaaaaaaa[a]\n"),
    ] {
        let args = || [flavor, script].into_iter().filter(|arg| !arg.is_empty());
        sedx_isolated(home.path())
            .args(args())
            .write_stdin(input)
            .assert()
            .success()
            .stdout(expected);
        for mode in ["--streaming", "--no-streaming"] {
            let path = write_file(home.path(), "input", input);
            let output = sedx_isolated(home.path())
                .args([mode, "--json"])
                .args(args())
                .arg(&path)
                .assert()
                .success();
            let json: serde_json::Value =
                serde_json::from_slice(&output.get_output().stdout).unwrap();
            assert_eq!(json["files"][0]["is_streaming"], mode == "--streaming");
            assert_eq!(
                std::fs::read(&path).unwrap(),
                expected.as_bytes(),
                "{mode} {script}"
            );
        }
    }
}

#[test]
fn substitution_print_reports_expanded_captures_once_per_changed_line() {
    let home = TempDir::new().unwrap();
    let script = r"s/(a)/[\1]/2gIp";
    sedx_isolated(home.path())
        .args(["-n", "-E", script])
        .write_stdin("aaA\nx\n")
        .assert()
        .success()
        .stdout("a[a][A]\n");
    for mode in ["--streaming", "--no-streaming"] {
        let file = write_file(home.path(), "input", "aaA\nx\n");
        let output = sedx_isolated(home.path())
            .args([mode, "--json", "-E", script])
            .arg(&file)
            .assert()
            .success();
        let json: serde_json::Value = serde_json::from_slice(&output.get_output().stdout).unwrap();
        assert_eq!(
            json["files"][0]["printed_lines"],
            serde_json::json!(["a[a][A]"])
        );
        assert_eq!(std::fs::read(file).unwrap(), b"a[a][A]\nx\n");
    }
}

#[test]
fn numbered_global_substitution_has_the_same_text_diff_in_both_modes() {
    let home = TempDir::new().unwrap();
    for mode in ["--streaming", "--no-streaming"] {
        let path = write_file(home.path(), "input", "aaa\n");
        let expected = format!(
            "{}\nL1: ~ aXX\n\nTotal: 1 changes (1 modified, 0 added, 0 deleted)\n",
            path.display()
        );
        sedx_isolated(home.path())
            .args([mode, "--force", "--no-backup", "s/a/X/2g"])
            .arg(&path)
            .assert()
            .success()
            .stdout(expected);
        assert_eq!(std::fs::read(path).unwrap(), b"aXX\n");
    }
}

#[test]
fn substitution_print_captures_each_command_result_before_later_edits() {
    let home = TempDir::new().unwrap();
    for script in [
        r"s/(a)/[\1]/2gp;s/\[/</gp;s/]/>/g",
        r"{s/(a)/[\1]/2gp;{s/\[/</gp};s/]/>/g}",
        r"s/(a)/[\1]/2gp;s/\[/</g;p;s/]/>/g",
    ] {
        sedx_isolated(home.path())
            .args(["-n", script])
            .write_stdin("aaa\n")
            .assert()
            .success()
            .stdout("a[a][a]\na<a]<a]\n");

        for mode in ["--streaming", "--no-streaming"] {
            for options in [&[][..], &["-n"][..]] {
                let file = write_file(home.path(), "input", "aaa\n");
                let output = sedx_isolated(home.path())
                    .args([mode, "--json", "--force", "--no-backup"])
                    .args(options)
                    .arg(script)
                    .arg(&file)
                    .assert()
                    .success();
                let json: serde_json::Value =
                    serde_json::from_slice(&output.get_output().stdout).unwrap();
                assert_eq!(json["files"][0]["is_streaming"], mode == "--streaming");
                assert_eq!(
                    json["files"][0]["printed_lines"],
                    serde_json::json!(["a[a][a]", "a<a]<a]"]),
                    "{mode} {options:?} {script}"
                );
                let expected = if options.is_empty() {
                    "a<a><a>\n"
                } else {
                    "a[a][a]\na<a]<a]\n"
                };
                assert_eq!(std::fs::read(&file).unwrap(), expected.as_bytes());

                let file = write_file(home.path(), "input", "aaa\n");
                sedx_isolated(home.path())
                    .args([mode, "--force", "--no-backup"])
                    .args(options)
                    .arg(script)
                    .arg(&file)
                    .assert()
                    .success()
                    .stdout(format!("{}\na[a][a]\na<a]<a]\n", file.display()));
                assert_eq!(std::fs::read(file).unwrap(), expected.as_bytes());
            }
        }
    }
}

#[test]
fn quiet_substitution_preview_reports_each_print_once() {
    let home = TempDir::new().unwrap();
    let script = r"s/(a)/[\1]/2gp;s/\[/</g";
    let file = write_file(home.path(), "input", "aaa\n");
    let expected = format!(
        "Dry run: {script}\n\n\na[a][a]\n{}\nL1: ~ a[a][a]\n\nTotal: 1 changes (1 modified, 0 added, 0 deleted)\n",
        file.display()
    );

    for mode in ["--streaming", "--no-streaming"] {
        sedx_isolated(home.path())
            .args([mode, "-n", "--dry-run", script])
            .arg(&file)
            .assert()
            .success()
            .stdout(expected.clone());
        assert_eq!(std::fs::read(&file).unwrap(), b"aaa\n");

        sedx_isolated(home.path())
            .args([
                mode,
                "-n",
                "--interactive",
                "--force",
                "--no-backup",
                script,
            ])
            .arg(&file)
            .write_stdin("y\n")
            .assert()
            .success()
            .stdout(format!("{expected}\nApply changes to 1 file(s)? [y/N] "));
        assert_eq!(std::fs::read(&file).unwrap(), b"a[a][a]\n");
        std::fs::write(&file, b"aaa\n").unwrap();
    }
}

#[test]
fn next_keeps_default_output_in_file_and_out_of_print_reports() {
    let home = TempDir::new().unwrap();
    for (script, inserts) in [
        ("s/a/X/p;n;s/a/Y/p", false),
        ("{s/a/X/p;n;s/a/Y/p}", false),
        ("s/a/X/p;n;s/a/Y/p;q", false),
        ("{s/a/X/p;n;s/a/Y/p;q}", false),
        ("s/a/X/p;n;2i\\Z\ns/a/Y/p;q", true),
        ("{s/a/X/p;n;2i\\Z\ns/a/Y/p;q}", true),
    ] {
        for (input, rewritten, prints) in [
            ("aaa\naaa\n", "Xaa\nYaa\n", &["Xaa", "Yaa"][..]),
            ("aaa\nbbb\n", "Xaa\nbbb\n", &["Xaa"][..]),
            ("aaa\n", "Xaa\n", &["Xaa"][..]),
        ] {
            let rewritten = if inserts && input.lines().count() > 1 {
                rewritten.replacen('\n', "\nZ\n", 1)
            } else {
                rewritten.to_owned()
            };
            for mode in ["--streaming", "--no-streaming"] {
                for (options, expected) in [
                    (&["--dry-run"][..], input),
                    (&["--force", "--no-backup"][..], rewritten.as_str()),
                ] {
                    let file = write_file(home.path(), "input", input);
                    let result = sedx_isolated(home.path())
                        .args([mode, "--json"])
                        .args(options)
                        .arg(script)
                        .arg(&file)
                        .assert()
                        .success();
                    let json: serde_json::Value =
                        serde_json::from_slice(&result.get_output().stdout).unwrap();
                    let report = &json["files"][0];
                    assert_eq!(report["is_streaming"], mode == "--streaming");
                    assert_eq!(report["printed_lines"], serde_json::json!(prints));
                    if !inserts {
                        assert_eq!(report["summary"]["modified"], prints.len());
                    }
                    assert_eq!(std::fs::read(&file).unwrap(), expected.as_bytes());
                }
            }
        }
    }
}

#[test]
fn reverted_substitution_keeps_print_snapshots_without_reporting_a_change() {
    // GNU sed 4.10 (LC_ALL=C, -E) prints Xaa and aaa, then auto-prints aaa.
    check_substitution_changes(
        true,
        &[],
        &["s/a/X/p;s/X/a/p"],
        "aaa\n",
        "aaa\n",
        &["Xaa", "aaa"],
        serde_json::json!([]),
    );

    check_substitution_changes(
        true,
        &[],
        &["s/a/X/p;s/X/Y/p"],
        "aaa\n",
        "Yaa\n",
        &["Xaa", "Yaa"],
        serde_json::json!([
            {"line_number": 1, "change_type": "modified", "content": "Yaa", "old_content": "aaa"},
        ]),
    );
}

#[test]
fn multiline_substitution_reports_added_lines_and_preserves_print_snapshot() {
    let home = TempDir::new().unwrap();
    for (script, first, added) in [
        (r"s/a/X\nY/p", "X", &["Yaa"][..]),
        (r"s/aaa/X\n\n/p", "X", &["", ""][..]),
        (r"s/aaa/&\nY/p", "aaa", &["Y"][..]),
    ] {
        for append in [false, true] {
            let snapshot = format!("{first}\n{}", added.join("\n"));
            let (script, rewritten) = if append {
                (format!(r"{script};a\Z"), format!("{snapshot}\nZ\n"))
            } else {
                (script.to_owned(), format!("{snapshot}\n"))
            };
            let added = added
                .iter()
                .copied()
                .chain(append.then_some("Z"))
                .collect::<Vec<_>>();
            let modified = usize::from(first != "aaa");
            for mode in ["--streaming", "--no-streaming"] {
                for (options, expected) in [
                    (&["--dry-run"][..], "aaa\n"),
                    (&["--force", "--no-backup"][..], rewritten.as_str()),
                ] {
                    let file = write_file(home.path(), "input", "aaa\n");
                    let result = sedx_isolated(home.path())
                        .args([mode, "-E", "--json"])
                        .args(options)
                        .arg(&script)
                        .arg(&file)
                        .assert()
                        .success();
                    let json: serde_json::Value =
                        serde_json::from_slice(&result.get_output().stdout).unwrap();
                    let report = &json["files"][0];
                    assert_eq!(report["is_streaming"], mode == "--streaming");
                    assert_eq!(report["printed_lines"], serde_json::json!([snapshot]));
                    assert_eq!(
                        report["summary"],
                        serde_json::json!({
                            "total": modified + added.len(),
                            "modified": modified,
                            "added": added.len(),
                            "deleted": 0,
                        }),
                        "{mode} {script}"
                    );
                    let changes = report["changes"].as_array().unwrap();
                    let additions = changes
                        .iter()
                        .filter(|change| change["change_type"] == "added");
                    for (index, (change, content)) in additions.zip(added.iter()).enumerate() {
                        assert_eq!(change["line_number"], index + 2, "{mode} {script}");
                        assert_eq!(change["content"], *content, "{mode} {script}");
                    }
                    assert_eq!(std::fs::read(&file).unwrap(), expected.as_bytes());
                }
            }
        }
    }
}

#[test]
fn multiline_substitution_reports_physical_lines_after_next_append() {
    check_substitution_changes(
        false,
        &[],
        &[r"2{N;s/a/X\nY/p}", r"2N;3s/a/X\nY/p"],
        "before\naaa\nbbb\n",
        "before\nX\nYaa\nbbb\n",
        &["X\nYaa\nbbb"],
        serde_json::json!([
            {"line_number": 2, "change_type": "modified", "content": "X", "old_content": "aaa"},
            {"line_number": 3, "change_type": "added", "content": "Yaa", "old_content": null},
        ]),
    );
}

#[test]
fn quiet_multiline_substitution_still_writes_append_output() {
    check_substitution_changes(
        false,
        &["-n"],
        &[r"s/a/X\nY/p;a\Z", "{s/a/X\\nY/p;a\\Z\n}"],
        "aaa\n",
        "X\nYaa\nZ\n",
        &["X\nYaa"],
        serde_json::json!([
            {"line_number": 1, "change_type": "modified", "content": "X", "old_content": "aaa"},
            {"line_number": 2, "change_type": "added", "content": "Yaa", "old_content": null},
            {"line_number": 3, "change_type": "added", "content": "Z", "old_content": null},
        ]),
    );
}

#[test]
fn append_reports_output_line_after_multiline_substitution_in_an_earlier_cycle() {
    check_substitution_changes(
        false,
        &[],
        &[
            r"s/a/X\nY/p;2a\Z",
            "{s/a/X\\nY/p;2a\\Z\n}",
            r"1s/a/X\nY/p;n;2a\Z",
        ],
        "aaa\nbbb\n",
        "X\nYaa\nbbb\nZ\n",
        &["X\nYaa"],
        serde_json::json!([
            {"line_number": 1, "change_type": "modified", "content": "X", "old_content": "aaa"},
            {"line_number": 2, "change_type": "added", "content": "Yaa", "old_content": null},
            {"line_number": 4, "change_type": "added", "content": "Z", "old_content": null},
        ]),
    );
}

#[test]
fn insert_reports_output_line_after_multiline_substitution() {
    check_substitution_changes(
        false,
        &[],
        &[
            r"1s/a/X\nY/p;2s/b/Q\nR/p;2i\Z",
            "{1s/a/X\\nY/p;2s/b/Q\\nR/p;2i\\Z\n}",
        ],
        "aaa\nbbb\n",
        "X\nYaa\nZ\nQ\nRbb\n",
        &["X\nYaa", "Q\nRbb"],
        serde_json::json!([
            {"line_number": 1, "change_type": "modified", "content": "X", "old_content": "aaa"},
            {"line_number": 2, "change_type": "added", "content": "Yaa", "old_content": null},
            {"line_number": 3, "change_type": "added", "content": "Z", "old_content": null},
            {"line_number": 4, "change_type": "modified", "content": "Q", "old_content": "bbb"},
            {"line_number": 5, "change_type": "added", "content": "Rbb", "old_content": null},
        ]),
    );
}

#[test]
fn change_reports_output_line_after_multiline_substitution() {
    check_substitution_changes(
        false,
        &[],
        &[r"1s/a/X\nY/p;2c\Z", "{1s/a/X\\nY/p;2c\\Z\n}"],
        "aaa\nbbb\n",
        "X\nYaa\nZ\n",
        &["X\nYaa"],
        serde_json::json!([
            {"line_number": 1, "change_type": "modified", "content": "X", "old_content": "aaa"},
            {"line_number": 2, "change_type": "added", "content": "Yaa", "old_content": null},
            {"line_number": 3, "change_type": "modified", "content": "Z", "old_content": "bbb"},
        ]),
    );
}

#[test]
fn successive_substitutions_report_output_lines_across_cycles() {
    let changes = serde_json::json!([
        {"line_number": 1, "change_type": "modified", "content": "X", "old_content": "aaa"},
        {"line_number": 2, "change_type": "added", "content": "Yaa", "old_content": null},
        {"line_number": 3, "change_type": "modified", "content": "Q", "old_content": "bbb"},
        {"line_number": 4, "change_type": "added", "content": "Rbb", "old_content": null},
        {"line_number": 5, "change_type": "added", "content": "Z", "old_content": null},
    ]);
    for (flags, scripts) in [
        (
            &[][..],
            &[
                r"1s/a/X\nY/p;2s/b/Q\nR/p;2a\Z",
                r"1s/a/X\nY/p;n;2s/b/Q\nR/p;2a\Z",
                "{1s/a/X\\nY/p;n;2s/b/Q\\nR/p;2a\\Z\n}",
            ][..],
        ),
        (&["-n"][..], &["{1s/a/X\\nY/p;2s/b/Q\\nR/p;2a\\Z\n}"][..]),
    ] {
        check_substitution_changes(
            false,
            flags,
            scripts,
            "aaa\nbbb\n",
            "X\nYaa\nQ\nRbb\nZ\n",
            &["X\nYaa", "Q\nRbb"],
            changes.clone(),
        );
    }
}

#[test]
fn joined_pattern_space_reports_output_lines_after_an_earlier_expansion() {
    check_substitution_changes(
        false,
        &[],
        &[
            r"1s/a/X\nY/p;2N;3s/b/Q\nR/p",
            r"1s/a/X\nY/p;2{N;s/b/Q\nR/p}",
        ],
        "aaa\nbbb\nccc\n",
        "X\nYaa\nQ\nRbb\nccc\n",
        &["X\nYaa", "Q\nRbb\nccc"],
        serde_json::json!([
            {"line_number": 1, "change_type": "modified", "content": "X", "old_content": "aaa"},
            {"line_number": 2, "change_type": "added", "content": "Yaa", "old_content": null},
            {"line_number": 3, "change_type": "modified", "content": "Q", "old_content": "bbb"},
            {"line_number": 4, "change_type": "added", "content": "Rbb", "old_content": null},
        ]),
    );
}

#[test]
fn substitution_after_unchanged_line_uses_shifted_output_position() {
    check_substitution_changes(
        true,
        &[],
        &[r"1s/a/X\nY/p;3s/b/Q/p", r"{1s/a/X\nY/p;3s/b/Q/p}"],
        "aaa\nkeep\nbbb\n",
        "X\nYaa\nkeep\nQbb\n",
        &["X\nYaa", "Qbb"],
        serde_json::json!([
            {"line_number": 1, "change_type": "modified", "content": "X", "old_content": "aaa"},
            {"line_number": 2, "change_type": "added", "content": "Yaa", "old_content": null},
            {"line_number": 4, "change_type": "modified", "content": "Qbb", "old_content": "bbb"},
        ]),
    );
}

#[test]
fn adjacent_substitutions_keep_their_source_lines() {
    check_substitution_changes(
        true,
        &[],
        &[r"1s/a/X\nY/p;2s/b/Q/p", r"{1s/a/X\nY/p;2s/b/Q/p}"],
        "aaa\nbbb\n",
        "X\nYaa\nQbb\n",
        &["X\nYaa", "Qbb"],
        serde_json::json!([
            {"line_number": 1, "change_type": "modified", "content": "X", "old_content": "aaa"},
            {"line_number": 2, "change_type": "added", "content": "Yaa", "old_content": null},
            {"line_number": 3, "change_type": "modified", "content": "Qbb", "old_content": "bbb"},
        ]),
    );
}

fn check_substitution_changes(
    exact_for_both: bool,
    flags: &[&str],
    scripts: &[&str],
    input: &str,
    rewritten: &str,
    snapshots: &[&str],
    expected_changes: serde_json::Value,
) {
    let home = TempDir::new().unwrap();
    let expected_changes = expected_changes.as_array().unwrap();
    let added = expected_changes
        .iter()
        .filter(|change| change["change_type"] == "added")
        .count();
    let modified = expected_changes.len() - added;
    for script in scripts {
        for mode in ["--streaming", "--no-streaming"] {
            for (options, expected_bytes) in [
                (&["--dry-run"][..], input),
                (&["--force", "--no-backup"][..], rewritten),
            ] {
                let file = write_file(home.path(), "input", input);
                let result = sedx_isolated(home.path())
                    .args([mode, "-E", "--json"])
                    .args(flags)
                    .args(options)
                    .arg(script)
                    .arg(&file)
                    .assert()
                    .success();
                let json: serde_json::Value =
                    serde_json::from_slice(&result.get_output().stdout).unwrap();
                let report = &json["files"][0];
                assert_eq!(report["is_streaming"], mode == "--streaming");
                assert_eq!(report["printed_lines"], serde_json::json!(snapshots));
                assert_eq!(
                    report["summary"],
                    serde_json::json!({
                        "total": expected_changes.len(),
                        "modified": modified,
                        "added": added,
                        "deleted": 0,
                    }),
                    "{mode} {script}"
                );
                let changes = report["changes"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .filter(|change| change["change_type"] != "unchanged")
                    .collect::<Vec<_>>();
                if exact_for_both || (mode == "--streaming" && !flags.contains(&"-n")) {
                    assert_eq!(
                        changes,
                        expected_changes.iter().collect::<Vec<_>>(),
                        "{mode} {script}"
                    );
                } else {
                    // File-wide comparisons can pair different old and new lines.
                    let output_lines = |changes: Vec<&serde_json::Value>| -> Vec<_> {
                        changes
                            .into_iter()
                            .map(|change| {
                                (change["line_number"].clone(), change["content"].clone())
                            })
                            .collect()
                    };
                    assert_eq!(
                        output_lines(changes),
                        output_lines(expected_changes.iter().collect()),
                        "{mode} {script}"
                    );
                }
                assert_eq!(std::fs::read(&file).unwrap(), expected_bytes.as_bytes());
            }
        }
    }
}

#[test]
fn explicit_prints_are_reported_in_order_and_only_selected_text_is_written() {
    let home = TempDir::new().unwrap();
    sedx_isolated(home.path())
        .args(["-n", "s/a/X/p;P;=;F"])
        .write_stdin("aa\n")
        .assert()
        .success()
        .stdout("Xa\nXa\n1\n-\n");
    for mode in ["--streaming", "--no-streaming"] {
        for quiet in [false, true] {
            for script in ["s/a/X/p;P;=;F", "{s/a/X/p;P;=;F}"] {
                let file = write_file(home.path(), "input", "aa\n");
                let mut cmd = sedx_isolated(home.path());
                if quiet {
                    cmd.arg("-n");
                }
                let result = cmd
                    .current_dir(home.path())
                    .args([mode, "--json", "--force", "--no-backup", script])
                    .arg("./input")
                    .assert()
                    .success();
                let json: serde_json::Value =
                    serde_json::from_slice(&result.get_output().stdout).unwrap();
                let report = &json["files"][0];
                assert_eq!(
                    report["printed_lines"],
                    serde_json::json!(["Xa", "Xa", "1", "./input"]),
                    "{mode} {script}"
                );
                let expected = if quiet { "Xa\nXa\n" } else { "Xa\n" };
                assert_eq!(std::fs::read(&file).unwrap(), expected.as_bytes());
            }
        }
        for (script, expected) in [
            ("s/z/X/p", &b""[..]),
            ("s/z/X/p;F", &b"aa\n"[..]),
            ("s/aa//p;P", &b"\n\n"[..]),
        ] {
            let file = write_file(home.path(), "input", "aa\n");
            sedx_isolated(home.path())
                .args([mode, "--force", "--no-backup", "-n", script])
                .arg(&file)
                .assert()
                .success();
            assert_eq!(std::fs::read(&file).unwrap(), expected, "{mode} {script}");
        }
    }
}

#[test]
fn deferred_appends_are_written_in_order_when_printing_quietly() {
    let home = TempDir::new().unwrap();
    for (script, data, expected) in [
        ("s/a/X/p;1a\\Z\n1a\\W", "aa\n", "Xa\nZ\nW\n"),
        ("s/a/X/p;1a\\Z\nd", "aa\n", "Xa\nZ\n"),
        ("s/a/X/p;1a\\Z\n1c\\W", "aa\n", "Xa\nW\nZ\n"),
        ("s/a/X/p;1a\\Z\nn;p", "aa\nbb\n", "Xa\nZ\nbb\n"),
        ("s/a/X/p;1a\\Z\nn", "aa\n", "Xa\nZ\n"),
    ] {
        for mode in ["--streaming", "--no-streaming"] {
            for expression in [
                script.to_owned(),
                format!(
                    "{{{script}
}}"
                ),
            ] {
                let file = write_file(home.path(), "input", data);
                let result = sedx_isolated(home.path())
                    .args([mode, "--json", "--force", "--no-backup", "-n", &expression])
                    .arg(&file)
                    .assert()
                    .success();
                let json: serde_json::Value =
                    serde_json::from_slice(&result.get_output().stdout).unwrap();
                let report = &json["files"][0];
                assert_eq!(report["is_streaming"], mode == "--streaming");
                let prints = if script.ends_with("\nn;p") {
                    serde_json::json!(["Xa", "bb"])
                } else {
                    serde_json::json!(["Xa"])
                };
                assert_eq!(report["printed_lines"], prints, "{mode} {expression}");
                assert_eq!(
                    std::fs::read(&file).unwrap(),
                    expected.as_bytes(),
                    "{mode} {expression}"
                );
            }
        }
    }
}

#[test]
fn adjacent_literal_dollars_do_not_turn_into_capture_references() {
    let home = TempDir::new().unwrap();
    for (replacement, expanded) in [
        (r"$\$1", "$$1"),
        (r"$\$0", "$$0"),
        (r"$\$$1", "$$a"),
        (r"$\$x", "$$x"),
        (r"$\$&", "$$ab"),
        (r"$$$\$${1}_0", "$$$a_0"),
    ] {
        for (flags, expected) in [
            ("", format!("{expanded}abab\n")),
            ("2", format!("ab{expanded}ab\n")),
            ("2g", format!("ab{expanded}{expanded}\n")),
            ("0", format!("{expanded}{expanded}{expanded}\n")),
        ] {
            let script = format!("s/(a)b/{replacement}/{flags}");
            sedx_isolated(home.path())
                .arg(&script)
                .write_stdin("ababab\n")
                .assert()
                .success()
                .stdout(expected.clone());
            for mode in ["--streaming", "--no-streaming"] {
                let file = write_file(home.path(), "input", "ababab\n");
                sedx_isolated(home.path())
                    .args([mode, "--force", "--no-backup", &script])
                    .arg(&file)
                    .assert()
                    .success();
                assert_eq!(std::fs::read(&file).unwrap(), expected.as_bytes());
            }
        }
    }
}

#[test]
fn cycle_exits_match_in_streaming_and_in_memory_file_edits() {
    let home = TempDir::new().unwrap();
    let snapshots = &["Xa"][..];
    for (input, before, exit, after, normal, quiet, prints) in [
        (
            "aa\nbb\n", "s/a/X/p;", "1d", ";n", "bb\n", "Xa\n", snapshots,
        ),
        (
            "aa\nbb\n", "s/a/X/p;", r"1c\Z", "\nn", "Z\nbb\n", "Xa\nZ\n", snapshots,
        ),
        // GNU sed emits only aa (or nothing under -n). In SedX file mode
        // the unreachable substitution and print cannot authorize a rewrite.
        (
            "aa\nbb\n",
            "",
            "q",
            ";s/a/X/p",
            "aa\nbb\n",
            "aa\nbb\n",
            &[][..],
        ),
        (
            "aa\nbb\n", "s/a/X/p;", "q", ";s/b/Y/p", "Xa\n", "Xa\n", snapshots,
        ),
        (
            "aa\r\n",
            "p;",
            "n",
            ";s/a/X/p",
            "aa\r\n",
            "aa\r\n",
            &["aa\r"][..],
        ),
        ("aa", "p;", "N", ";s/a/X/p", "aa", "aa", &["aa"][..]),
        (
            "aa\nbb\n",
            "s/a/X/p;",
            "3{q}",
            ";s/b/Y/p",
            "Xa\nYb\n",
            "Xa\nYb\n",
            &["Xa", "Yb"][..],
        ),
        (
            "aa\nbb\n",
            "p;s/a/X/p;",
            "q",
            ";p",
            "Xa\n",
            "aa\nXa\n",
            &["aa", "Xa"][..],
        ),
        ("aa\n", "", "N", ";s/a/X/p", "aa\n", "", &[][..]),
        ("aa\n", "", "n", ";s/a/X/p", "aa\n", "", &[][..]),
        ("aa\nbb\ncc\n", "s/a/X/;", "q", "", "Xa\n", "", &[][..]),
        ("aa\nbb\n", "s/a/X/p;N;", "d", ";p", "", "Xa\n", snapshots),
        (
            "aa\nbb\n",
            "s/a/X/p;N;",
            r"2c\Z",
            "\np",
            "Z\n",
            "Xa\nZ\n",
            snapshots,
        ),
        (
            "aa\nbb\naa\n",
            "s/a/X/p;N;",
            "1d",
            ";p",
            "Xa\nbb\nXa\n",
            "Xa\nXa\nbb\nXa\n",
            &["Xa", "Xa\nbb", "Xa"][..],
        ),
        (
            "aa\nbb\n",
            "s/a/X/p;",
            "n",
            ";s/b/Y/p",
            "Xa\nYb\n",
            "Xa\nYb\n",
            &["Xa", "Yb"][..],
        ),
    ] {
        for script in [
            format!("{before}{exit}{after}"),
            format!("{before}{{{exit}\n}}{after}"),
            format!("{before}{{{{{exit}\n}}}}{after}"),
        ] {
            for (flags, output) in [(&[][..], normal), (&["-n"][..], quiet)] {
                for mode in ["--streaming", "--no-streaming"] {
                    let file = write_file(home.path(), "input", input);
                    let mut previews = Vec::new();
                    for dry_run in [true, false] {
                        let result = sedx_isolated(home.path())
                            .args([mode, "--json", "--force", "--no-backup"])
                            .args(flags)
                            .args(dry_run.then_some("--dry-run"))
                            .arg(&script)
                            .arg(&file)
                            .assert()
                            .success();
                        let json: serde_json::Value =
                            serde_json::from_slice(&result.get_output().stdout).unwrap();
                        let report = &json["files"][0];
                        let case = format!("{mode} {flags:?} {script} dry_run={dry_run}");
                        assert_eq!(report["is_streaming"], mode == "--streaming", "{case}");
                        assert_eq!(report["printed_lines"], serde_json::json!(prints), "{case}");
                        assert_eq!(
                            std::fs::read(&file).unwrap(),
                            if dry_run { input } else { output }.as_bytes(),
                            "{case}"
                        );
                        if input == output {
                            assert_eq!(report["summary"]["total"], 0, "{case}");
                        }
                        previews.push(report["changes"].clone());
                    }
                    assert_eq!(previews[0], previews[1], "{mode} {flags:?} {script}");
                }
            }
        }
    }
}

#[test]
fn cycle_exit_reports_preserve_source_lines_after_n_append_and_quit() {
    use serde_json::json;

    let home = TempDir::new().unwrap();
    let removed = |line_number, content| json!({"line_number": line_number, "change_type": "deleted", "content": content, "old_content": null});
    let replaced = |line_number, old_content, content| json!({"line_number": line_number, "change_type": "modified", "content": content, "old_content": old_content});
    for (script, input, quiet, changes) in [
        (
            "s/a/X/;{q}",
            "aa\nbb\nXa\n",
            false,
            vec![replaced(1, "aa", "Xa"), removed(2, "bb"), removed(3, "Xa")],
        ),
        (
            "s/a/X/p;N;{{d}}",
            "aa\nbb\n",
            false,
            vec![removed(1, "aa"), removed(2, "bb")],
        ),
        (
            "s/a/X/p;N;{{d}}",
            "aa\nbb\n",
            true,
            vec![replaced(1, "aa", "Xa"), removed(2, "bb")],
        ),
        (
            "s/a/X/p;N;{{2c\\Z\n}}",
            "aa\nbb\n",
            false,
            vec![replaced(1, "aa", "Z"), removed(2, "bb")],
        ),
        (
            "s/a/X/p;N;{{2c\\Z\n}}",
            "aa\nbb\n",
            true,
            vec![replaced(1, "aa", "Xa"), replaced(2, "bb", "Z")],
        ),
        (
            "n;N;2,3{3c\\Z\n}",
            "first\nsecond\nthird\n",
            false,
            vec![replaced(2, "second", "Z"), removed(3, "third")],
        ),
    ] {
        for mode in ["--streaming", "--no-streaming"] {
            for dry_run in [true, false] {
                let file = write_file(home.path(), "input", input);
                let result = sedx_isolated(home.path())
                    .args([mode, "--json", "--force", "--no-backup"])
                    .args(quiet.then_some("-n"))
                    .args(dry_run.then_some("--dry-run"))
                    .arg(script)
                    .arg(&file)
                    .assert()
                    .success();
                let json: serde_json::Value =
                    serde_json::from_slice(&result.get_output().stdout).unwrap();
                let observed: Vec<_> = json["files"][0]["changes"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .filter(|change| change["change_type"] != "unchanged")
                    .cloned()
                    .collect();
                assert_eq!(observed, changes, "{mode} quiet={quiet} {script}");
            }
        }
    }
}

#[test]
fn cycle_exit_reports_quiet_quit_on_every_consumed_line() {
    let home = TempDir::new().unwrap();
    let input = "aa\nbb\ncc\n";
    for (script, output, deleted_lines, prints) in [
        ("q", input, &[1, 2, 3][..], &[][..]),
        ("{{1q}}", input, &[1, 2, 3][..], &[][..]),
        ("{{3q}}", input, &[1, 2, 3][..], &[][..]),
        ("N;q", input, &[1, 2, 3][..], &[][..]),
        ("{N;{{q}}}", input, &[1, 2, 3][..], &[][..]),
        ("1p;{{2q}};1p", "aa\naa\n", &[2, 3][..], &["aa", "aa"][..]),
        ("2p;{{2q}};p", "aa\nbb\n", &[3][..], &["aa", "bb"][..]),
        ("2p;{{2q}};3p", "bb\n", &[1, 3][..], &["bb"][..]),
        ("2p;3q", "bb\n", &[1, 3][..], &["bb"][..]),
        ("{{2p;3{q}}}", "bb\n", &[1, 3][..], &["bb"][..]),
        ("2p;4q", "bb\n", &[1, 3][..], &["bb"][..]),
        ("p;N;{{q}};p", "aa\n", &[2, 3][..], &["aa"][..]),
        ("N;p;{{q}};p", "aa\nbb\n", &[3][..], &["aa\nbb"][..]),
    ] {
        let expected: Vec<_> = input
            .lines()
            .enumerate()
            .filter(|(index, _)| deleted_lines.contains(&(index + 1)))
            .map(|(index, content)| {
                serde_json::json!({
                    "line_number": index + 1,
                    "change_type": "deleted",
                    "content": content,
                    "old_content": null
                })
            })
            .collect();
        for mode in ["--streaming", "--no-streaming"] {
            for dry_run in [true, false] {
                let file = write_file(home.path(), "input", input);
                let result = sedx_isolated(home.path())
                    .args([mode, "-n", "--json", "--force", "--no-backup"])
                    .args(dry_run.then_some("--dry-run"))
                    .arg(script)
                    .arg(&file)
                    .assert()
                    .success();
                let report: serde_json::Value =
                    serde_json::from_slice(&result.get_output().stdout).unwrap();
                let report = &report["files"][0];
                let deleted: Vec<_> = report["changes"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .filter(|change| change["change_type"] == "deleted")
                    .cloned()
                    .collect();
                let case = format!("{mode} {script} dry_run={dry_run}");
                assert_eq!(report["is_streaming"], mode == "--streaming", "{case}");
                assert_eq!(deleted, expected, "{case}");
                assert_eq!(report["printed_lines"], serde_json::json!(prints), "{case}");
                assert_eq!(
                    read_file(&file),
                    if dry_run { input } else { output },
                    "{case}"
                );
            }
        }
    }
}

#[test]
fn cycle_exit_reports_each_physical_line_of_change_after_n() {
    let home = TempDir::new().unwrap();
    let input = "aa\nbb\n";
    for address in ["", "2", "1,2"] {
        for replacement in ["Z", "Z\nW"] {
            let change = format!("{address}c\\{}", replacement.replace('\n', "\\\n"));
            for script in [format!("N;{change}"), format!("{{N;{{{change}\n}}}}")] {
                let mut expected = vec![serde_json::json!({
                    "line_number": 1, "change_type": "modified", "content": "Z", "old_content": "aa"
                })];
                if replacement.contains('\n') {
                    expected.push(serde_json::json!({
                        "line_number": 2, "change_type": "added", "content": "W", "old_content": null
                    }));
                }
                expected.push(serde_json::json!({
                    "line_number": 2, "change_type": "deleted", "content": "bb", "old_content": null
                }));
                let output = format!("{replacement}\n");
                for quiet in [true, false] {
                    for mode in ["--streaming", "--no-streaming"] {
                        for dry_run in [true, false] {
                            let file = write_file(home.path(), "input", input);
                            let result = sedx_isolated(home.path())
                                .args([mode, "--json", "--force", "--no-backup"])
                                .args(quiet.then_some("-n"))
                                .args(dry_run.then_some("--dry-run"))
                                .arg(&script)
                                .arg(&file)
                                .assert()
                                .success();
                            let report: serde_json::Value =
                                serde_json::from_slice(&result.get_output().stdout).unwrap();
                            let report = &report["files"][0];
                            let case = format!("{mode} {script} quiet={quiet} dry_run={dry_run}");
                            assert_eq!(report["is_streaming"], mode == "--streaming", "{case}");
                            assert_eq!(report["changes"], serde_json::json!(expected), "{case}");
                            assert_eq!(report["printed_lines"], serde_json::json!([]), "{case}");
                            assert_eq!(
                                read_file(&file),
                                if dry_run { input } else { &output },
                                "{case}"
                            );
                        }
                    }
                }
            }
        }
    }
}

#[test]
fn cycle_exit_reports_previously_printed_lines_when_discarding_pattern() {
    use serde_json::json;

    let home = TempDir::new().unwrap();
    // Equal text on separate input lines must retain separate source positions.
    let input = "aa\naa\n";
    let removed = json!({
        "line_number": 2, "change_type": "deleted", "content": "aa", "old_content": null
    });
    let replaced = json!({
        "line_number": 2, "change_type": "modified", "content": "Z", "old_content": "aa"
    });
    let added = json!({
        "line_number": 3, "change_type": "added", "content": "W", "old_content": null
    });
    for (script, output, prints, changes) in [
        ("p;N;d", "aa\n", json!(["aa"]), json!([removed])),
        ("{{P;N;d}};p", "aa\n", json!(["aa"]), json!([removed])),
        ("p;N;P;d", "aa\naa\n", json!(["aa", "aa"]), json!([])),
        (r"p;N;2c\Z", "aa\nZ\n", json!(["aa"]), json!([replaced])),
        (
            "{{p;N;2c\\Z\\\nW\n}};p",
            "aa\nZ\nW\n",
            json!(["aa"]),
            json!([replaced, added]),
        ),
    ] {
        for mode in ["--streaming", "--no-streaming"] {
            for dry_run in [true, false] {
                let file = write_file(home.path(), "input", input);
                let result = sedx_isolated(home.path())
                    .args([mode, "-n", "--json", "--force", "--no-backup"])
                    .args(dry_run.then_some("--dry-run"))
                    .arg(script)
                    .arg(&file)
                    .assert()
                    .success();
                let report: serde_json::Value =
                    serde_json::from_slice(&result.get_output().stdout).unwrap();
                let report = &report["files"][0];
                let case = format!("{mode} {script} dry_run={dry_run}");
                assert_eq!(report["is_streaming"], mode == "--streaming", "{case}");
                assert_eq!(report["changes"], changes, "{case}");
                assert_eq!(report["printed_lines"], prints, "{case}");
                assert_eq!(
                    read_file(&file),
                    if dry_run { input } else { output },
                    "{case}"
                );
            }
        }
    }
}

#[test]
fn cycle_exit_reports_quiet_input_reads_by_source_position() {
    let home = TempDir::new().unwrap();
    let unique = "aa\nbb\ncc\n";
    let repeated = "aa\nbb\ncc\nbb\n";
    for (script, input, output, removed, prints) in [
        ("p;n", unique, "aa\ncc\n", &[2][..], &["aa", "cc"][..]),
        ("p;N", unique, "aa\ncc\n", &[2][..], &["aa", "cc"][..]),
        ("p;{{n}}", unique, "aa\ncc\n", &[2][..], &["aa", "cc"][..]),
        ("p;{{N}}", unique, "aa\ncc\n", &[2][..], &["aa", "cc"][..]),
        (
            "p;{{N}};{{$q}}",
            unique,
            "aa\ncc\n",
            &[2][..],
            &["aa", "cc"][..],
        ),
        (
            "N;s/a/X/p",
            repeated,
            "Xa\nbb\n",
            &[3, 4][..],
            &["Xa\nbb"][..],
        ),
        (
            "{{N}};s/a/X/p",
            repeated,
            "Xa\nbb\n",
            &[3, 4][..],
            &["Xa\nbb"][..],
        ),
        (
            "{{N}};s/a/X/p;{{q}}",
            repeated,
            "Xa\nbb\n",
            &[3, 4][..],
            &["Xa\nbb"][..],
        ),
        (
            "p;1N;p",
            unique,
            "aa\naa\nbb\ncc\ncc\n",
            &[][..],
            &["aa", "aa\nbb", "cc", "cc"][..],
        ),
        ("1N;P", unique, "aa\ncc\n", &[2][..], &["aa", "cc"][..]),
        ("1p;n;n", repeated, "aa\n", &[2, 3, 4][..], &["aa"][..]),
        (
            "{{N}};s/a/X/p",
            "aa\r\nbb\r\n",
            "Xa\r\nbb\r\n",
            &[][..],
            &["Xa\r\nbb\r"][..],
        ),
        (
            "{{N}};s/a/X/p",
            "aa\nbb",
            "Xa\nbb",
            &[][..],
            &["Xa\nbb"][..],
        ),
        ("{{n}}", "aa\n", "aa\n", &[1][..], &[][..]),
        ("{{N}}", "aa\n", "aa\n", &[1][..], &[][..]),
        ("n;n", repeated, repeated, &[1, 2, 3, 4][..], &[][..]),
        ("N;{{q}}", unique, unique, &[1, 2, 3][..], &[][..]),
    ] {
        let expected: Vec<_> = input
            .lines()
            .enumerate()
            .filter(|(index, _)| removed.contains(&(index + 1)))
            .map(|(index, content)| {
                serde_json::json!({
                    "line_number": index + 1, "change_type": "deleted",
                    "content": content, "old_content": null
                })
            })
            .collect();
        for dry_run in [true, false] {
            let mut reports = Vec::new();
            for mode in ["--streaming", "--no-streaming"] {
                let file = write_file(home.path(), "input", input);
                let result = sedx_isolated(home.path())
                    .args([mode, "-n", "--json", "--force", "--no-backup"])
                    .args(dry_run.then_some("--dry-run"))
                    .arg(script)
                    .arg(&file)
                    .assert()
                    .success();
                let report: serde_json::Value =
                    serde_json::from_slice(&result.get_output().stdout).unwrap();
                let report = &report["files"][0];
                let changes = report["changes"].as_array().unwrap();
                let deleted: Vec<_> = changes
                    .iter()
                    .filter(|change| change["change_type"] == "deleted")
                    .cloned()
                    .collect();
                let case = format!("{mode} {script} dry_run={dry_run}");
                assert_eq!(report["is_streaming"], mode == "--streaming", "{case}");
                assert_eq!(deleted, expected, "{case}");
                assert_eq!(report["printed_lines"], serde_json::json!(prints), "{case}");
                assert_eq!(
                    read_file(&file),
                    if dry_run { input } else { output },
                    "{case}"
                );
                reports.push(changes.clone());
            }
            assert_eq!(reports[0], reports[1], "{script} dry_run={dry_run}");
        }
    }
}
