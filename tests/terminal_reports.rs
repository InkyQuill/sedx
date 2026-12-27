mod common;

use common::sedx_isolated;
use serde_json::Value;
use std::fs;
use tempfile::TempDir;

const TEXT: &str = "я 日 🙂 e\u{301} \\x1b \x1b[2J\x1b[2K\x1b[31m\x1b]0;title\x07\r\t\0\x7f\u{9b}";
const VISIBLE: &str = r"я 日 🙂 é \x1b \x1b[2J\x1b[2K\x1b[31m\x1b]0;title\x07\r\t\x00\x7f\x9b";

fn report(bytes: &[u8]) -> &str {
    let text = std::str::from_utf8(bytes).unwrap();
    assert!(
        text.chars().all(|ch| ch == '\n' || !ch.is_control()),
        "{text:?}"
    );
    text
}

#[test]
fn preview_and_confirmation_escape_reports_and_keep_file_bytes() {
    for mode in ["--streaming", "--no-streaming"] {
        let home = TempDir::new().unwrap();
        let dir = home.path();
        let path = dir.join("input");
        let second = dir.join("second");
        let input = format!("{TEXT} old\n");
        let edited = format!("{TEXT} new\n");
        let script = "s/old/new/";
        fs::write(&path, &input).unwrap();
        fs::write(&second, &input).unwrap();
        for answer in ["n\n", "", "y\n"] {
            let result = sedx_isolated(dir)
                .args([
                    "-E",
                    mode,
                    "--force",
                    "--no-backup",
                    "--interactive",
                    script,
                ])
                .args([&path, &second])
                .write_stdin(answer)
                .assert()
                .success();
            let stdout = report(&result.get_output().stdout);
            let line = format!("L1: ~ {VISIBLE} new\n");
            let (before, after) = stdout
                .split_once("Apply changes to 2 file(s)? [y/N] ")
                .unwrap();
            assert_eq!(before.matches(&line).count(), 2);
            let expected = if answer == "y\n" {
                assert!(after.is_empty());
                &edited
            } else {
                assert_eq!(after, "Operation cancelled.\n");
                &input
            };
            for file in [&path, &second] {
                assert_eq!(fs::read(file).unwrap(), expected.as_bytes());
            }
        }

        fs::write(&path, &input).unwrap();
        let result = sedx_isolated(dir)
            .args(["-E", mode, "--json", "--dry-run", "s/old/new/p"])
            .arg(&path)
            .assert()
            .success();
        let json: Value = serde_json::from_slice(&result.get_output().stdout).unwrap();
        let file = &json["files"][0];
        assert_eq!(file["is_streaming"], mode == "--streaming");
        assert_eq!(file["changes"][0]["content"], edited.trim_end());
        assert_eq!(file["printed_lines"][0], edited.trim_end());
        assert_eq!(fs::read(&path).unwrap(), input.as_bytes());

        let result = sedx_isolated(dir)
            .args(["-E", mode, "--interactive", "--json", script])
            .arg(&path)
            .write_stdin("n\n")
            .assert()
            .success();
        let json: Value = serde_json::from_slice(&result.get_output().stdout).unwrap();
        assert_eq!(json["expression"], script);
        assert_eq!(
            json["files"][0]["changes"][0]["old_content"],
            input.trim_end()
        );
        assert_eq!(
            report(&result.get_output().stderr),
            "\nApply changes to 1 file(s)? [y/N] Operation cancelled.\n"
        );

        let result = sedx_isolated(dir)
            .args(["-E", mode, "--dry-run", "s/old/new/p"])
            .arg(&path)
            .assert()
            .success();
        assert!(report(&result.get_output().stdout).contains(&format!("{VISIBLE} new\n")));

        let result = sedx_isolated(dir)
            .args(["-E", mode, "p"])
            .arg(&path)
            .assert()
            .success();
        assert!(
            result
                .get_output()
                .stdout
                .windows(input.len())
                .any(|bytes| bytes == input.as_bytes())
        );

        let result = sedx_isolated(dir)
            .args(["-E", mode, "--dry-run", "Q"])
            .arg(&path)
            .assert()
            .success();
        assert!(report(&result.get_output().stdout).contains(&format!("L1: - {VISIBLE} old\n")));
    }
}

#[test]
fn filter_history_and_restore_preserve_data() {
    let home = TempDir::new().unwrap();
    let dir = home.path();
    let input = format!("{TEXT} old\n");
    let edited = format!("{TEXT} new\n");
    sedx_isolated(dir)
        .args(["-B", "s/old/new/"])
        .write_stdin(input.as_bytes())
        .assert()
        .success()
        .stdout(edited.as_bytes().to_vec());

    let path = dir.join("input");
    fs::write(&path, &input).unwrap();
    let script = "s/old/new/; # history\x1b[2J\r\n";
    sedx_isolated(dir)
        .args(["-B", script])
        .arg(&path)
        .assert()
        .success();
    assert_eq!(fs::read(&path).unwrap(), edited.as_bytes());

    let result = sedx_isolated(dir).arg("history").assert().success();
    let history = report(&result.get_output().stdout);
    assert!(history.contains(r"  Command: s/old/new/; # history\x1b[2J\r\n"));
    sedx_isolated(dir).arg("rollback").assert().success();
    assert_eq!(fs::read(&path).unwrap(), input.as_bytes());
}

#[test]
fn parser_regex_and_argument_errors_keep_readable_context() {
    let home = TempDir::new().unwrap();
    let dir = home.path();
    for (script, message) in [
        ("\x1b[2J", "Near:"),
        ("s/(\x1b[2J/x/", "Pattern:"),
        ("s/a/b/\x1b", "unknown substitution flag"),
    ] {
        let result = sedx_isolated(dir).arg(script).assert().failure().code(1);
        let stderr = report(&result.get_output().stderr);
        assert!(stderr.contains(message), "{stderr}");
        assert!(stderr.contains(r"\x1b"), "{stderr}");
    }
    let result = sedx_isolated(dir)
        .arg("--invalid\x1b[2J")
        .assert()
        .failure()
        .code(2);
    assert!(report(&result.get_output().stderr).contains(r"\x1b"));
}

#[test]
fn restore_commands_escape_controls_in_invalid_backup_ids() {
    let home = TempDir::new().unwrap();
    for command in [&["rollback"][..], &["backup", "restore"][..]] {
        sedx_isolated(home.path())
            .env("LC_ALL", "C")
            .args(command)
            .arg("bad\nname\r\x1b[2J")
            .assert()
            .code(1)
            .stdout("")
            .stderr("Error: Invalid backup ID: bad\\nname\\r\\x1b[2J\n");
    }
}

#[cfg(unix)]
#[test]
fn filenames_are_escaped_in_reports_but_preserved_in_json() {
    let home = TempDir::new().unwrap();
    let dir = home.path();
    let path = dir.join("日\n\x1b[2J\r");
    fs::write(&path, b"old\n").unwrap();
    let preview = || {
        let mut command = sedx_isolated(dir);
        command.args(["-B", "--dry-run", "s/old/new/"]).arg(&path);
        command
    };
    let result = preview().assert().success();
    assert!(report(&result.get_output().stdout).contains(r"日\n\x1b[2J\r"));
    let result = preview().arg("--json").assert().success();
    let json: Value = serde_json::from_slice(&result.get_output().stdout).unwrap();
    assert_eq!(
        json["files"][0]["path"],
        path.canonicalize().unwrap().to_str().unwrap()
    );

    for mode in ["--streaming", "--no-streaming"] {
        let print_filename = || {
            let mut command = sedx_isolated(dir);
            command.args(["-B", mode, "F"]).arg(&path);
            command
        };
        let result = print_filename().arg("--dry-run").assert().success();
        let stdout = report(&result.get_output().stdout);
        assert_eq!(stdout.matches(r"日\n\x1b[2J\r").count(), 2);

        let result = print_filename().assert().success();
        // GNU sed F prints the operand as supplied, even through /var on macOS.
        let raw = path.as_os_str().as_encoded_bytes();
        assert!(
            result
                .get_output()
                .stdout
                .windows(raw.len())
                .any(|bytes| bytes == raw)
        );
    }

    fs::remove_file(&path).unwrap();
    let result = preview().assert().failure().code(2);
    assert!(report(&result.get_output().stderr).contains(r"日\n\x1b[2J\r"));

    let result = sedx_isolated(dir)
        .arg("-f")
        .arg(&path)
        .assert()
        .failure()
        .code(1);
    assert!(report(&result.get_output().stderr).contains(r"日\n\x1b[2J\r"));
}

#[test]
fn declined_batch_keeps_prepared_side_output_and_input_intact() {
    let home = TempDir::new().unwrap();
    let dir = home.path();
    let input = dir.join("input");
    let side = dir.join("side");
    let original = format!("{TEXT} old\n");
    fs::write(&side, b"sentinel\n").unwrap();
    fs::write(&input, &original).unwrap();
    let result = sedx_isolated(dir)
        .current_dir(dir)
        .args(["-E", "--jobs", "1", "--interactive", "s/old/new/w side"])
        .arg(&input)
        .write_stdin("n\n")
        .assert()
        .success();
    assert!(report(&result.get_output().stdout).contains("Operation cancelled."));
    assert_eq!(fs::read(&side).unwrap(), b"sentinel\n");
    assert_eq!(fs::read(&input).unwrap(), original.as_bytes());
}

#[test]
fn diff_escapes_context_added_and_deleted_rows() {
    let home = TempDir::new().unwrap();
    let dir = home.path();
    let path = dir.join("input");
    let input = "context\x1b[2J\nremove\x1b[2K\nlast\n";
    fs::write(&path, input).unwrap();
    let result = sedx_isolated(dir)
        .args(["--no-streaming", "--dry-run", "2d\n3a\\\nadded\x1b[31m"])
        .arg(&path)
        .assert()
        .success();
    let stdout = report(&result.get_output().stdout);
    for row in [r"= context\x1b[2J", r"- remove\x1b[2K", r"+ added\x1b[31m"] {
        assert!(stdout.contains(row), "{stdout}");
    }
    assert_eq!(fs::read(&path).unwrap(), input.as_bytes());
}

#[test]
fn preview_keeps_generated_listing_line_breaks() {
    let home = TempDir::new().unwrap();
    let dir = home.path();
    let path = dir.join("input");
    fs::write(&path, b"abcdefgh\n").unwrap();
    for mode in ["--streaming", "--no-streaming"] {
        let result = sedx_isolated(dir)
            .args(["-B", mode, "--dry-run", "--line-length", "5", "l"])
            .arg(&path)
            .assert()
            .success();
        assert!(report(&result.get_output().stdout).ends_with("abcd\\\nefgh$\n"));
    }
}

#[test]
fn regex_suggestions_escape_pattern_controls_without_breaking_diagnostic_layout() {
    let home = TempDir::new().unwrap();
    for (flags, opener, closer) in [
        (&["-E"][..], '(', ')'),
        (&[][..], '(', ')'),
        (&[][..], '[', ']'),
    ] {
        let pattern = format!("abc\r\t\\\n{opener}");
        let result = sedx_isolated(home.path())
            .args(flags)
            .arg(format!("s/{pattern}/X/"))
            .write_stdin("abc\n")
            .assert()
            .failure()
            .code(1);
        let stderr = report(&result.get_output().stderr);
        let pattern = format!(r"abc\r\t\\n{opener}");
        assert!(
            stderr.contains(&format!("  Pattern: \"{pattern}\"\n")),
            "{stderr:?}"
        );
        assert!(
            stderr.lines().any(|line| line.starts_with("  Suggestion: ")
                && line.ends_with(&format!("Pattern: \"{pattern}{closer}\""))),
            "{stderr:?}"
        );
    }
}

// Integration tests call the public library in the test runner's terminal.
// Keep each logical line intact, including any embedded listing wraps.
fn expected_print_report(path: &str, lines: &[&str]) -> String {
    use colored::Colorize;
    use std::io::IsTerminal;

    let color = std::io::stdout().is_terminal() && std::env::var("NO_COLOR").is_err();
    let mut expected = if color {
        path.bold().cyan().to_string()
    } else {
        path.to_owned()
    };
    expected.push('\n');
    for line in lines {
        if color {
            expected.push_str(&line.white().to_string());
        } else {
            expected.push_str(line);
        }
        expected.push('\n');
    }
    expected
}

#[cfg(unix)]
#[test]
fn public_file_formatter_preserves_listing_wraps_and_escapes_user_line_breaks() {
    use sedx::diff_formatter::DiffFormatter;
    use sedx::{FileProcessor, Parser, RegexFlavor, StreamProcessor};

    let home = TempDir::new().unwrap();
    let path = home.path().join("input\nname");
    fs::write(&path, "abcd\\\nefgh$\n").unwrap();
    // N joins the two records. The explicit print resembles a wrapped listing,
    // but its LF came from the data. The l command escapes that LF and wraps.
    let script = "N;p;l 5;F";
    for streaming in [false, true] {
        let commands = Parser::new(RegexFlavor::BRE).parse(script).unwrap();
        let file_report = if streaming {
            StreamProcessor::with_regex_flavor(commands, RegexFlavor::BRE)
                .with_dry_run(true)
                .process_streaming_report(&path)
                .unwrap()
        } else {
            let mut processor = FileProcessor::with_regex_flavor(commands, RegexFlavor::BRE);
            processor.set_dry_run(true);
            processor.process_file_report(&path).unwrap()
        };
        let listed = "abcd\\\n\\\\\\n\\\nefgh\\\n$$";
        assert_eq!(
            file_report.diff().printed_lines,
            ["abcd\\\nefgh$", listed, path.to_str().unwrap()]
        );
        let path = path.to_str().unwrap().replace('\n', r"\n");
        let text = DiffFormatter::format_file_report(&file_report, 0);
        assert_eq!(
            text,
            expected_print_report(&path, &[r"abcd\\nefgh$", listed, &path])
        );
        let legacy = DiffFormatter::format_diff_with_context(file_report.diff(), 0, script);
        let escaped_listing = listed.replace('\n', r"\n");
        assert_eq!(
            legacy,
            expected_print_report(&path, &[r"abcd\\nefgh$", &escaped_listing, &path])
        );
    }
}

#[test]
fn existing_file_diff_literal_still_formats() {
    use sedx::{FileDiff, diff_formatter::DiffFormatter};

    let diff = FileDiff {
        file_path: "input".into(),
        changes: vec![],
        all_lines: vec![],
        printed_lines: vec!["example\nnext".into()],
        quit_status: None,
        is_streaming: false,
    };
    assert_eq!(
        DiffFormatter::format_diff_with_context(&diff, 0, ""),
        expected_print_report("input", &[r"example\nnext"])
    );
}

#[cfg(unix)]
#[test]
fn rollback_hint_restores_the_original_bytes_with_control_characters_in_backup_path() {
    use std::process::Command;

    let home = TempDir::new().unwrap();
    let dir = home.path();
    for dialect in ["-B", "-E"] {
        let input = dir.join("f");
        for name in [
            "store with ' and \\",
            "store\x1b[2Jend",
            "store\rend",
            "store\t'\\$é\u{9b}7",
            "store\n",
        ] {
            let store = dir.join(name);
            fs::create_dir(&store).unwrap();
            fs::write(&input, b"a\n").unwrap();
            // The staged write targets the lock created while backing up the input.
            let result = sedx_isolated(dir)
                .current_dir(&store)
                .args([dialect, "--jobs", "1", "--backup-dir"])
                .arg(&store)
                .arg("s/a/b/w .lock")
                .arg(&input)
                .assert()
                .failure()
                .code(1);
            let stderr = report(&result.get_output().stderr);
            let hint = stderr.split_once("Rollback with: ").unwrap().1;
            let command = hint.lines().next().unwrap();
            let args = command.strip_prefix("sedx ").unwrap();
            assert_eq!(fs::read(&input).unwrap(), b"b\n");

            // Execute the printed arguments with the real test binary and isolated store.
            let restored = Command::new("bash")
                .current_dir(dir)
                .env("SEDX_HOME", dir)
                .arg("-c")
                .arg(format!("exec \"$1\" {args}"))
                .arg("bash")
                .arg(env!("CARGO_BIN_EXE_sedx"))
                .output()
                .unwrap();
            assert!(
                restored.status.success(),
                "{command}\n{:?}",
                String::from_utf8_lossy(&restored.stderr)
            );
            assert_eq!(fs::read(&input).unwrap(), b"a\n");
            fs::remove_dir_all(&store).unwrap();
        }
    }
}
