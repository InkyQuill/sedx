//! Tests that the -E, -B, and default (PCRE) regex-flavor flags wire through
//! to the appropriate converter and produce the right behavior end-to-end.

mod common;

use common::sedx;
use predicates::prelude::*;
use tempfile::TempDir;

#[test]
fn default_is_pcre_dollar_backrefs() {
    // In PCRE mode, backreferences in the replacement use $1/$2.
    sedx()
        .arg(r"s/(foo)(bar)/$2$1/")
        .write_stdin("foobar\n")
        .assert()
        .success()
        .stdout("barfoo\n");
}

#[test]
fn default_backslash_backref_before_letters_is_unambiguous() {
    sedx()
        .arg(r"s/(foo)/\1bar/")
        .write_stdin("foo\n")
        .assert()
        .success()
        .stdout("foobar\n");
}

#[test]
fn direct_pcre_dollar_backref_before_letters_uses_regex_reference_syntax() {
    sedx()
        .arg(r"s/(foo)/$1bar/")
        .write_stdin("foo\n")
        .assert()
        .success()
        .stdout("\n");
}

#[test]
fn direct_pcre_braced_backref_before_letters_is_unambiguous() {
    sedx()
        .arg(r"s/(foo)/${1}bar/")
        .write_stdin("foo\n")
        .assert()
        .success()
        .stdout("foobar\n");
}

#[test]
fn pcre_specific_substitution_warns_when_configured() {
    let home = TempDir::new().unwrap();
    let config_dir = home.path().join(".sedx");
    std::fs::create_dir_all(&config_dir).unwrap();
    std::fs::write(
        config_dir.join("config.toml"),
        r#"
[compatibility]
show_warnings = true
"#,
    )
    .unwrap();

    common::sedx_isolated(home.path())
        .arg(r"s/\d+/NUM/")
        .write_stdin("123\n")
        .assert()
        .success()
        .stderr(predicate::str::contains(
            "Warning: PCRE-specific regex syntax",
        ));
}

#[test]
fn pcre_specific_substitution_warning_respects_config() {
    let home = TempDir::new().unwrap();
    let config_dir = home.path().join(".sedx");
    std::fs::create_dir_all(&config_dir).unwrap();
    std::fs::write(
        config_dir.join("config.toml"),
        r#"
[compatibility]
show_warnings = false
"#,
    )
    .unwrap();

    common::sedx_isolated(home.path())
        .arg(r"s/\d+/NUM/")
        .write_stdin("123\n")
        .assert()
        .success()
        .stderr(predicate::str::is_empty());
}

#[test]
fn ere_flag_accepts_backslash_backrefs_in_replacement() {
    // In ERE mode the parser converts \1/\2 in the replacement to PCRE $1/$2
    // internally, so the script writes GNU-sed-style backrefs.
    sedx()
        .args(["-E", r"s/(foo)(bar)/\2\1/"])
        .write_stdin("foobar\n")
        .assert()
        .success()
        .stdout("barfoo\n");
}

#[test]
fn ere_backslash_backref_before_letters_is_unambiguous() {
    sedx()
        .args(["-E", r"s/(foo)/\1bar/"])
        .write_stdin("foo\n")
        .assert()
        .success()
        .stdout("foobar\n");
}

#[test]
fn ere_backslash_backref_before_digit_is_unambiguous() {
    sedx()
        .args(["-E", r"s/(foo)/\10/"])
        .write_stdin("foo\n")
        .assert()
        .success()
        .stdout("foo0\n");
}

#[test]
fn ere_bare_ampersand_expands_whole_match() {
    sedx()
        .args(["-E", r"s/foo/[&]/"])
        .write_stdin("foo\n")
        .assert()
        .success()
        .stdout("[foo]\n");
}

#[test]
fn ere_zero_backreference_expands_whole_match() {
    sedx()
        .args(["-E", r"s/(foo)/[\0]/"])
        .write_stdin("foo\n")
        .assert()
        .success()
        .stdout("[foo]\n");
}

#[test]
fn ere_escaped_ampersand_is_literal() {
    sedx()
        .args(["-E", r"s/foo/[\&]/"])
        .write_stdin("foo\n")
        .assert()
        .success()
        .stdout("[&]\n");
}

#[test]
fn ere_replacement_dollar_is_literal_before_ampersand() {
    sedx()
        .args(["-E", r"s/foo/[$&]/"])
        .write_stdin("foo\n")
        .assert()
        .success()
        .stdout("[$foo]\n");
}

#[test]
fn ere_replacement_double_dollar_is_literal() {
    sedx()
        .args(["-E", r"s/foo/[$$]/"])
        .write_stdin("foo\n")
        .assert()
        .success()
        .stdout("[$$]\n");
}

#[test]
fn escaped_delimiter_in_pattern_is_literal() {
    sedx()
        .arg(r"s/a\/b/X/")
        .write_stdin("a/b\n")
        .assert()
        .success()
        .stdout("X\n");
}

#[test]
fn escaped_regex_metachar_delimiter_in_pattern_is_regex_metacharacter() {
    sedx()
        .arg(r"s.a\.b.X.")
        .write_stdin("a.b\nacb\n")
        .assert()
        .success()
        .stdout("X\nX\n");
}

#[test]
fn escaped_delimiter_in_replacement_is_literal() {
    sedx()
        .arg(r"s/foo/a\/b/")
        .write_stdin("foo\n")
        .assert()
        .success()
        .stdout("a/b\n");
}

#[test]
fn escaped_ampersand_delimiter_in_replacement_is_literal() {
    sedx()
        .arg(r"s&foo&a\&b&")
        .write_stdin("foo\n")
        .assert()
        .success()
        .stdout("a&b\n");
}

#[test]
fn escaped_dollar_delimiter_in_replacement_is_literal() {
    sedx()
        .arg(r"s$foo$a\$1$")
        .write_stdin("foo\n")
        .assert()
        .success()
        .stdout("a$1\n");
}

#[test]
fn default_escaped_pipe_delimiter_in_pattern_is_alternation() {
    sedx()
        .arg(r"s|a\|b|X|")
        .write_stdin("a|b\na\nb\n")
        .assert()
        .success()
        .stdout("X|b\nX\nX\n");
}

#[test]
fn bre_escaped_pipe_delimiter_in_pattern_is_literal() {
    sedx()
        .args(["-B", r"s|a\|b|X|"])
        .write_stdin("a|b\na\nb\n")
        .assert()
        .success()
        .stdout("X\na\nb\n");
}

#[test]
fn ere_escaped_pipe_delimiter_in_pattern_is_alternation() {
    sedx()
        .args(["-E", r"s|a\|b|X|"])
        .write_stdin("a|b\na\nb\n")
        .assert()
        .success()
        .stdout("X|b\nX\nX\n");
}

#[test]
fn escaped_pipe_delimiter_in_replacement_is_literal() {
    sedx()
        .arg(r"s|foo|a\|b|")
        .write_stdin("foo\n")
        .assert()
        .success()
        .stdout("a|b\n");
}

#[test]
fn ere_escaped_pipe_delimiter_in_replacement_is_literal() {
    sedx()
        .args(["-E", r"s|foo|a\|b|"])
        .write_stdin("foo\n")
        .assert()
        .success()
        .stdout("a|b\n");
}

#[test]
fn bre_escaped_pipe_delimiter_in_replacement_is_literal() {
    sedx()
        .args(["-B", r"s|foo|a\|b|"])
        .write_stdin("foo\n")
        .assert()
        .success()
        .stdout("a|b\n");
}

#[test]
fn semicolon_inside_substitution_pattern_does_not_split_command() {
    sedx()
        .arg("s/a;b/X/")
        .write_stdin("a;b\n")
        .assert()
        .success()
        .stdout("X\n");
}

#[test]
fn semicolon_inside_arbitrary_delimiter_substitution_pattern_does_not_split_command() {
    sedx()
        .arg("s@a;b@X@")
        .write_stdin("a;b\n")
        .assert()
        .success()
        .stdout("X\n");
}

#[test]
fn command_split_char_inside_arbitrary_delimiter_substitution_replacement_does_not_split_command() {
    sedx()
        .arg("s@foo@a;b@")
        .write_stdin("foo\n")
        .assert()
        .success()
        .stdout("a;b\n");
}

#[test]
fn semicolon_inside_substitution_replacement_does_not_split_command() {
    sedx()
        .arg("s/foo/a;b/")
        .write_stdin("foo\n")
        .assert()
        .success()
        .stdout("a;b\n");
}

#[test]
fn ere_replacement_double_dollar_before_ampersand_is_literal_dollars_then_match() {
    sedx()
        .args(["-E", r"s/foo/[$$&]/"])
        .write_stdin("foo\n")
        .assert()
        .success()
        .stdout("[$$foo]\n");
}

#[test]
fn bre_flag_requires_escaped_groups_and_quantifiers() {
    // In BRE mode, groups are \(...\) and +, ?, | are literal unless escaped.
    sedx()
        .args(["-B", r"s/\(foo\)\(bar\)/\2\1/"])
        .write_stdin("foobar\n")
        .assert()
        .success()
        .stdout("barfoo\n");
}

#[test]
fn bre_backslash_backref_before_underscore_is_unambiguous() {
    sedx()
        .args(["-B", r"s/\(foo\)/\1_bar/"])
        .write_stdin("foo\n")
        .assert()
        .success()
        .stdout("foo_bar\n");
}

#[test]
fn default_backslash_backref_before_digit_is_unambiguous() {
    sedx()
        .arg(r"s/(foo)/\10/")
        .write_stdin("foo\n")
        .assert()
        .success()
        .stdout("foo0\n");
}

#[test]
fn default_backslash_backref_before_underscore_is_unambiguous() {
    sedx()
        .arg(r"s/(foo)/\1_/")
        .write_stdin("foo\n")
        .assert()
        .success()
        .stdout("foo_\n");
}

#[test]
fn ere_backslash_backref_before_underscore_is_unambiguous() {
    sedx()
        .args(["-E", r"s/(foo)/\1_/"])
        .write_stdin("foo\n")
        .assert()
        .success()
        .stdout("foo_\n");
}

#[test]
fn bre_backslash_backref_before_letters_is_unambiguous() {
    sedx()
        .args(["-B", r"s/\(foo\)/\1bar/"])
        .write_stdin("foo\n")
        .assert()
        .success()
        .stdout("foobar\n");
}

#[test]
fn bre_backslash_backref_before_digit_is_unambiguous() {
    sedx()
        .args(["-B", r"s/\(foo\)/\10/"])
        .write_stdin("foo\n")
        .assert()
        .success()
        .stdout("foo0\n");
}

#[test]
fn bre_bare_ampersand_expands_whole_match() {
    sedx()
        .args(["-B", r"s/foo/[&]/"])
        .write_stdin("foo\n")
        .assert()
        .success()
        .stdout("[foo]\n");
}

#[test]
fn bre_zero_backreference_expands_whole_match() {
    sedx()
        .args(["-B", r"s/\(foo\)/[\0]/"])
        .write_stdin("foo\n")
        .assert()
        .success()
        .stdout("[foo]\n");
}

#[test]
fn bre_replacement_dollar_is_literal_before_ampersand() {
    sedx()
        .args(["-B", r"s/foo/[$&]/"])
        .write_stdin("foo\n")
        .assert()
        .success()
        .stdout("[$foo]\n");
}

#[test]
fn escaped_paren_is_group_in_bre_and_literal_in_pcre() {
    // Proves -B is load-bearing with a clean differentiator:
    //   In BRE, `\(foo\)` is a group matching "foo".
    //   In PCRE, `\(foo\)` is a literal match for the string "(foo)".
    // Same input "foo" produces different results under each flavor.

    // BRE: matches and substitutes.
    sedx()
        .args(["-B", r"s/\(foo\)/X/"])
        .write_stdin("foo\n")
        .assert()
        .success()
        .stdout("X\n");

    // PCRE (default): no match; input is unchanged.
    sedx()
        .arg(r"s/\(foo\)/X/")
        .write_stdin("foo\n")
        .assert()
        .success()
        .stdout("foo\n");
}

#[test]
fn substitution_zero_occurrence_replaces_all_matches() {
    sedx()
        .arg("s/foo/bar/0")
        .write_stdin("foo foo\n")
        .assert()
        .success()
        .stdout("bar bar\n");
}

#[test]
fn substitution_multi_digit_nth_match_flag() {
    sedx()
        .arg("s/a/X/10")
        .write_stdin("a a a a a a a a a a a\n")
        .assert()
        .success()
        .stdout("a a a a a a a a a X a\n");
}

#[test]
fn substitution_nth_plus_global_replaces_from_nth_match_onward() {
    sedx()
        .arg("s/a/X/3g")
        .write_stdin("a a a a\n")
        .assert()
        .success()
        .stdout("a a X X\n");
}

#[test]
fn substitution_nth_plus_global_replaces_zero_width_match_at_start() {
    sedx()
        .arg("s/^/X/1g")
        .write_stdin("abc\n")
        .assert()
        .success()
        .stdout("Xabc\n");
}

#[test]
fn direct_dollar_ampersand_expands_whole_match() {
    sedx()
        .arg(r"s/foobar/[$&]/")
        .write_stdin("foobar\n")
        .assert()
        .success()
        .stdout("[foobar]\n");
}

#[test]
fn direct_dollar_ampersand_expands_whole_match_for_nth_substitution() {
    sedx()
        .arg(r"s/(foo)(bar)/[$&]/2")
        .write_stdin("foobar foobar\n")
        .assert()
        .success()
        .stdout("foobar [foobar]\n");
}

#[test]
fn escaped_dollar_preserves_literal_dollar_ampersand() {
    sedx()
        .arg(r"s/foo/[$$&]/")
        .write_stdin("foo\n")
        .assert()
        .success()
        .stdout("[$&]\n");
}

#[test]
fn escaped_dollar_preserves_literal_dollar_ampersand_for_nth_substitution() {
    sedx()
        .arg(r"s/foo/[$$&]/2")
        .write_stdin("foo foo\n")
        .assert()
        .success()
        .stdout("foo [$&]\n");
}

#[test]
fn bre_replacement_newline_produces_actual_newline() {
    sedx()
        .args(["-B", r"s/foo/bar\nbaz/"])
        .write_stdin("foo\n")
        .assert()
        .success()
        .stdout("bar\nbaz\n");
}

#[test]
fn ere_replacement_newline_produces_actual_newline() {
    sedx()
        .args(["-E", r"s/foo/bar\nbaz/"])
        .write_stdin("foo\n")
        .assert()
        .success()
        .stdout("bar\nbaz\n");
}

#[test]
fn ere_escaped_replacement_newline_stays_literal() {
    sedx()
        .args(["-E", r"s/foo/bar\\nbaz/"])
        .write_stdin("foo\n")
        .assert()
        .success()
        .stdout("bar\\nbaz\n");
}

#[test]
fn ere_nth_substitution_expands_backrefs() {
    sedx()
        .args(["-E", r"s/(foo)(bar)/\2\1/2"])
        .write_stdin("foobar foobar\n")
        .assert()
        .success()
        .stdout("foobar barfoo\n");
}

#[test]
fn ere_nth_substitution_expands_whole_match() {
    sedx()
        .args(["-E", r"s/foobar/[&]/2"])
        .write_stdin("foobar foobar\n")
        .assert()
        .success()
        .stdout("foobar [foobar]\n");
}

fn assert_bre_substitution(scripts: [&str; 2], input: &str, expected: &str) {
    let dir = TempDir::new().unwrap();
    let home = dir.path().join("sedx-home");
    for script in scripts {
        common::sedx_isolated(&home)
            .env("LC_ALL", "C")
            .args(["-B", "-e", script])
            .write_stdin(input)
            .assert()
            .success()
            .stdout(expected.to_owned())
            .stderr("");

        for mode in ["--no-streaming", "--streaming"] {
            let file = common::write_file(dir.path(), "input.txt", input);
            let result = common::sedx_isolated(&home)
                .env("LC_ALL", "C")
                .args(["-B", "-e", script, mode, "--json", "--force", "--no-backup"])
                .arg(&file)
                .assert()
                .success()
                .stderr("");
            let report: serde_json::Value =
                serde_json::from_slice(&result.get_output().stdout).unwrap();
            assert_eq!(
                report["files"][0]["is_streaming"],
                mode == "--streaming",
                "{mode} {script}: {report}"
            );
            assert_eq!(
                std::fs::read(&file).unwrap(),
                expected.as_bytes(),
                "{mode} {script}"
            );
        }
    }
}

#[test]
fn bre_literal_opening_bracket_preserves_class_syntax() {
    assert_bre_substitution(["s#[[/]#X#", "s/[[/]/X/"], "[\n/\nz\n", "X\nX\nz\n");
    let input = "]\n[\n/\n3\nb\nz\n";
    assert_bre_substitution(
        ["s#[][/[:digit:]a-c]#X#", "s/[][/[:digit:]a-c]/X/"],
        input,
        "X\nX\nX\nX\nX\nz\n",
    );
    assert_bre_substitution(
        ["s#[^][/[:digit:]a-c]#X#", "s/[^][/[:digit:]a-c]/X/"],
        input,
        "]\n[\n/\n3\nb\nX\n",
    );
}

#[test]
fn bre_literal_opening_bracket_preserves_adjacent_members_and_ranges() {
    // GNU sed 4.10, LC_ALL=C: duplicate '&' and '~' are literal members.
    for (members, input, expected) in [
        ("[[&&/]", "[\n/\n&\nz\n", "X\nX\nX\nz\n"),
        ("[[~~/]", "[\n/\n~\nz\n", "X\nX\nX\nz\n"),
        ("[^[[&&/]", "[\n/\n&\nz\n", "[\n/\n&\nX\n"),
        ("[[-a/]", "[\n/\n]\na\nb\n", "X\nX\nX\nX\nb\n"),
        ("[--/[]", "-\n.\n/\n[\n0\n", "X\nX\nX\nX\n0\n"),
        ("[---/[]", "-\n.\n/\n[\n0\n", "X\n.\nX\nX\n0\n"),
    ] {
        let hash = format!("s#{members}#X#");
        let slash = format!("s/{members}/X/");
        assert_bre_substitution([&hash, &slash], input, expected);
    }
}

#[test]
fn bre_literal_opening_bracket_preserves_posix_elements() {
    // GNU sed 4.10, LC_ALL=C: collating symbols can delimit ranges.
    // An equivalence class matches its member without matching its markers.
    for (members, input, expected) in [
        ("[[[.a.]/]", "[\n/\na\n.\nz\n", "X\nX\nX\n.\nz\n"),
        ("[[[=a=]/]", "[\n/\na\n=\nz\n", "X\nX\nX\n=\nz\n"),
        (r"[[[.\x2e.]/]", "[\n/\n.\n=\nz\n", "X\nX\nX\n=\nz\n"),
        (r"[[[=\x3d=]/]", "[\n/\n.\n=\nz\n", "X\nX\n.\nX\nz\n"),
        (
            "[[[.a.]-c/]",
            "[\n/\na\nb\nc\n.\nz\n",
            "X\nX\nX\nX\nX\n.\nz\n",
        ),
        (
            "[[a-[.c.]/]",
            "[\n/\na\nb\nc\n.\nz\n",
            "X\nX\nX\nX\nX\n.\nz\n",
        ),
        (
            "[^[[[.].][=a=]/]",
            "[\n/\n]\na\n.\n=\nz\n",
            "[\n/\n]\na\nX\nX\nX\n",
        ),
    ] {
        let hash = format!("s#{members}#X#");
        let slash = format!("s/{members}/X/");
        assert_bre_substitution([&hash, &slash], input, expected);
    }
}

#[test]
fn bre_invalid_classes_with_literal_opening_bracket_do_not_rewrite_files() {
    let dir = TempDir::new().unwrap();
    let home = dir.path().join("sedx-home");
    let input = "[\n/\nz\n";
    // GNU sed 4.10, LC_ALL=C: '[' to '-' is reversed, and a completed
    // range cannot supply the start of another range.
    for (members, diagnostic) in [
        ("[[--/]", "Invalid range end"),
        ("[[a-c--/]", "Invalid range end"),
        ("[[/[:word:]]", "Invalid character class name"),
        ("[[/[::]]", "Invalid character class name"),
        ("[[[.ab.]/]", "Invalid collation character"),
        ("[[[=ab=]/]", "Invalid collation character"),
        ("[[[=a=]-c/]", "Invalid range end"),
        ("[[a-[=c=]/]", "Invalid range end"),
        ("[[[:digit:]-/]", "Invalid range end"),
        ("[[a-[:digit:]/]", "Invalid range end"),
        (r"[[/\x5b:digit]]", "Unmatched ["),
        (r"[[/\x5b.a]]", "Unmatched ["),
        (r"[[/\x5b=a]]", "Unmatched ["),
    ] {
        for script in [format!("s#{members}#X#"), format!("s/{members}/X/")] {
            common::sedx_isolated(&home)
                .env("LC_ALL", "C")
                .args(["-B", "-e", &script])
                .write_stdin(input)
                .assert()
                .code(1)
                .stdout("")
                .stderr(predicate::str::contains(diagnostic));

            for mode in ["--no-streaming", "--streaming"] {
                let file = common::write_file(dir.path(), "input.txt", input);
                let result = common::sedx_isolated(&home)
                    .env("LC_ALL", "C")
                    .args([
                        "-B",
                        "-e",
                        &script,
                        mode,
                        "--json",
                        "--force",
                        "--no-backup",
                    ])
                    .arg(&file)
                    .assert()
                    .code(1)
                    .stderr(predicate::str::contains(diagnostic));
                let report: serde_json::Value =
                    serde_json::from_slice(&result.get_output().stdout).unwrap();
                assert_eq!(report["files"], serde_json::json!([]));
                assert_eq!(std::fs::read(file).unwrap(), input.as_bytes());
            }
        }
    }
}

#[test]
fn sed_unclosed_class_with_literal_opening_bracket_is_rejected() {
    let dir = TempDir::new().unwrap();
    let home = dir.path().join("sedx-home");
    // GNU sed 4.10, LC_ALL=C: a lone ']' closes neither an
    // unfinished POSIX element nor the bracket expression containing it.
    for (class, input) in [
        ("[[/", "[\n/\nz\n"),
        ("[[/[:digit]", "[\n/\n3\nd\n:\nz\n"),
        ("[[/[.a]", "[\n/\na\n.\nz\n"),
        ("[[/[=a]", "[\n/\na\n=\nz\n"),
        ("[[[...]/]", "[\n/\n.\n=\n:\nz\n"),
        ("[[[===]/]", "[\n/\n.\n=\n:\nz\n"),
        ("[[[:::]/]", "[\n/\n.\n=\n:\nz\n"),
    ] {
        for delimiter in ['#', '/'] {
            let script = format!("s{delimiter}{class}{delimiter}X{delimiter}");
            for dialect in ["-B", "-E"] {
                common::sedx_isolated(&home)
                    .env("LC_ALL", "C")
                    .args([dialect, "-e", &script])
                    .write_stdin(input)
                    .assert()
                    .code(1)
                    .stdout("")
                    .stderr(predicate::str::contains("missing closing delimiter"));

                for mode in ["--no-streaming", "--streaming"] {
                    let file = common::write_file(dir.path(), "input.txt", input);
                    let result = common::sedx_isolated(&home)
                        .env("LC_ALL", "C")
                        .args([
                            dialect,
                            "-e",
                            &script,
                            mode,
                            "--json",
                            "--force",
                            "--no-backup",
                        ])
                        .arg(&file)
                        .assert()
                        .code(1)
                        .stderr(predicate::str::contains("missing closing delimiter"));
                    let report: serde_json::Value =
                        serde_json::from_slice(&result.get_output().stdout).unwrap();
                    assert_eq!(
                        report,
                        serde_json::json!({"expression": script, "files": []})
                    );
                    assert_eq!(
                        std::fs::read(file).unwrap(),
                        input.as_bytes(),
                        "{mode} {script}"
                    );
                }
            }
        }
    }
}

#[test]
fn modern_nested_class_keeps_set_intersection() {
    sedx()
        .arg("s/[a-c&&[b-d]]/X/g")
        .write_stdin("abcd[&]\n")
        .assert()
        .success()
        .stdout("aXXd[&]\n");
}

#[test]
fn bre_literal_operators_survive_delimiter_changes() {
    for (scripts, input, expected) in [
        (["s/a+b/X/", r"s+a\+b+X+"], "a+b aab\n", "X aab\n"),
        (["s/a?b/X/", r"s?a\?b?X?"], "a?b ab\n", "X ab\n"),
        (["s/a|b/X/", r"s|a\|b|X|"], "a|b ab\n", "X ab\n"),
        (["s/(foo)/X/", r"s(\(foo)(X("], "(foo) foo\n", "X foo\n"),
        (["s/(foo)/X/", r"s)(foo\))X)"], "(foo) foo\n", "X foo\n"),
        (["s/a{2}/X/", r"s{a\{2}{X{"], "a{2} aa\n", "X aa\n"),
        (["s/a{2}/X/", r"s}a{2\}}X}"], "a{2} aa\n", "X aa\n"),
    ] {
        assert_bre_substitution(scripts, input, expected);
    }
}

#[test]
fn bre_escaped_operators_survive_delimiter_changes() {
    for (pattern, replacement, input, expected) in [
        (r"^a\+b$", "X", "aab\na+b\n", "X\na+b\n"),
        (r"^a\?b$", "X", "b\nab\na?b\n", "X\nX\na?b\n"),
        (r"^\(a\|b\)$", "X", "a\nb\na|b\n", "X\nX\na|b\n"),
        (r"^\(foo\)$", r"[\1]", "foo\nbar\n", "[foo]\nbar\n"),
        (r"^a\{2\}$", "X", "aa\na{2}\n", "X\na{2}\n"),
        (r"^a\{2,3\}$", "X", "aa\naaa\naaaa\n", "X\nX\naaaa\n"),
        (r"^a\{2,\}$", "X", "a\naa\naaaa\n", "a\nX\nX\n"),
    ] {
        let slash = format!("s/{pattern}/{replacement}/");
        let hash = format!("s#{pattern}#{replacement}#");
        assert_bre_substitution([&slash, &hash], input, expected);
    }
}

#[test]
fn bre_class_syntax_and_backslash_parity_survive_delimiter_changes() {
    for (scripts, input, expected) in [
        ([r"s/^[+?]\+$/X/", r"s?^[+?]\+$?X?"], "+??\nx\n", "X\nx\n"),
        (
            [r"s/^[|()]\+$/X/", r"s|^[\|()]\+$|X|"],
            "|()\nx\n",
            "X\nx\n",
        ),
        ([r"s/^[{}]\+$/X/", r"s}^[{}]\+$}X}"], "{}\nx\n", "X\nx\n"),
        ([r"s/^[^+?]\+$/X/", r"s?^[^+?]\+$?X?"], "abc\n?\n", "X\n?\n"),
        (
            [r"s#^[[:alpha:]/]\+$#X#", r"s/^[[:alpha:]/]\+$/X/"],
            "a/b\n1\n",
            "X\n1\n",
        ),
        ([r"s#^[]/]\+$#X#", r"s/^[]/]\+$/X/"], "]/]\n1\n", "X\n1\n"),
        ([r"s/^[a\-z]$/X/", r"s#^[a\-z]$#X#"], "-\nm\n", "-\nX\n"),
        (
            [r"s/^a\\+b$/X/", r"s+^a\\\+b$+X+"],
            "a\\+b\nab\n",
            "X\nab\n",
        ),
        ([r"s/^a\\$/X/", r"s$^a\\$X$"], "a\\\na\n", "X\na\n"),
    ] {
        assert_bre_substitution(scripts, input, expected);
    }
}

#[test]
fn bre_hyphen_delimiter_preserves_class_ranges() {
    for (scripts, input, expected) in [
        ([r"s-^[a-z]$-X-", r"s-^[a\-z]$-X-"], "-\nm\n", "-\nX\n"),
        ([r"s/^[^a-z]$/X/", r"s-^[^a\-z]$-X-"], "-\nm\n", "X\nm\n"),
        ([r"s/^[0-9]$/X/", r"s-^[0-9]$-X-"], "-\n5\n", "-\nX\n"),
        (
            [r"s/^[-az]$/X/", r"s-^[-az]$-X-"],
            "-\na\nm\nz\n",
            "X\nX\nm\nX\n",
        ),
        (
            [r"s/^[a-z-]$/X/", r"s-^[a\-z\-]$-X-"],
            "-\nm\n5\n",
            "X\nX\n5\n",
        ),
    ] {
        assert_bre_substitution(scripts, input, expected);
    }
}

#[test]
fn invalid_bre_operator_does_not_modify_files() {
    let dir = TempDir::new().unwrap();
    let home = dir.path().join("sedx-home");
    let input = "foo\n";
    for mode in ["--no-streaming", "--streaming"] {
        let file = common::write_file(dir.path(), "input.txt", input);
        let result = common::sedx_isolated(&home)
            .args([
                "-B",
                mode,
                "--json",
                "--force",
                "--no-backup",
                r"s/\(foo/X/",
            ])
            .arg(&file)
            .assert()
            .code(1);
        let report: serde_json::Value =
            serde_json::from_slice(&result.get_output().stdout).unwrap();
        assert_eq!(report["files"], serde_json::json!([]));
        assert_eq!(std::fs::read(&file).unwrap(), input.as_bytes());
    }
}

#[test]
fn sed_rejects_invalid_flags_addresses_and_delimiters_before_rewriting() {
    let dir = TempDir::new().unwrap();
    for flavor in ["-B", "-E"] {
        for script in [
            r"s/\(a\)/\&\1$1/0",
            "s/a/X/gg",
            "s/a/X/pp",
            r"sc\ccXc",
            r"\§a§d",
            "/a/!!d",
        ] {
            for mode in ["--streaming", "--no-streaming"] {
                let file = common::write_file(dir.path(), "input", "aa\n");
                common::sedx_isolated(dir.path())
                    .args([flavor, mode, script])
                    .arg(&file)
                    .assert()
                    .code(1);
                assert_eq!(std::fs::read(&file).unwrap(), b"aa\n");
            }
        }
    }
}

#[test]
fn backslash_range_endpoint_depends_on_collation() {
    let dir = TempDir::new().unwrap();
    // In C the range from backslash to '9' is descending.
    for mode in ["--streaming", "--no-streaming"] {
        let file = common::write_file(dir.path(), "input", "-\n5\n");
        common::sedx_isolated(dir.path())
            .env("LC_ALL", "C")
            .args(["-B", mode, r"s-^[0\-9]$-X-"])
            .arg(&file)
            .assert()
            .code(1);
        assert_eq!(std::fs::read(&file).unwrap(), b"-\n5\n");
    }
}

#[test]
fn modern_previous_regex_keeps_unicode_classes_and_named_captures() {
    // The address matches a run of Unicode decimal digits and names its capture.
    // The substitution reuses that pattern and prefixes each captured run with X.
    let script = r"/(?P<digit>\d+)/s//X${digit}/g";
    let input = "١٢a3";
    let expected = "X١٢aX3";
    let dir = TempDir::new().unwrap();
    let config_dir = dir.path().join(".sedx");
    std::fs::create_dir(&config_dir).unwrap();
    std::fs::write(
        config_dir.join("config.toml"),
        "[compatibility]\nshow_warnings = false\n",
    )
    .unwrap();
    let file = dir.path().join("input");
    for mode in ["--streaming", "--no-streaming"] {
        common::sedx_isolated(dir.path())
            .args([mode, "-e", script])
            .write_stdin(input)
            .assert()
            .code(0)
            .stdout(expected)
            .stderr("");
        std::fs::write(&file, input).unwrap();
        let result = common::sedx_isolated(dir.path())
            .args([mode, "--force", "--no-backup", "--json", "-e", script])
            .arg(&file)
            .assert()
            .code(0)
            .stderr("");
        let report: serde_json::Value =
            serde_json::from_slice(&result.get_output().stdout).unwrap();
        assert_eq!(report["files"][0]["is_streaming"], mode == "--streaming");
        assert_eq!(std::fs::read(&file).unwrap(), expected.as_bytes());
    }
}
