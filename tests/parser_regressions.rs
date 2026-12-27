mod common;

use predicates::prelude::*;
use sedx::{Address, Command, parser::parse_sed_expression};
use tempfile::TempDir;

#[test]
fn pattern_address_with_b_before_branch_does_not_panic() {
    let home = TempDir::new().unwrap();
    common::sedx_isolated(home.path())
        .arg("/bar/b skip; :skip")
        .write_stdin("AAA\nbar\nCCC\n")
        .assert()
        .success()
        .stdout("AAA\nbar\nCCC\n")
        .stderr(predicate::str::is_empty());
}

#[test]
fn pattern_address_with_t_before_test_branch_does_not_panic() {
    let home = TempDir::new().unwrap();
    common::sedx_isolated(home.path())
        .arg("/test/t done; :done")
        .write_stdin("test\n")
        .assert()
        .success()
        .stdout("test\n")
        .stderr(predicate::str::is_empty());
}

#[test]
fn pattern_address_with_uppercase_t_before_test_false_does_not_panic() {
    let home = TempDir::new().unwrap();
    common::sedx_isolated(home.path())
        .arg("/TEST/T done; :done")
        .write_stdin("TEST\n")
        .assert()
        .success();
}

#[test]
fn custom_delimiter_address_prints_matching_line_under_quiet_mode() {
    let home = TempDir::new().unwrap();
    common::sedx_isolated(home.path())
        .args(["-n", r"\#alpha#p"])
        .write_stdin("alpha\nbeta\n")
        .assert()
        .success()
        .stdout("alpha\n")
        .stderr(predicate::str::is_empty());
}

#[test]
fn custom_delimiter_address_with_comma_prints_matching_line_under_quiet_mode() {
    let home = TempDir::new().unwrap();
    common::sedx_isolated(home.path())
        .args(["-n", r"\#a,b#p"])
        .write_stdin("a,b\nother\n")
        .assert()
        .success()
        .stdout("a,b\n")
        .stderr(predicate::str::is_empty());
}

#[test]
fn custom_delimiter_range_with_comma_in_start_pattern_prints_range() {
    let home = TempDir::new().unwrap();
    common::sedx_isolated(home.path())
        .args(["-n", r"\#a,b#,\#c#p"])
        .write_stdin("before\na,b\nc\nafter\n")
        .assert()
        .success()
        .stdout("a,b\nc\n")
        .stderr(predicate::str::is_empty());
}

#[test]
fn slash_delimited_pattern_range_can_gate_slash_delimited_substitution() {
    let script = "/A/,/B/s/^/x:/";
    assert_eq!(
        parse_sed_expression(script).unwrap(),
        [Command::Substitution {
            pattern: "^".into(),
            replacement: "x:".into(),
            flags: Default::default(),
            range: Some((
                Address::Pattern("A".into()),
                Address::RangeEndPattern("B".into()),
            )),
        }]
    );

    let home = TempDir::new().unwrap();
    let path = common::write_file(home.path(), "input.txt", "before\nA\nmid\nB\nafter\n");
    common::sedx_isolated(home.path())
        .args(["--streaming", script])
        .arg(&path)
        .assert()
        .success()
        .stderr(predicate::str::is_empty());
    assert_eq!(common::read_file(&path), "before\nx:A\nx:mid\nx:B\nafter\n");
}

#[test]
fn custom_delimiter_address_with_semicolon_can_gate_substitution() {
    let home = TempDir::new().unwrap();
    common::sedx_isolated(home.path())
        .arg(r"\#a;b#s/foo/c;d/")
        .write_stdin("a;b foo\n")
        .assert()
        .success()
        .stdout("a;b c;d\n")
        .stderr(predicate::str::is_empty());
}

#[test]
fn grouped_custom_delimiter_address_with_brace_can_gate_substitution() {
    let home = TempDir::new().unwrap();
    common::sedx_isolated(home.path())
        .arg(r"{\#addr\{x#s/foo/a;b/}")
        .write_stdin("addr{x foo\n")
        .assert()
        .success()
        .stdout("addr{x a;b\n")
        .stderr(predicate::str::is_empty());
}

#[test]
fn grouped_custom_delimiter_range_with_comma_in_start_pattern_prints_range() {
    let home = TempDir::new().unwrap();
    common::sedx_isolated(home.path())
        .args(["-n", r"\#a,b#,\#c#{p}"])
        .write_stdin("before\na,b\nc\nafter\n")
        .assert()
        .success()
        .stdout("a,b\nc\n")
        .stderr(predicate::str::is_empty());
}

#[test]
fn grouped_custom_delimiter_range_with_brace_in_start_pattern_prints_range() {
    let home = TempDir::new().unwrap();
    common::sedx_isolated(home.path())
        .args(["-n", r"\#a\{b#,\#c#{p}"])
        .write_stdin("before\na{b\nc\nafter\n")
        .assert()
        .success()
        .stdout("a{b\nc\n")
        .stderr(predicate::str::is_empty());
}

#[test]
fn top_level_splitter_ignores_escaped_brace_in_custom_delimiter_address() {
    let home = TempDir::new().unwrap();
    common::sedx_isolated(home.path())
        .args(["-n", r"\#a\{b#,\#c#{p};p"])
        .write_stdin("before\na{b\nc\nafter\n")
        .assert()
        .success()
        .stdout("before\na{b\na{b\nc\nc\nafter\n")
        .stderr(predicate::str::is_empty());
}

#[test]
fn group_parser_rejects_trailing_command_without_semicolon_separator() {
    let home = TempDir::new().unwrap();
    common::sedx_isolated(home.path())
        .arg("{p}p")
        .write_stdin("line\n")
        .assert()
        .failure()
        .stderr(predicate::str::contains(
            "unexpected trailing content after group command: p",
        ));
}

#[test]
fn group_comment_ends_at_newline_before_the_next_command() {
    let commands = parse_sed_expression("{s/a/b/}# ignored };d\ns/b/c/").unwrap();
    assert!(matches!(
        commands.as_slice(),
        [Command::Group { commands, .. }, Command::Substitution { .. }]
            if matches!(commands.as_slice(), [Command::Substitution { .. }])
    ));
}

#[test]
fn group_parser_ignores_literal_closing_brace_in_custom_delimiter_address() {
    let script = r"{\#a}b#p};p";
    let commands = parse_sed_expression(script).unwrap();
    assert!(matches!(
        commands.as_slice(),
        [Command::Group { range: None, commands }, Command::Print { .. }]
            if commands == &[Command::Print {
                range: (Address::Pattern("a}b".into()), Address::Pattern("a}b".into())),
            }]
    ));

    let home = TempDir::new().unwrap();
    let path = common::write_file(home.path(), "input.txt", "x\na}b\n");
    common::sedx_isolated(home.path())
        .args(["--streaming", "-n", script])
        .arg(&path)
        .assert()
        .success()
        .stderr(predicate::str::is_empty())
        .stdout(predicate::str::starts_with(format!(
            "{}\nx\na}}b\na}}b\n",
            path.canonicalize().unwrap().display()
        )));
    assert_eq!(common::read_file(&path), "x\na}b\na}b\n");
}

#[test]
fn group_parser_ignores_literal_closing_brace_in_substitution_replacement() {
    let home = TempDir::new().unwrap();
    common::sedx_isolated(home.path())
        .arg(r"{s/foo/}/;p}")
        .write_stdin("foo\n")
        .assert()
        .success()
        .stdout("}\n}\n")
        .stderr(predicate::str::is_empty());
}

#[test]
fn group_parser_ignores_literal_closing_brace_in_arbitrary_delimiter_substitution_replacement() {
    let home = TempDir::new().unwrap();
    common::sedx_isolated(home.path())
        .arg(r"{s@foo@}@;p}")
        .write_stdin("foo\n")
        .assert()
        .success()
        .stdout("}\n}\n")
        .stderr(predicate::str::is_empty());
}

#[test]
fn group_parser_ignores_literal_closing_brace_in_substitution_pattern() {
    let home = TempDir::new().unwrap();
    common::sedx_isolated(home.path())
        .args(["-n", r"{s/foo}bar/X/;p}"])
        .write_stdin("foo}bar\nfoo\n")
        .assert()
        .success()
        .stdout("X\nfoo\n")
        .stderr(predicate::str::is_empty());
}

#[test]
fn malformed_substitution_inside_group_reports_substitution_error() {
    let home = TempDir::new().unwrap();
    common::sedx_isolated(home.path())
        .arg(r"{s/foo/bar};p}")
        .write_stdin("foo\n")
        .assert()
        .failure()
        .stderr(predicate::str::contains(
            "missing closing delimiter: missing third '/' delimiter after replacement",
        ));
}

#[test]
fn custom_delimiter_address_can_gate_branch_command() {
    let home = TempDir::new().unwrap();
    common::sedx_isolated(home.path())
        .arg(r"\#alpha#b done; :done")
        .write_stdin("alpha\n")
        .assert()
        .success()
        .stderr(predicate::str::is_empty());
}

#[test]
fn custom_delimiter_address_does_not_confuse_write_command_detection() {
    let home = TempDir::new().unwrap();
    common::sedx_isolated(home.path())
        .current_dir(home.path())
        .arg(r"\#aw# w out.txt")
        .write_stdin("aw\nother\n")
        .assert()
        .success()
        .stderr(predicate::str::is_empty());
    assert_eq!(common::read_file(&home.path().join("out.txt")), "aw\n");
}

#[test]
fn nested_groups_keep_command_order_and_semicolon_delimiters() {
    let print = Command::Print {
        range: (Address::Any, Address::Any),
    };
    assert_eq!(
        parse_sed_expression("{p;{s;foo;bar;;p};p};p").unwrap(),
        [
            Command::Group {
                range: None,
                commands: vec![
                    print.clone(),
                    Command::Group {
                        range: None,
                        commands: vec![
                            Command::Substitution {
                                pattern: "foo".into(),
                                replacement: "bar".into(),
                                flags: Default::default(),
                                range: None,
                            },
                            print.clone(),
                        ],
                    },
                    print.clone(),
                ],
            },
            print,
        ]
    );
}

#[test]
fn utf8_and_escaped_delimiters_keep_fields_intact() {
    let script = r"\🦀é\🦀,;}🦀,/終/s§x\§;§y\§}§;p";
    let commands = parse_sed_expression(script).unwrap();
    assert!(matches!(
        commands.as_slice(),
        [Command::Substitution { range: Some((Address::Pattern(start), Address::RangeEndPattern(end))),
            pattern, replacement, .. }, Command::Print { .. }]
            if start == r"é\🦀,;}" && end == "終" && pattern == r"x\§;" && replacement == r"y\§}"
    ));
}

#[test]
fn structural_characters_can_be_address_delimiters() {
    for script in [
        r"\,alpha,p",
        r"\;alpha;p",
        r"\{alpha{p",
        r"\}alpha}p",
        r"\!alpha!p",
    ] {
        let home = TempDir::new().unwrap();
        common::sedx_isolated(home.path())
            .args(["-n", script])
            .write_stdin("alpha\nbeta\n")
            .assert()
            .success()
            .stdout("alpha\n")
            .stderr(predicate::str::is_empty());
    }
}

#[test]
fn custom_delimiter_with_command_letter_can_gate_read() {
    let home = TempDir::new().unwrap();
    common::write_file(home.path(), "data.txt", "extra\n");
    common::sedx_isolated(home.path())
        .current_dir(home.path())
        .arg(r"\#ar#r data.txt")
        .write_stdin("ar\nother\n")
        .assert()
        .success()
        .stdout("ar\nextra\nother\n")
        .stderr(predicate::str::is_empty());
}

#[test]
fn file_commands_preserve_braces_in_filenames() {
    let home = TempDir::new().unwrap();
    let source = common::write_file(home.path(), "{source;two}.txt", "extra\nsecond\n");
    for mode in [None, Some("--streaming"), Some("--no-streaming")] {
        for (script, expected) in [
            ("r {source;two}.txt", "foo\nextra\nsecond\n"),
            ("{R {source;two}.txt\n};:done", "foo\nextra\n"),
            ("w {one;two}.txt", "foo\n"),
            ("w {written}.txt", "foo\n"),
            ("W {first}.txt\n:done", "foo\n"),
        ] {
            let mut sedx = common::sedx_isolated(home.path());
            sedx.current_dir(home.path()).args(mode).arg(script);
            if mode.is_some() {
                let input = common::write_file(home.path(), "input.txt", "foo\n");
                sedx.arg(&input).assert().success();
                assert_eq!(common::read_file(&input), expected);
            } else {
                sedx.write_stdin("foo\n")
                    .assert()
                    .success()
                    .stdout(expected);
            }
        }
        assert!(!home.path().join("{one").exists());
        for name in ["{one;two}.txt", "{written}.txt", "{first}.txt"] {
            let path = home.path().join(name);
            assert_eq!(common::read_file(&path), "foo\n");
            std::fs::remove_file(path).unwrap();
        }
        assert_eq!(common::read_file(&source), "extra\nsecond\n");
    }
}

#[test]
fn top_level_flow_commands_preserve_braces_in_labels() {
    let home = TempDir::new().unwrap();
    for (script, command_count, expected) in [
        ("b {done};d;:{done}", 3, "foo\n"),
        ("T {done};d;:{done}", 3, "foo\n"),
        ("s/foo/bar/;t {done};d;:{done}", 4, "bar\n"),
        ("b {x;:y};d;:{x;:y}", 3, "foo\n"),
        ("b {done};s/foo/#/;:{done}", 3, "foo\n"),
    ] {
        assert_eq!(parse_sed_expression(script).unwrap().len(), command_count);
        common::sedx_isolated(home.path())
            .arg(script)
            .write_stdin("foo\n")
            .assert()
            .success()
            .stdout(expected);
    }
}

#[test]
fn malformed_scripts_return_diagnostics() {
    let home = TempDir::new().unwrap();
    for (script, message) in [
        ("/", "pattern address is missing closing '/'"),
        (r"\🦀é", "pattern address is missing closing '🦀'"),
        ("{p", "group command is missing closing '}'"),
        ("p}", "unexpected closing '}'"),
        ("{p p}", "expected ';'"),
        ("{{p}p}", "expected ';'"),
    ] {
        common::sedx_isolated(home.path())
            .arg(script)
            .write_stdin("input\n")
            .assert()
            .code(1)
            .stderr(predicate::str::contains(message));
    }
}

#[test]
fn grouped_substitution_with_literal_separator_works_in_both_file_modes() {
    for mode in ["--streaming", "--no-streaming"] {
        let home = TempDir::new().unwrap();
        let path = common::write_file(home.path(), "input.txt", "foo\nother\n");
        common::sedx_isolated(home.path())
            .args([mode, r"{s@foo@};@;s@^}@x@}"])
            .arg(&path)
            .assert()
            .success()
            .stderr(predicate::str::is_empty());
        assert_eq!(common::read_file(&path), "x;\nother\n");
    }
}

#[test]
fn text_commands_preserve_braces_before_a_newline() {
    let home = TempDir::new().unwrap();
    for (text_command, expected) in [
        (r"a\{marker}", "foo\n{marker}\n"),
        (r"a\{one;:two}", "foo\n{one;:two}\n"),
        ("{a\\{marker}\n}", "foo\n{marker}\n"),
        ("{{a\\{猫;{inner;:two}}\n}}", "foo\n{猫;{inner;:two}}\n"),
        (r"i\{marker}", "{marker}\nfoo\n"),
        (r"c\{marker}", "{marker}\n"),
    ] {
        let script = format!("{text_command}\n:done");
        assert_eq!(parse_sed_expression(&script).unwrap().len(), 2);
        common::sedx_isolated(home.path())
            .arg(text_command)
            .write_stdin("foo\n")
            .assert()
            .success()
            .stdout(expected)
            .stderr(predicate::str::is_empty());

        for mode in ["--streaming", "--no-streaming"] {
            let path = common::write_file(home.path(), "input.txt", "foo\n");
            common::sedx_isolated(home.path())
                .args([mode, &script])
                .arg(&path)
                .assert()
                .success()
                .stderr(predicate::str::is_empty());
            assert_eq!(common::read_file(&path), expected);
        }
    }
}

#[test]
fn closing_brace_ends_a_group_after_a_text_command() {
    let commands = parse_sed_expression("{a\\marker\n};p").unwrap();
    assert!(matches!(
        commands.as_slice(),
        [Command::Group { commands, .. }, Command::Print { .. }]
            if matches!(commands.as_slice(), [Command::Append { text, .. }] if text.as_bytes() == b"marker")
    ));
    assert!(parse_sed_expression("p}").is_err());
    assert!(parse_sed_expression(r"{a\marker}").is_err());
}

#[test]
fn substitution_requires_a_separator_before_the_next_command() {
    let home = TempDir::new().unwrap();
    for script in [
        "s/foo/bar//bar/s/bar/baz/",
        "s/foo/bar/s;p;p;",
        "s/foo/bar//bar/d",
        "s/foo/bar//bar/",
        "s/foo/bar/d",
        "s/foo/bar/1s;p;p;",
        "s/foo/bar/s/bar/baz",
        "s/foo/bar/sXbar",
        "s/foo/bar/sXbarXbaz",
        "s/foo/bar/gs@bar",
        r"s/foo/bar/i\hello",
    ] {
        let error = sedx::parser::substitution::parse_substitution(script).unwrap_err();
        assert!(
            error.to_string().contains("expected ';'"),
            "{script}: {error}"
        );
    }
    for script in [
        "s/foo/bar/ d",
        "s/foo/bar/d",
        "{s/foo/bar/ d}",
        "{s/foo/bar/d}",
        "{s/foo/bar/g1d}",
        "{s/foo/bar/1s;p;p;}",
        // These semicolons can separate print commands or delimit a joined substitution.
        "{s/foo/bar/2s; p; p; p}",
        "{s/foo/bar/2s;p;p;p}",
        "{s/foo/bar/2s;:a;:b;}",
        "{s/foo/bar/1s}p}p}}",
        "{s@foo@bar@g d}",
        "s/foo/bar/s/bar/baz/",
        "{s/foo/bar/s/bar/baz/}",
        "{s/foo/bar/s/bar/baz}",
        "{s/foo/bar/sXbar}",
        "{s/foo/bar/sX}",
        "{{s/foo/bar/gi1sяbar}}",
        "{s/foo/bar/sgbar;p}",
        "{s/foo/bar/s2bar}",
        "{s/foo/bar/s bar}",
        "{s/foo/bar/sXbarXbaz}",
        "{s/foo/bar/sXbarXbazX}",
        "{{s/foo/bar/gi1sяbarяbaz}}",
        "{s/foo/bar/s2bar2baz}",
        "{s/foo/bar/s bar baz}",
        "{s/foo/bar/gs@bar}",
        "{{s/foo/bar/1s🦀bar🦀baz}}",
        "{s/foo/bar//bar/s/bar/baz}",
        "{s/foo/bar//bar/s}",
        "{s/foo/bar/1,2s}",
        "{{s@foo@bar@gis🦀bar🦀baz🦀}}",
        "s/foo/bar//bar/s/bar/baz/",
        "{s/foo/bar//bar/s/bar/baz/}",
        r"{{s@foo@bar@gi\#b;{a}r#,\#end#s🦀bar🦀baz🦀}}",
        r"{s@foo@bar@1g\#bar[;{}]*#s/bar/baz/}",
        "{s/foo/bar/1s/bar/baz/}",
        "{s/foo/bar/1,2s/bar/baz/}",
        "{s/foo/bar/$s/bar/baz/}",
        "{s/foo/bar/s;p;p;}",
        "{{s/foo/bar/gis;p;p;}}",
        "{s/foo/bar//bar/d}",
        "{s/foo/bar//bar/}",
        "{s/foo/bar//xyz};s/foo/bar/",
        r"{{s/foo/bar/g\#b;{a}r#p}}",
        "{s/foo/bar/1,2d}",
        "{s/foo/bar/$p}",
        r"s/foo/bar/i\hello",
        r"{s/foo/bar/i\hello}",
        r"{{s/foo/bar/gi1i\{привет;мир}}}",
    ] {
        let error = parse_sed_expression(script).unwrap_err();
        assert!(
            error.to_string().contains("expected ';'"),
            "{script}: {error}"
        );
        common::sedx_isolated(home.path())
            .arg(script)
            .write_stdin("foo foo\n")
            .assert()
            .code(1)
            .stdout("")
            .stderr(predicate::str::contains("expected ';'"));

        for mode in ["--streaming", "--no-streaming"] {
            let path = common::write_file(home.path(), "input.txt", "foo foo\n");
            common::sedx_isolated(home.path())
                .args([mode, script])
                .arg(&path)
                .assert()
                .code(1)
                .stderr(predicate::str::contains("expected ';'"));
            assert_eq!(common::read_file(&path), "foo foo\n");
        }
    }

    for (script, output) in [
        ("{s/foo/bar/g  ;p}", "bar\nbar\n"),
        ("{s/foo/bar/;s/bar/baz/}", "baz\n"),
        ("{s/foo/bar/;/bar/s/bar/baz/}", "baz\n"),
        ("{s/foo/bar/;s;p;p;}", "bar\n"),
        ("{s/foo/bar/;1s;p;p;}", "bar\n"),
        ("{s/foo/bar/;d}", ""),
        ("{s/foo/bar/;/bar/d}", ""),
        ("{s/foo/bar/1p}", "bar\nbar\n"),
        ("{s/foo/bar/2; p; p; p}", "foo\nfoo\nfoo\nfoo\n"),
        (r"{s/foo/bar/;\#bar[;{}]*#s/bar/baz/}", "baz\n"),
        ("{s/foo/bar/2s;:a}", "foo\n"),
        ("{s/foo/bar/sg}", "bar\n"),
        ("{s/foo/bar/sg;:g}", "bar\n"),
        ("{s/FOO/bar/i}", "bar\n"),
        ("{s/FOO/bar/i;i\\hello\n}", "hello\nbar\n"),
    ] {
        common::sedx_isolated(home.path())
            .arg(script)
            .write_stdin("foo\n")
            .assert()
            .success()
            .stdout(output);
    }

    for (script, output) in [
        ("{s/foo/bar/;s/bar/baz/}", "baz\n"),
        ("{s/foo/bar/;sXbarXbazX}", "baz\n"),
        ("{s/foo/bar/;/bar/s/bar/baz/}", "baz\n"),
        ("{s/foo/bar/;s;p;p;}", "bar\n"),
        ("{s/foo/bar/;1s;p;p;}", "bar\n"),
        ("{s/foo/bar/2; p; p; p}", "foo\n"),
        ("{s/foo/bar/;d}", ""),
        ("{s/foo/bar/;/bar/d}", ""),
        ("{s/FOO/bar/i;i\\hello\n}", "hello\nbar\n"),
    ] {
        for mode in ["--streaming", "--no-streaming"] {
            let path = common::write_file(home.path(), "input.txt", "foo\n");
            common::sedx_isolated(home.path())
                .args([mode, script])
                .arg(&path)
                .assert()
                .success()
                .stderr(predicate::str::is_empty());
            assert_eq!(common::read_file(&path), output, "{mode}: {script}");
        }
    }
}

#[test]
fn joined_substitution_can_contain_command_boundaries_in_its_fields() {
    let home = TempDir::new().unwrap();
    for (fields, input) in [
        ("p;:xpBAZp", "foo;:x\n"),
        ("p;:xpBAZps", "foo;:x\n"),
        ("g}gBAZg", "foo}\n"),
        (r"i;:x\;iBAZi", "foo;:x;\n"),
        ("2;:x2BAZ2", "foo;:x\n"),
    ] {
        let script = format!("{{s/foo/bar/s{fields}}}");
        let error = parse_sed_expression(&script).unwrap_err();
        assert!(
            error.to_string().contains("expected ';'"),
            "{script}: {error}"
        );
        common::sedx_isolated(home.path())
            .args(["-e", &script])
            .write_stdin(input)
            .assert()
            .code(1)
            .stdout("")
            .stderr(predicate::str::contains("expected ';'"));

        let separated = format!("{{s/foo/bar/;s{fields}}}");
        common::sedx_isolated(home.path())
            .args(["-e", &separated])
            .write_stdin(input)
            .assert()
            .success()
            .stdout("barBAZ\n");

        for mode in ["--streaming", "--no-streaming"] {
            let path = common::write_file(home.path(), "input.txt", input);
            common::sedx_isolated(home.path())
                .args([mode, "-e", &script])
                .arg(&path)
                .assert()
                .code(1)
                .stderr(predicate::str::contains("expected ';'"));
            assert_eq!(common::read_file(&path), input, "{mode}: {script}");

            common::sedx_isolated(home.path())
                .args([mode, "-e", &separated])
                .arg(&path)
                .assert()
                .success();
            assert_eq!(common::read_file(&path), "barBAZ\n", "{mode}: {separated}");
        }
    }
}

#[test]
fn closing_brace_can_delimit_a_joined_substitution() {
    let home = TempDir::new().unwrap();
    for (script, separated, input, expected_stdout, expected_file) in [
        (
            "{{s/foo/bar/s};p};{{{p}}}",
            "{{s/foo/bar/;s};p};{{{p}}}",
            "foo;p\n",
            "bar;{{{p\n",
            "bar;{{{p\n",
        ),
        (
            "{{s/foo/bar/s};p};{{{p}}}# comment",
            "{{s/foo/bar/;s};p};{{{p}}}# comment",
            "foo;p\n",
            "bar;{{{p\n",
            "bar;{{{p\n",
        ),
        (
            "{s/foo/bar/s};:x}}s};p",
            "{s/foo/bar/;s};:x}}s};p",
            "foo;:x\n",
            "bar\nbar\n",
            "bar\n",
        ),
    ] {
        let error = parse_sed_expression(script).unwrap_err();
        assert!(error.to_string().contains("expected ';'"), "{error}");

        common::sedx_isolated(home.path())
            .args(["-e", script])
            .write_stdin(input)
            .assert()
            .code(1)
            .stdout("")
            .stderr(predicate::str::contains("expected ';'"));
        common::sedx_isolated(home.path())
            .args(["-e", separated])
            .write_stdin(input)
            .assert()
            .success()
            .stdout(expected_stdout);

        for mode in ["--streaming", "--no-streaming"] {
            let path = common::write_file(home.path(), "input.txt", input);
            common::sedx_isolated(home.path())
                .args([mode, "-e", script])
                .arg(&path)
                .assert()
                .code(1)
                .stderr(predicate::str::contains("expected ';'"));
            assert_eq!(common::read_file(&path), input, "{mode}");

            common::sedx_isolated(home.path())
                .args([mode, "-e", separated])
                .arg(&path)
                .assert()
                .success();
            assert_eq!(common::read_file(&path), expected_file, "{mode}: {script}");
        }
    }
}

#[test]
fn malformed_address_after_substitution_is_rejected_before_writing() {
    let home = TempDir::new().unwrap();
    let input = "foo foo\n";
    for (tail, diagnostic) in [
        ("/xyz", "pattern address is missing closing '/'"),
        ("gi2/xyz", "pattern address is missing closing '/'"),
        ("1,/xyz", "pattern address is missing closing '/'"),
        (r"g\🦀xyz", "pattern address is missing closing '🦀'"),
    ] {
        let command = format!("s/foo/bar/{tail}");
        let error = sedx::parser::substitution::parse_substitution(&command).unwrap_err();
        assert!(error.to_string().contains(diagnostic), "{command}: {error}");

        for script in [command.clone(), format!("{{{command}}}")] {
            let error = parse_sed_expression(&script).unwrap_err();
            assert!(error.to_string().contains(diagnostic), "{script}: {error}");
            common::sedx_isolated(home.path())
                .args(["-e", &script])
                .write_stdin(input)
                .assert()
                .code(1)
                .stdout("")
                .stderr(predicate::str::contains(diagnostic));

            for mode in ["--streaming", "--no-streaming"] {
                let path = common::write_file(home.path(), "input.txt", input);
                common::sedx_isolated(home.path())
                    .args([mode, "-e", &script])
                    .arg(&path)
                    .assert()
                    .code(1)
                    .stderr(predicate::str::contains(diagnostic));
                assert_eq!(common::read_file(&path), input, "{mode}: {script}");
            }
        }
    }
}

#[test]
fn legacy_substitution_suffix_stops_at_the_command_boundary() {
    let home = TempDir::new().unwrap();
    for (script, input, expected) in [
        ("s/foo/bar/sg;s/g/g/", "foo\n", "bar\n"),
        ("{s/foo/bar/sg;s/g/g/}", "foo\n", "bar\n"),
        ("{s/foo/bar/sg};s/g/g/", "foo\n", "bar\n"),
        ("{{s/foo/bar/sg;s/bar/egg/}}", "foo\n", "egg\n"),
        ("{s/foo/bar/2s}", "foo foo\n", "foo bar\n"),
        ("{{{s/foo/bar/2s}}}", "foo foo\n", "foo bar\n"),
        (
            "{{{s/foo/bar/2s}}};{s/bar/baz/};{s/baz/qux/};{s/qux/end/}",
            "foo foo\n",
            "foo end\n",
        ),
        ("{{{{s/foo/bar/2s}}}};s/bar/baz/", "foo foo\n", "foo baz\n"),
        ("{{{s/foo/bar/2s;}}}", "foo foo\n", "foo bar\n"),
        ("{{{s/foo/bar/2s} ;s/bar/baz/} }", "foo foo\n", "foo baz\n"),
        (
            "{s/foo/bar/2s};{s}bar}baz}};{s/baz/qux/}",
            "foo foo\n",
            "foo qux\n",
        ),
    ] {
        common::sedx_isolated(home.path())
            .args(["-e", script])
            .write_stdin(input)
            .assert()
            .success()
            .stdout(expected)
            .stderr(predicate::str::is_empty());

        for mode in ["--streaming", "--no-streaming"] {
            let path = common::write_file(home.path(), "input.txt", input);
            common::sedx_isolated(home.path())
                .args([mode, "-e", script])
                .arg(&path)
                .assert()
                .success()
                .stderr(predicate::str::is_empty());
            assert_eq!(common::read_file(&path), expected, "{mode}: {script}");
        }
    }
}

#[test]
fn whitespace_address_delimiters_survive_command_dispatch() {
    use sedx::parser::{address, commands, io};

    for delimiter in [' ', '\t', '\u{2003}'] {
        let address_text = format!("\\{delimiter}foo{delimiter}");
        let pattern = Address::Pattern("foo".into());
        assert_eq!(address::parse_address(&address_text).unwrap(), pattern);
        assert_eq!(
            address::parse_optional_range(&format!("1,{address_text}")).unwrap(),
            Some((
                Address::LineNumber(1),
                Address::RangeEndPattern("foo".into())
            ))
        );
        assert_eq!(
            commands::parse_quit(&format!("{address_text}q")).unwrap(),
            Command::Quit {
                address: Some(pattern.clone()),
                status: 0,
            }
        );
        assert_eq!(
            io::parse_read_file(&format!("{address_text}r extra.txt")).unwrap(),
            Command::ReadFile {
                filename: "extra.txt".into(),
                range: Some(pattern),
            }
        );
    }

    let home = TempDir::new().unwrap();
    common::sedx_isolated(home.path())
        .args(["-n", r"\ foo p"])
        .write_stdin("foo\nx\n")
        .assert()
        .success()
        .stdout("foo\n");

    for mode in ["--streaming", "--no-streaming"] {
        let path = common::write_file(home.path(), "input.txt", "foo\nother\n");
        common::sedx_isolated(home.path())
            .args([mode, r"\ foo s/foo/bar/"])
            .arg(&path)
            .assert()
            .success()
            .stderr(predicate::str::is_empty());
        assert_eq!(common::read_file(&path), "bar\nother\n");
    }
}

#[test]
fn flow_parsers_keep_pattern_addresses_and_labels() {
    for (script, expected) in [
        (
            r"\#bar#b skip",
            Command::Branch {
                range: Some((
                    Address::Pattern("bar".into()),
                    Address::Pattern("bar".into()),
                )),
                label: Some("skip".into()),
            },
        ),
        (
            "/test/t done",
            Command::Test {
                range: Some((
                    Address::Pattern("test".into()),
                    Address::Pattern("test".into()),
                )),
                label: Some("done".into()),
            },
        ),
        (
            "/TEST/T done",
            Command::TestFalse {
                range: Some((
                    Address::Pattern("TEST".into()),
                    Address::Pattern("TEST".into()),
                )),
                label: Some("done".into()),
            },
        ),
    ] {
        assert_eq!(parse_sed_expression(script).unwrap(), [expected]);
    }
}

#[test]
fn public_parser_entry_points_share_delimiter_rules() {
    use sedx::parser::{flow, group, io, substitution};

    let branch = r"\#ar;b#b done";
    let test = r"\,t,t done";
    let test_false = "/TEST/T done";
    for (script, parsed) in [
        (branch, flow::parse_branch(branch)),
        (test, flow::parse_test(test)),
        (test_false, flow::parse_test_false(test_false)),
        ("{p;{p}}", group::parse_group("{p;{p}}")),
        ("/a/s§a§b§", substitution::parse_substitution("/a/s§a§b§")),
    ] {
        assert_eq!(parse_sed_expression(script).unwrap(), [parsed.unwrap()]);
    }
    assert!(io::is_inside_pattern_address(branch, 4));
    assert!(!io::is_inside_pattern_address(branch, 7));
}

#[test]
fn public_quit_parsers_validate_and_carry_the_status() {
    use sedx::parser::commands;

    assert!(matches!(
        commands::parse_quit("2q 005"),
        Ok(Command::Quit {
            address: Some(Address::LineNumber(2)),
            status: 5
        })
    ));
    assert!(matches!(
        commands::parse_quit_without_print("Q257 # comment"),
        Ok(Command::QuitWithoutPrint {
            address: None,
            status: 1
        })
    ));
    for script in ["q-5", "q5 7", "1,2q5", "Q5", "q5;p"] {
        assert!(commands::parse_quit(script).is_err(), "{script}");
    }
    for script in ["Q+5", "Q5x", "1,2Q5", "q5", "Q5;p"] {
        assert!(
            commands::parse_quit_without_print(script).is_err(),
            "{script}"
        );
    }
}

#[test]
fn read_filename_parser_entry_points_preserve_trailing_bytes() {
    use sedx::parser::io::{parse_read_file, parse_read_line};

    let name = "side;p \t\r\\";
    let script = format!("  r \t{name}\np");
    assert_eq!(
        parse_read_file(&script).unwrap(),
        Command::ReadFile {
            filename: name.into(),
            range: None
        },
    );
    let script = format!("  R \t{name}\np");
    assert_eq!(
        parse_read_line(&script).unwrap(),
        Command::ReadLine {
            filename: name.into(),
            range: None
        },
    );
}

#[test]
fn read_filenames_require_an_operand_and_a_separate_group_closer() {
    for command in ['r', 'R'] {
        for (script, message) in [
            (format!("{command}"), "requires a filename"),
            (format!("{command} \t\np"), "requires a filename"),
            (
                format!("{{{command} {{source;two}}.txt}};:done"),
                "missing closing",
            ),
        ] {
            assert!(
                parse_sed_expression(&script)
                    .unwrap_err()
                    .to_string()
                    .contains(message)
            );
            let home = TempDir::new().unwrap();
            for dialect in [None, Some("-B"), Some("-E")] {
                common::sedx_isolated(home.path())
                    .env("LC_ALL", "C")
                    .args(dialect)
                    .args(["-e", &script])
                    .write_stdin("a\n")
                    .assert()
                    .code(1)
                    .stdout("")
                    .stderr(predicate::str::contains(message));
            }
        }
    }
}
