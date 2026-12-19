use std::{fs, str};

use sedx::{Command, FileProcessor, Parser, RegexFlavor, StreamProcessor};

fn dialect(byte: u8) -> Option<RegexFlavor> {
    match byte {
        b'B' => Some(RegexFlavor::BRE),
        b'E' => Some(RegexFlavor::ERE),
        b'P' => Some(RegexFlavor::PCRE),
        _ => None,
    }
}

/// Exercise the string parser. Invalid encodings and parse errors are expected.
pub fn check_parser(data: &[u8]) {
    if let Some((&header, script)) = data.split_first()
        && script.len() <= 512
        && let (Some(flavor), Ok(script)) = (dialect(header), str::from_utf8(script))
    {
        let _ = Parser::new(flavor).parse(script);
    }
}

pub struct ExecutionCase<'a> {
    pub flavor: RegexFlavor,
    pub script: &'a str,
    pub input: &'a [u8],
    pub commands: Vec<Command>,
}

impl<'a> ExecutionCase<'a> {
    pub fn decode(data: &'a [u8]) -> Option<Self> {
        let (&header, payload) = data.split_first()?;
        let flavor = dialect(header)?;
        let separator = payload.iter().position(|&byte| byte == 0)?;
        let (script, input) = (&payload[..separator], &payload[separator + 1..]);
        if script.len() > 128 || input.len() > 512 {
            return None;
        }
        let script = str::from_utf8(script).ok()?;
        let commands = Parser::new(flavor).parse(script).ok()?;
        if commands.is_empty() || !execution_allowed(&commands) {
            return None;
        }
        Some(Self {
            flavor,
            script,
            input,
            commands,
        })
    }
}

/// Check a bounded script against fresh processors. Return successful stdin output
/// so the local harness tests can verify that the seed reached execution.
pub fn check_execution(data: &[u8]) -> Option<Vec<u8>> {
    let ExecutionCase {
        flavor,
        script,
        input,
        commands,
    } = ExecutionCase::decode(data)?;

    let run = || {
        FileProcessor::with_regex_flavor(commands.clone(), flavor)
            .apply_stdin_bytes(input)
            .map_err(|error| error.to_string())
    };
    let output = run();
    assert_eq!(output, run(), "fresh executions disagree");

    if let Some(expected) = literal_substitution(script, input) {
        assert_eq!(
            output.as_ref().expect("literal stdin substitution"),
            &expected
        );
        check_files(commands, flavor, input, &expected);
    }
    output.ok()
}

fn execution_allowed(commands: &[Command]) -> bool {
    fn visit(
        commands: &[Command],
        count: &mut usize,
        substitutions: &mut usize,
        hold: &mut bool,
    ) -> bool {
        commands.iter().all(|command| {
            *count += 1;
            if *count > 8 {
                return false;
            }
            match command {
                Command::Group { commands, .. } => visit(commands, count, substitutions, hold),
                Command::Substitution { flags, .. } if flags.write_filename.is_none() => {
                    *substitutions += 1;
                    true
                }
                Command::Hold { .. } | Command::Get { .. } | Command::Exchange { .. } => {
                    *hold = true;
                    true
                }
                Command::Delete { .. }
                | Command::ClearPatternSpace { .. }
                | Command::Transliterate { .. }
                | Command::Print { .. }
                | Command::PrintFirstLine { .. }
                | Command::PrintLineNumber { .. }
                | Command::List { .. }
                | Command::Insert { .. }
                | Command::Append { .. }
                | Command::EmptyInsertion { .. }
                | Command::Change { .. }
                | Command::Quit { .. }
                | Command::QuitWithoutPrint { .. }
                | Command::Next { .. }
                | Command::NextAppend { .. }
                | Command::DeleteFirstLine { .. }
                | Command::Label { .. } => true,
                // Paths, jumps and unbounded buffer growth stay outside this allowlist.
                _ => false,
            }
        })
    }

    let mut count = 0;
    let mut substitutions = 0;
    let mut hold = false;
    // A replacement may grow a record. Feeding it back through hold space
    // across cycles could grow it repeatedly.
    visit(commands, &mut count, &mut substitutions, &mut hold) && !(hold && substitutions > 0)
}

fn literal_substitution(script: &str, input: &[u8]) -> Option<Vec<u8>> {
    let mut fields = script.strip_prefix("s/")?.split('/');
    let pattern = fields.next()?;
    let replacement = fields.next()?;
    if pattern.is_empty()
        || !pattern.bytes().all(|byte| byte.is_ascii_alphabetic())
        || !replacement
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'_')
        || fields.next() != Some("g")
        || fields.next().is_some()
    {
        return None;
    }
    Some(
        str::from_utf8(input)
            .ok()?
            .replace(pattern, replacement)
            .into_bytes(),
    )
}

fn check_files(commands: Vec<Command>, flavor: RegexFlavor, input: &[u8], expected: &[u8]) {
    let dir = tempfile::tempdir().expect("scratch directory");
    let memory = dir.path().join("memory");
    let stream = dir.path().join("stream");
    fs::write(&memory, input).expect("scratch in-memory input");
    fs::write(&stream, input).expect("scratch streaming input");
    FileProcessor::with_regex_flavor(commands.clone(), flavor)
        .apply_to_file(&memory)
        .expect("literal in-memory file substitution");
    StreamProcessor::with_regex_flavor(commands, flavor)
        .process_streaming_forced(&stream)
        .expect("literal streaming file substitution");
    assert_eq!(fs::read(memory).expect("in-memory file output"), expected);
    assert_eq!(fs::read(stream).expect("streaming file output"), expected);
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    fn seeds(target: &str) -> Vec<PathBuf> {
        let directory = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("seeds")
            .join(target);
        let mut paths: Vec<_> = fs::read_dir(directory)
            .unwrap()
            .map(|entry| entry.unwrap().path())
            .filter(|path| path.is_file())
            .collect();
        paths.sort();
        paths
    }

    #[test]
    fn committed_parser_seeds_do_not_panic() {
        for path in seeds("parser") {
            check_parser(&fs::read(path).unwrap());
        }
    }

    #[test]
    fn committed_execution_seeds_reach_the_harness() {
        let mut decoded = 0;
        for path in seeds("execution") {
            let data = fs::read(path).unwrap();
            if ExecutionCase::decode(&data).is_some() {
                decoded += 1;
                let _ = check_execution(&data);
            }
        }
        assert!(decoded >= 40, "only {decoded} execution seeds decoded");
    }

    #[test]
    fn execution_checks_real_output_in_all_dialects() {
        for header in *b"BEP" {
            let mut case = vec![header];
            case.extend_from_slice(b"s/a/z/g\0a\nz");
            assert_eq!(check_execution(&case).as_deref(), Some(&b"z\nz"[..]));
        }
        assert_eq!(
            check_execution(b"B2,3d\0a\nb\nc\nd\n"),
            Some(b"a\nd\n".to_vec())
        );
        assert_eq!(check_execution(b"B1h;2g\0a\nb\n"), Some(b"a\na\n".to_vec()));
        assert_eq!(check_execution(b"B1D\0a\n"), Some(Vec::new()));
    }

    #[test]
    fn execution_accepts_bounded_command_families() {
        for script in [
            "s/a/b/g;s/b/c/g",
            "s/a/z/p",
            "y/ab/AB/",
            "1p;2P;=",
            "l",
            "1i\\inserted",
            "2a\\appended",
            "1,2c\\changed",
            "2q",
            "2Q",
            "n;p",
            "N;P",
            "N;D",
            "{1h;2g}",
            ":done",
        ] {
            let data = format!("B{script}\0a\nb\nc\n");
            assert!(
                ExecutionCase::decode(data.as_bytes()).is_some(),
                "rejected bounded script {script:?}"
            );
        }
    }

    #[test]
    fn execution_rejects_nested_side_effects_and_unbounded_cycles() {
        const CHILD_DIR: &str = "SEDX_FUZZ_WRITE_TEST_DIR";
        if let Some(dir) = std::env::var_os(CHILD_DIR) {
            assert_eq!(
                std::env::current_dir().unwrap().canonicalize().unwrap(),
                PathBuf::from(dir)
            );
            check_rejected_execution_cases();
            return;
        }

        // Relative destinations fit the script limit even under a long TMPDIR.
        // Set the directory on the child so parallel tests keep their own cwd.
        let dir = tempfile::tempdir().unwrap();
        let output = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "tests::execution_rejects_nested_side_effects_and_unbounded_cycles",
            ])
            .current_dir(dir.path())
            .env(CHILD_DIR, dir.path().canonicalize().unwrap())
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "isolated test failed ({}):\n{}\n{}",
            output.status,
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
    }

    fn check_rejected_execution_cases() {
        let existing = std::path::Path::new("existing");
        let missing = std::path::Path::new("missing");
        fs::write(existing, b"sentinel").unwrap();
        for (command, path) in [
            ("r", existing),
            ("R", existing),
            ("w", existing),
            ("W", missing),
        ] {
            let script = format!("1{{{{{command} {}\n}}}}", path.display());
            let commands = Parser::new(RegexFlavor::BRE).parse(&script).unwrap();
            assert!(!execution_allowed(&commands));
            assert!(check_execution(format!("B{script}\0data\n").as_bytes()).is_none());
        }
        for script in [":loop;b loop", "H;G", "p;p;p;p;p;p;p;p;p"] {
            let commands = Parser::new(RegexFlavor::BRE).parse(script).unwrap();
            assert!(!execution_allowed(&commands));
        }
        for script in ["e true", "s/a/b/e"] {
            assert!(check_execution(format!("B{script}\0a\n").as_bytes()).is_none());
        }
        for path in [existing, missing] {
            let substitution = format!("s/a/b/w {}", path.display());
            for script in [format!("1{{{{{substitution}\n}}}}"), substitution] {
                assert!(
                    script.len() <= 128,
                    "script exceeds harness limit: {script:?}"
                );
                let commands = Parser::new(RegexFlavor::BRE).parse(&script).unwrap();
                assert!(!execution_allowed(&commands), "allowed {script:?}");
                assert!(check_execution(format!("B{script}\0a\n").as_bytes()).is_none());
                assert_eq!(fs::read(existing).unwrap(), b"sentinel");
                assert!(!missing.try_exists().unwrap());
                assert_eq!(fs::read_dir(".").unwrap().count(), 1);
            }
        }
    }
}
