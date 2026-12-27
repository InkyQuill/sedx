mod common;
#[path = "common/differential.rs"]
mod differential;

use std::collections::{BTreeMap, BTreeSet};
use std::fs::{self, File, FileTimes, OpenOptions};
use std::path::Path;
use std::process::Output;
use std::time::{Duration, UNIX_EPOCH};

use assert_cmd::Command;
use differential::{Bytes, run};
use serde::Deserialize;
use serde_json::{Value, json};
use tempfile::tempdir;

const CORPUS: &str = include_str!("fixtures/gnu_sed/cases.json");
const MODES: [Mode; 3] = [Mode::Stdin, Mode::Streaming, Mode::Memory];
const INSERT_PRINT_NUMBER: &str = "insert-print-number";

#[derive(Clone, Copy, Debug)]
enum Mode {
    Stdin,
    Streaming,
    Memory,
}

impl Mode {
    fn flag(self) -> Option<&'static str> {
        match self {
            Self::Stdin => None,
            Self::Streaming => Some("--streaming"),
            Self::Memory => Some("--no-streaming"),
        }
    }
}

fn assert_startup_stdout(output: &Output, mode: Mode, expression: &str) {
    if mode.flag().is_some() {
        let report: Value = serde_json::from_slice(&output.stdout).unwrap_or_else(|error| {
            panic!("Expected startup JSON for {expression:?}: {error}: {output:?}")
        });
        assert_eq!(report, json!({"expression": expression, "files": []}));
    } else {
        assert!(output.stdout.is_empty(), "{output:?}");
    }
}

#[derive(Clone, Copy, Debug, Deserialize)]
enum Dialect {
    #[serde(rename = "BRE")]
    Bre,
    #[serde(rename = "ERE")]
    Ere,
}

impl Dialect {
    fn gnu_flag(self) -> Option<&'static str> {
        match self {
            Self::Bre => None,
            Self::Ere => Some("-E"),
        }
    }

    fn sedx_flag(self) -> &'static str {
        self.gnu_flag().unwrap_or("-B")
    }
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
struct Observation {
    status: i32,
    stdout: Bytes,
    stderr: Bytes,
    file: Option<Bytes>,
    printed: Option<Vec<String>>,
}

impl Observation {
    fn from_output(output: Output) -> Result<Self, String> {
        Ok(Self {
            status: output
                .status
                .code()
                .ok_or_else(|| format!("timed out or terminated by signal ({})", output.status))?,
            stdout: Bytes(output.stdout),
            stderr: Bytes(output.stderr),
            file: None,
            printed: None,
        })
    }

    fn differences(&self, actual: &Self) -> Vec<String> {
        let mut differences = Vec::new();
        if self.status != actual.status {
            differences.push(format!(
                "status: expected {}, got {}",
                self.status, actual.status
            ));
        }
        for (channel, expected, actual) in [
            ("stdout", Some(&self.stdout), Some(&actual.stdout)),
            ("stderr", Some(&self.stderr), Some(&actual.stderr)),
            ("file", self.file.as_ref(), actual.file.as_ref()),
        ] {
            match (expected, actual) {
                (Some(expected), Some(actual)) => {
                    if let Some(diff) = expected.difference(actual) {
                        differences.push(format!("{channel}: {diff}"));
                    }
                }
                (None, None) => {}
                _ => differences.push(format!("{channel}: expected {expected:?}, got {actual:?}")),
            }
        }
        if self.printed != actual.printed {
            differences.push(format!(
                "printed_lines: expected {:?}, got {:?}",
                self.printed, actual.printed
            ));
        }
        differences
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Known {
    task: String,
    #[serde(flatten)]
    observation: Observation,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Case {
    id: String,
    source: String,
    locale: String,
    dialect: Dialect,
    input: Bytes,
    gnu_script: String,
    sedx_script: Option<String>,
    #[serde(default)]
    quiet: bool,
    line_length: Option<String>,
    #[serde(default)]
    streaming_fallback: bool,
    gnu: Observation,
    file: Bytes,
    // Report-only scripts can preserve the original positional file.
    #[serde(default)]
    preserves_input: bool,
    #[serde(default)]
    printed: Vec<String>,
    sedx_error: Option<String>,
    #[serde(default)]
    known: BTreeMap<String, Known>,
}

impl Case {
    fn gnu_args(&self, file: bool) -> Vec<&str> {
        self.dialect
            .gnu_flag()
            .into_iter()
            .chain(self.quiet.then_some("-n"))
            .chain(
                self.line_length
                    .iter()
                    .flat_map(|width| ["--line-length", width]),
            )
            .chain(["--sandbox", "-e", &self.gnu_script])
            .chain(file.then_some("input"))
            .collect()
    }

    fn sedx_args(&self, mode: Mode, original: bool) -> Vec<&str> {
        let script = if original {
            &self.gnu_script
        } else {
            self.sedx_script.as_ref().unwrap_or(&self.gnu_script)
        };
        let mut args = vec![self.dialect.sedx_flag()];
        args.extend(self.quiet.then_some("-n"));
        args.extend(["-e", script]);
        args.extend(
            self.line_length
                .iter()
                .flat_map(|width| ["--line-length", width]),
        );
        if let Some(flag) = mode.flag() {
            args.extend([flag, "--force", "--no-backup", "--json", "input"]);
        }
        args
    }

    fn expected(&self, mode: Mode) -> Observation {
        let mut expected = self.gnu.clone();
        if mode.flag().is_some() {
            expected.file = Some(self.file.clone());
            expected.stdout = Bytes::default();
            expected.printed = (expected.status == 0).then(|| self.printed.clone());
        }
        // Regex diagnostics are tool-specific.
        if let Some(error) = &self.sedx_error {
            let prefix = if mode.flag().is_some() {
                "Error processing <input>: "
            } else {
                "Error: "
            };
            expected.stderr = Bytes(format!("{prefix}{error}").into_bytes());
        }
        expected
    }

    fn context(&self) -> String {
        format!(
            "{} locale={} {:?} input={:?} source=/t/{}",
            self.id, self.locale, self.dialect, self.input, self.source
        )
    }
}

struct Report {
    failures: Vec<String>,
}

impl Report {
    fn new() -> Self {
        Self { failures: vec![] }
    }

    fn compare(
        &mut self,
        label: &str,
        expected: &Observation,
        actual: Result<Observation, String>,
        known: Option<&Known>,
    ) {
        let actual = match actual {
            Ok(actual) => actual,
            Err(error) => {
                self.failures
                    .push(format!("{label}: infrastructure error: {error}"));
                return;
            }
        };
        let diff = expected.differences(&actual);
        let failure = match (diff.is_empty(), known) {
            (true, None) => {
                println!("PASS {label}: {actual:?}");
                return;
            }
            (true, Some(known)) => format!("unexpected match; remove exception /t/{}", known.task),
            (false, None) => format!("new difference: {}", diff.join("; ")),
            (false, Some(known)) => {
                let changed = known.observation.differences(&actual);
                if changed.is_empty() {
                    println!("KNOWN {label} /t/{}: {}", known.task, diff.join("; "));
                    return;
                }
                format!(
                    "known result changed /t/{}: {}; current difference: {}",
                    known.task,
                    changed.join("; "),
                    diff.join("; ")
                )
            }
        };
        self.failures.push(format!("{label}: {failure}"));
    }

    fn finish(self) {
        assert!(
            self.failures.is_empty(),
            "{} failed checks:\n{}",
            self.failures.len(),
            self.failures.join("\n")
        );
    }
}

fn probe_gnu(program: &Path) -> Result<String, String> {
    let dir = tempdir().map_err(|e| e.to_string())?;
    let output = run(Command::new(program).arg("--version"), dir.path(), "C", b"")
        .map_err(|e| e.to_string())?;
    let text = String::from_utf8_lossy(&output.stdout);
    let version = text.lines().next().unwrap_or_default();
    if !output.status.success() || !version.ends_with(" (GNU sed) 4.10") {
        return Err(format!(
            "expected GNU sed 4.10, got {} {version:?}",
            output.status
        ));
    }
    Ok(version.to_owned())
}

fn check_locale(program: &Path, locale: &str) -> Result<(), String> {
    let dir = tempdir().map_err(|e| e.to_string())?;
    let output = run(
        Command::new(program).args(["--sandbox", "-e", "s/^.$/X/"]),
        dir.path(),
        locale,
        "é\n".as_bytes(),
    )
    .map_err(|e| e.to_string())?;
    if !output.status.success() || !output.stderr.is_empty() || output.stdout != b"X\n" {
        return Err(format!(
            "{locale} did not match one UTF-8 character: {output:?}"
        ));
    }
    Ok(())
}

fn observe_gnu(case: &Case, program: &Path, file: bool) -> Result<Observation, String> {
    let dir = tempdir().map_err(|e| e.to_string())?;
    let path = dir.path().join("input");
    if file {
        fs::write(&path, &case.input.0).map_err(|e| e.to_string())?;
    }
    let input = if file { &[][..] } else { &case.input.0 };
    let output = run(
        Command::new(program).args(case.gnu_args(file)),
        dir.path(),
        &case.locale,
        input,
    )
    .map_err(|e| e.to_string())?;
    let mut observation = Observation::from_output(output)?;
    let prefix = format!("{}: ", program.display());
    if let Some(message) = observation.stderr.0.strip_prefix(prefix.as_bytes()) {
        observation.stderr = Bytes([b"sed: ", message].concat());
    }
    if file {
        observation.file = Some(Bytes(fs::read(path).map_err(|e| e.to_string())?));
    }
    Ok(observation)
}

fn normalize_path(stderr: &mut Bytes, file: &Path) -> Result<(), String> {
    let canonical = file.canonicalize().map_err(|e| e.to_string())?;
    let mut diagnostic = std::str::from_utf8(&stderr.0)
        .map_err(|e| e.to_string())?
        .to_owned();
    for path in [&canonical, file] {
        diagnostic = diagnostic.replace(path.to_string_lossy().as_ref(), "<input>");
    }
    stderr.0 = diagnostic.into_bytes();
    Ok(())
}

fn observe_sedx(case: &Case, mode: Mode, original: bool) -> Result<Observation, String> {
    let dir = tempdir().map_err(|e| e.to_string())?;
    let file = dir.path().join("input");
    let state = dir.path().join("state");
    let args = case.sedx_args(mode, original);
    let input = if mode.flag().is_some() {
        fs::write(&file, &case.input.0).map_err(|e| e.to_string())?;
        &[][..]
    } else {
        &case.input.0
    };
    let output = run(
        common::sedx_isolated(&state).args(&args),
        dir.path(),
        &case.locale,
        input,
    )
    .map_err(|e| e.to_string())?;
    let mut actual = Observation::from_output(output)?;
    if let Some(flag) = mode.flag() {
        normalize_path(&mut actual.stderr, &file)?;
        actual.file = Some(Bytes(fs::read(&file).map_err(|e| e.to_string())?));
        if !actual.stdout.0.is_empty() {
            let doc: Value = serde_json::from_slice(&actual.stdout.0)
                .map_err(|e| format!("invalid JSON: {e}; stdout={:?}", actual.stdout))?;
            let files = doc["files"].as_array().ok_or("missing JSON files array")?;
            if doc["expression"] != args[usize::from(case.quiet) + 2] {
                return Err(format!("wrong JSON expression: {doc}"));
            }
            if actual.status == 0 {
                let streaming = flag == "--streaming" && !case.streaming_fallback;
                if files.len() != 1 || files[0]["is_streaming"] != streaming {
                    return Err(format!("wrong file processor or file count: {doc}"));
                }
                actual.printed = Some(
                    serde_json::from_value(files[0]["printed_lines"].clone())
                        .map_err(|e| e.to_string())?,
                );
            } else if !files.is_empty() {
                return Err(format!("failed edit reported a processed file: {doc}"));
            }
            actual.stdout = Bytes::default();
        } else {
            return Err("missing file-mode JSON".into());
        }
    }
    if state.join(".sedx/backups").exists() {
        return Err("unexpected backup".into());
    }
    Ok(actual)
}

// Exercise each audit script with the same bytes across dialects and
// locales. GNU sed determines the expected output independently for each.
#[test]
fn live_regex_matrix() {
    if std::env::var_os("SEDX_REQUIRE_GNU_SED").is_none() {
        return;
    }
    let program = std::env::var_os("SEDX_GNU_SED").unwrap_or_else(|| "sed".into());
    let program = Path::new(&program);
    probe_gnu(program).unwrap();
    let cases: Vec<Case> = serde_json::from_str(CORPUS).unwrap();
    let mut report = Report::new();
    let mut check = |case: &mut Case| {
        let label = case.context();
        let reference = observe_gnu(case, program, false).unwrap();
        if reference.status != 0 || !reference.stderr.0.is_empty() {
            report
                .failures
                .push(format!("{label}: GNU sed: {reference:?}"));
            return;
        }
        case.file = reference.stdout.clone();
        case.gnu = reference;
        for mode in MODES {
            report.compare(
                &format!(
                    "{label} {:?} {}",
                    case.gnu_script,
                    mode.flag().unwrap_or("stdin")
                ),
                &case.expected(mode),
                observe_sedx(case, mode, false),
                None,
            );
        }
    };
    let mut audit: Vec<_> = cases
        .into_iter()
        .filter(|case| {
            case.id
                .strip_prefix("bre-")
                .is_some_and(|id| id.parse::<usize>().is_ok())
        })
        .collect();
    assert_eq!(audit.len(), 12);
    for locale in ["C", "C.utf8", "en_US.utf8", "ru_RU.utf8"] {
        if locale != "C" && check_locale(program, locale).is_err() {
            eprintln!("Unavailable locale {locale}");
            continue;
        }
        for dialect in [Dialect::Bre, Dialect::Ere] {
            for case in &mut audit {
                case.locale = locale.to_owned();
                case.dialect = dialect;
                check(case);
            }
        }
    }
    let mut case = audit.pop().unwrap();
    case.id = "regex-neighbors".into();
    case.source = "0027913f-8984-4ed3-a6b5-efa912ac78b6".into();
    let examples: &[(&str, &str, &[u8])] = &[
        (r"s/\(a\|ab\)/[\1]/", r"s/(a|ab)/[\1]/", b"ab\n"),
        (
            r"s/\(\(a\|ab\)\(b\?\)\)/[\1][\2][\3]/g",
            r"s/((a|ab)(b?))/[\1][\2][\3]/g",
            b"ab ab\n",
        ),
        (r"s/\(a\)\?b/[\1]/g", r"s/(a)?b/[\1]/g", b"b ab\n"),
        (r"s/\(a*\)/[\1]/2g", r"s/(a*)/[\1]/2g", b"baaaac\n"),
        (
            r"s/\([a-z]\+\)-\1/<\1>/g",
            r"s/([a-z]+)-\1/<\1>/g",
            b"abc-abc x-y\n",
        ),
        (r"/a/Is//X/g", r"/a/Is//X/g", b"Aaa\nb\n"),
        (r"/x/I,/z/Is/./X/g", r"/x/I,/z/Is/./X/g", b"X\na\nZ\nt\n"),
        (r"\]^[a\]$]d", r"\]^[a\]$]d", b"a\n]\n\\\nb\n"),
        (r"\x^[a\x41]$xd", r"\x^[a\x41]$xd", b"a\nA\nx\n"),
        (r"\x^[a\x4]$xd", r"\x^[a\x4]$xd", b"\x04\nx\n"),
        (r"\x^[a\x]$xd", r"\x^[a\x]$xd", b"a\nx\n\\\nz\n"),
        (r"/^[a\x2dc]$/d", r"/^[a\x2dc]$/d", b"a\nb\nc\nz\n"),
        (r"/^[\d93]$/d", r"/^[\d93]$/d", b"]\na\n"),
        (r"/^[\x61\c@]$/d", r"/^[\x61\c@]$/d", b"a\n\0\nz\n"),
        (
            r"s/[\o141\cA]/\x26\o101\d66/g",
            r"s/[\o141\cA]/\x26\o101\d66/g",
            b"a\n\x01\nz\n",
        ),
        (
            r"/^[\x61-c]$/d; s/./X/g",
            r"/^[\x61-c]$/d; s/./X/g",
            b"b\n\xffa\xffb\r\n\0\xffZ",
        ),
        (
            r"/^.$/d; s/a/Z/g",
            r"/^.$/d; s/a/Z/g",
            b"\xff\n\xf3\xb0\x83\xbf\na\xffb\n",
        ),
        (
            r"/^[a-\xc3\xa9]$/d",
            r"/^[a-\xc3\xa9]$/d",
            "b\né\nz\nA\n".as_bytes(),
        ),
        (r"s/\x00/<&>/g", r"s/\x00/<&>/g", b"a\0\xffb\n"),
        (r"sc\cccXc", r"sc\cccXc", b"c\ncc\n"),
        (r"\c\cccd", r"\c\cccd", b"c\ncc\n"),
        (r"s/\c//Y/", r"s/\c//Y/", b"o\nx\n"),
        (r"N;s/^b/X/m", r"N;s/^b/X/m", b"a\nb\n"),
        (
            r"N;s/^b/X/;s/^b/Y/m",
            r"N;s/^b/X/;s/^b/Y/m",
            b"a\nb\nc\nb\n",
        ),
        (r"N;/^b/Ms/b/X/", r"N;/^b/Ms/b/X/", b"a\nb\n"),
        (r"s/a/X/; /X/d", r"s/a/X/; /X/d", b"a\nb\n"),
        (r"s/[\xff]/X/g", r"s/[\xff]/X/g", b"a\xffb\n"),
        (
            r"s/a/X/I;s/a/Y/;s//Z/g",
            r"s/a/X/I;s/a/Y/;s//Z/g",
            b"AAaaa\xff\0\n\nAa\n\xffa",
        ),
        (r"/^[\xc3\xa9]$/d", r"/^[\xc3\xa9]$/d", "é\nz\n".as_bytes()),
        (r"/^[\c]\x61]$/d", r"/^[\c]\x61]$/d", b"a\n]\n\x1d\nz\n"),
        (r"s/./X/g", r"s/./X/g", b""),
        (r"/\(a\)/!d;s//[\1]/", r"/(a)/!d;s//[\1]/", b"a\n"),
        (r"/\(a\)\?b/!d;s//[\1]/", r"/(a)?b/!d;s//[\1]/", b"b\n"),
        (r"s/a/Y/;s//\1/", r"s/a/Y/;s//\1/", b"aa\n"),
        (r"s/a/Y/;s//\1/", r"s/a/Y/;s//\1/", b"b\n"),
        (r"/a/!d;s//&/;s//\1/", r"/a/!d;s//&/;s//\1/", b"a\n"),
        (
            r"/a/!d;1{s//&/;s/z/Q/;};2s//\1/",
            r"/a/!d;1{s//&/;s/z/Q/;};2s//\1/",
            b"a\na\n",
        ),
        (r"s/a/Y/;s//\u\1x/", r"s/a/Y/;s//\u\1x/", b"aa\n"),
        (r"s/a/Y/;s//\u\2x/", r"s/a/Y/;s//\u\2x/", b"aa\n"),
        (r"s/^/Y/;s//\u\1x/", r"s/^/Y/;s//\u\1x/", b"a\n"),
        ("s/a/X\\\nY/", "s/a/X\\\nY/", b"a\n"),
        ("N;s/a\\\nb/X/", "N;s/a\\\nb/X/", b"a\nb\n"),
        ("/a\\\nb/d", "/a\\\nb/d", b"a\nb\n"),
        (r"s/a/\c/", r"s/a/\c/", b"a\n"),
        (r"s/a/\cA/", r"s/a/\cA/", b"a\n"),
    ];
    let case_conversion: &[(&str, &str, &[u8])] = &[
        (r"s/.*/\U&/", r"s/.*/\U&/", "éяa\n".as_bytes()),
        (r"s/\(ÉЯA\)/\L\1/", r"s/(ÉЯA)/\L\1/", "ÉЯA\n".as_bytes()),
        (r"s/x/\ué/", r"s/x/\ué/", b"x\n"),
        (r"s/x/\lÉ/", r"s/x/\lÉ/", b"x\n"),
        (r"s/\(a*\)\(b\)/\u\1\2/", r"s/(a*)(b)/\u\1\2/", b"b\n"),
        (r"s/x/\L\uÉЯ\EÉ/", r"s/x/\L\uÉЯ\EÉ/", b"x\n"),
        (r"s/.*/\U&/", r"s/.*/\U&/", b"a\0\xffb\n"),
    ];
    check_locale(program, "C.UTF-8").unwrap();
    for (locale, neighbors) in [
        ("C", examples),
        ("C.UTF-8", &[]),
        ("en_US.utf8", examples),
        ("sedx_missing_locale", examples),
    ] {
        for &(bre, ere, input) in neighbors.iter().chain(case_conversion) {
            for (dialect, script) in [(Dialect::Bre, bre), (Dialect::Ere, ere)] {
                case.locale = locale.to_owned();
                case.input = Bytes(input.to_vec());
                case.gnu_script = script.to_owned();
                case.dialect = dialect;
                check(&mut case);
            }
        }
    }
    case.locale = "en_US.utf8".into();
    case.input = Bytes(b"a\n\xff\nzZ".to_vec());
    case.gnu_script = r"/^.$/!{s/z/X/;p;}".into();
    case.quiet = true;
    case.printed = vec!["\u{fffd}".into(), "XZ".into()];
    for dialect in [Dialect::Bre, Dialect::Ere] {
        case.dialect = dialect;
        check(&mut case);
    }
    report.finish();
}

#[test]
fn default_replacement_keeps_gnu_case_directives_literal() {
    let dir = tempdir().unwrap();
    for (script, input, expected) in [
        (r"s/.*/\U&/", "éяa\n", "\\Uéяa\n"),
        (r"s/.*/\L&/", "ÉЯA\n", "\\LÉЯA\n"),
    ] {
        let output = run(
            common::sedx_isolated(&dir.path().join("state")).arg(script),
            dir.path(),
            "C.UTF-8",
            input.as_bytes(),
        )
        .unwrap();
        assert_eq!(output.status.code(), Some(0), "{script}: {output:?}");
        assert!(output.stderr.is_empty(), "{script}: {output:?}");
        assert_eq!(output.stdout, expected.as_bytes(), "{script}");
    }
}

#[test]
fn previous_regex_matches_gnu_in_every_dialect_and_processor() {
    let dir = tempdir().unwrap();
    let dir = dir.path();
    let locale = "C.utf8";
    for (script, input, expected, diagnostic) in [
        ("s/猫/X/;s//Y/", "é猫\né\n猫", "éX\né\nX", None),
        ("/a/s//X/", "aa", "Xa", None),
        ("s/a/X/;//s/X/Y/", "aa\na", "Ya\nX", None),
        ("/a/!d;//s//X/", "aa\nb", "Xa\n", None),
        ("s/a/A/;s/b/B/;s//Y/", "aa", "Aa", None),
        ("s/a/A/;/b/d;s//Y/", "aa", "Aa", None),
        ("s/a/X/;2s/b/B/;s//Y/", "aa", "XY", None),
        ("1s/a/X/;s//Y/", "aa\na", "XY\nY", None),
        ("1s/^/X/;s//Y/", "a\nb", "YXa\nYb", None),
        ("s/a/X/I;s//Y/2g", "AaAa", "XaYY", None),
        (
            "0,//s/a/X/",
            "aa",
            "",
            Some("no previous regular expression"),
        ),
        (
            "s//Y/;s/a/X/",
            "a",
            "",
            Some("no previous regular expression"),
        ),
        ("//p;/a/d", "a", "", Some("no previous regular expression")),
        (
            "2s//Y/",
            "a\nb\n",
            "a\n",
            Some("no previous regular expression"),
        ),
        (
            "2{//p;}",
            "a\nb\n",
            "a\n",
            Some("no previous regular expression"),
        ),
        (
            "p;s//Y/",
            "a\n",
            "a\n",
            Some("no previous regular expression"),
        ),
        (
            "p;//d",
            "a\n",
            "a\n",
            Some("no previous regular expression"),
        ),
        (
            "b next;:next;p;s//Y/",
            "a\n",
            "a\n",
            Some("no previous regular expression"),
        ),
        ("p;s//Y/", "a", "a", Some("no previous regular expression")),
        (
            "a A\np;s//Y/",
            "a",
            "a",
            Some("no previous regular expression"),
        ),
        (
            "a A\nn;s//Y/",
            "a\nb",
            "a\nA\n",
            Some("no previous regular expression"),
        ),
        (
            "i I\np;//d",
            "a",
            "I\na",
            Some("no previous regular expression"),
        ),
        ("s//Y/", "", "", None),
        ("2s//Y/", "a", "a", None),
        (
            "s//Y/I",
            "",
            "",
            Some("cannot specify modifiers on empty regexp"),
        ),
        (
            "//Ip",
            "",
            "",
            Some("cannot specify modifiers on empty regexp"),
        ),
    ] {
        for flavor in ["-B", "-E", ""] {
            let check = |output: &Output, diagnostic: Option<&str>| {
                assert_eq!(
                    output.status.code(),
                    Some(i32::from(diagnostic.is_some())),
                    "{flavor} {script}: {output:?}"
                );
                if let Some(message) = diagnostic {
                    assert!(
                        String::from_utf8_lossy(&output.stderr).contains(message),
                        "{script}: {output:?}"
                    );
                } else {
                    assert!(output.stderr.is_empty(), "{script}: {output:?}");
                }
            };
            let sedx_diagnostic = if script == "//Ip" && flavor.is_empty() {
                Some("address modifiers require BRE or ERE mode")
            } else {
                diagnostic
            };
            fs::write(dir.join("input"), input).unwrap();
            for (file, stdin) in [(None, input.as_bytes()), (Some("input"), b"".as_slice())] {
                if let Some(gnu) =
                    gnu_text_output(dir, locale, flavor, &["-e", script], stdin, file)
                {
                    check(&gnu, diagnostic);
                    assert_eq!(gnu.stdout, expected.as_bytes(), "GNU {flavor} {script}");
                }
            }
            for mode in ["--streaming", "--no-streaming"] {
                let mut cmd = common::sedx_isolated(&dir.join("state"));
                cmd.args((!flavor.is_empty()).then_some(flavor))
                    .args([mode, "-e", script]);
                let output = run(&mut cmd, dir, locale, input.as_bytes()).unwrap();
                check(&output, sedx_diagnostic);
                assert_eq!(
                    output.stdout,
                    expected.as_bytes(),
                    "{flavor} {mode} {script}"
                );

                fs::write(dir.join("input"), input).unwrap();
                let output = run(
                    cmd.args(["--force", "--no-backup", "--json", "input"]),
                    dir,
                    locale,
                    b"",
                )
                .unwrap();
                let file_diagnostic = if script == "//Ip" && !flavor.is_empty() {
                    Some("Invalid regex address //")
                } else {
                    sedx_diagnostic
                };
                check(&output, file_diagnostic);
                let report: Value = serde_json::from_slice(&output.stdout).unwrap();
                if diagnostic.is_none() {
                    assert_eq!(
                        report["files"][0]["is_streaming"],
                        mode == "--streaming",
                        "{flavor} {script}"
                    );
                }
                assert_eq!(
                    fs::read(dir.join("input")).unwrap(),
                    if diagnostic.is_some() {
                        input
                    } else {
                        expected
                    }
                    .as_bytes(),
                    "{flavor} {mode} {script}"
                );
            }
        }
    }
}

#[test]
fn previous_regex_survives_file_boundaries() {
    let dir = tempdir().unwrap();
    let dir = dir.path();
    let config_dir = dir.join("state/.sedx");
    fs::create_dir_all(&config_dir).unwrap();
    fs::write(
        config_dir.join("config.toml"),
        "[compatibility]\nshow_warnings = false\n",
    )
    .unwrap();
    let first = dir.join("first");
    let second = dir.join("second");
    let original = [b"b\na\n".as_slice(), b"A\n".as_slice()];
    for (flavor, capture) in [("-B", r"\(a\)"), ("-E", "(a)"), ("", "(a)")] {
        let cases = [
            ("2s/a/Y/I;$s//X/".to_owned(), "b\nY\n", "X\n"),
            ("2s/a/Y/I;${//d;}".to_owned(), "b\nY\n", ""),
            (format!(r"2s/{capture}/Y/I;$s//[\1]/"), "b\nY\n", "[A]\n"),
            (r"2s/a/Y/I;$s//\1/".to_owned(), "b\nY\n", "\n"),
            (r"2{/a/I!d;s//&/;};$s//\1/".to_owned(), "b\n\n", "\n"),
            // The streaming endpoint scan leaves Z as the last expression.
            // The output pass must still start with the incoming a pattern.
            (
                r"2s/a/Y/I;1{$s//X/;$s/Z/W/;};3~1,4c\Q".to_owned(),
                "b\nY\n",
                "X\n",
            ),
        ];
        for (script, first_expected, second_expected) in cases {
            if flavor.is_empty() && script.ends_with(r"s//\1/") {
                continue; // GNU capture-register behavior is native-only.
            }
            for mode in ["--streaming", "--no-streaming"] {
                fs::write(&first, original[0]).unwrap();
                fs::write(&second, original[1]).unwrap();
                let args: Vec<_> = (!flavor.is_empty())
                    .then_some(flavor)
                    .into_iter()
                    .chain([
                        mode,
                        "--force",
                        "--no-backup",
                        "--json",
                        "-e",
                        &script,
                        "first",
                        "second",
                    ])
                    .collect();
                let preview = contract_command(dir, &[args.as_slice(), &["--dry-run"]].concat());
                assert_eq!(fs::read(&first).unwrap(), original[0], "{args:?}");
                assert_eq!(fs::read(&second).unwrap(), original[1], "{args:?}");
                let applied = contract_command(dir, &args);
                assert_eq!(preview.stdout, applied.stdout, "{args:?}");
                let report: serde_json::Value = serde_json::from_slice(&preview.stdout).unwrap();
                assert_eq!(report["files"].as_array().unwrap().len(), 2, "{args:?}");
                assert_eq!(
                    report["files"][1]["is_streaming"],
                    mode == "--streaming",
                    "{args:?}"
                );
                assert_eq!(report["files"][1]["summary"]["total"], 1, "{args:?}");
                assert_eq!(
                    fs::read(&first).unwrap(),
                    first_expected.as_bytes(),
                    "{args:?}"
                );
                assert_eq!(
                    fs::read(&second).unwrap(),
                    second_expected.as_bytes(),
                    "{args:?}"
                );

                // The same script starting with only the second file has no history.
                fs::write(&second, original[1]).unwrap();
                let isolated = run(
                    common::sedx_isolated(&dir.join("state"))
                        .args(&args[0..args.len() - 2])
                        .arg("second"),
                    dir,
                    "C",
                    b"",
                )
                .unwrap();
                assert_eq!(isolated.status.code(), Some(1), "{args:?}: {isolated:?}");
                assert!(
                    String::from_utf8_lossy(&isolated.stderr)
                        .contains("no previous regular expression"),
                    "{args:?}: {isolated:?}"
                );
                assert_eq!(fs::read(&second).unwrap(), original[1], "{args:?}");
            }
        }
    }
}

#[test]
fn rejected_regex_fields_and_reused_captures_preserve_files() {
    let dir = tempdir().unwrap();
    let path = dir.path().join("input");
    let state = dir.path().join("state");
    let cases: &[(&str, &[u8], &str)] = &[
        (r"/a/!d;s//\1/", b"a\n", "invalid reference"),
        (r"/a/!d;s//&/;/a/!d;s//\1/", b"a\n", "invalid reference"),
        (r"s/a/Y/;s/a/\1/", b"aa\n", "invalid reference"),
        (r"s/z/Y/; /a/!d;s//\2/", b"za\n", "invalid reference"),
        ("s/a/b/;s/c\nd/X/", b"a\n", "missing second"),
        ("s/a/b/;s/b/X\nY/", b"a\n", "missing third"),
        ("s/a/b/;/a\nb/d", b"a\n", "missing closing"),
        ("s/a/b/;/[a\nb]/d", b"a\n", "missing closing"),
    ];
    for &(script, input, diagnostic) in cases {
        for dialect in ["-B", "-E"] {
            for mode in MODES {
                fs::write(&path, input).unwrap();
                let mut cmd = common::sedx_isolated(&state);
                cmd.args([dialect, "-e", script]);
                let stdin = if let Some(flag) = mode.flag() {
                    cmd.args([flag, "--json", "input"]);
                    &[][..]
                } else {
                    input
                };
                let result = run(&mut cmd, dir.path(), "C", stdin).unwrap();
                assert_eq!(result.status.code(), Some(1), "{script:?}: {result:?}");
                assert!(
                    String::from_utf8_lossy(&result.stderr).contains(diagnostic),
                    "{script:?}: {result:?}"
                );
                if mode.flag().is_none() {
                    assert!(result.stdout.is_empty(), "{script:?}: {result:?}");
                }
                assert_eq!(fs::read(&path).unwrap(), input, "{script:?}");
                assert!(!state.join(".sedx/backups").exists(), "{script:?}");
            }
        }
    }
}

#[test]
fn modern_alternating_replacements_keep_captures_and_print_order() {
    let dir = tempdir().unwrap();
    let config_dir = dir.path().join("state/.sedx");
    fs::create_dir_all(&config_dir).unwrap();
    fs::write(
        config_dir.join("config.toml"),
        "[compatibility]\nshow_warnings = false\n",
    )
    .unwrap();
    let path = dir.path().join("input");
    let input = b"aa\nb\na\n";
    let printed = b"a[a]\n<a>[a]\n<a>\n";
    let script = "s/(a)/[${1}]/2p;s/(a)/<${1}>/p";
    if std::env::var_os("SEDX_REQUIRE_GNU_SED").is_some() {
        let gnu = std::env::var_os("SEDX_GNU_SED").unwrap_or_else(|| "sed".into());
        let mut command = Command::new(gnu);
        command.args(["-E", "-n", r"s/(a)/[\1]/2p;s/(a)/<\1>/p"]);
        let output = run(&mut command, dir.path(), "C", input).unwrap();
        assert!(output.status.success());
        assert!(output.stderr.is_empty());
        assert_eq!(output.stdout, printed);
    }

    for mode in MODES {
        if let Some(flag) = mode.flag() {
            fs::write(&path, input).unwrap();
            let result = contract_command(
                dir.path(),
                &[
                    "-n",
                    "-e",
                    script,
                    flag,
                    "--force",
                    "--no-backup",
                    "--json",
                    "input",
                ],
            );
            let report: Value = serde_json::from_slice(&result.stdout).unwrap();
            assert_eq!(report["files"][0]["is_streaming"], flag == "--streaming");
            assert_eq!(
                report["files"][0]["printed_lines"],
                json!(["a[a]", "<a>[a]", "<a>"])
            );
            assert_eq!(fs::read(&path).unwrap(), printed);
        } else {
            let result = contract_command_with_input(dir.path(), &["-n", "-e", script], input);
            assert_eq!(result.stdout, printed);
        }
    }
}

#[test]
fn modern_substitution_can_quote_c_as_the_delimiter() {
    let dir = tempdir().unwrap();
    let path = dir.path().join("input");
    for (script, input, expected) in [
        (r"sc\ccXc", &b"c\n"[..], &b"X\n"[..]),
        (r"1{sc\ccXc;}", &b"c\nc\n"[..], &b"X\nc\n"[..]),
        (r"sc\ccXc;s/z/Y/", &b"c\nz\n"[..], &b"X\nY\n"[..]),
    ] {
        for mode in MODES {
            if let Some(flag) = mode.flag() {
                fs::write(&path, input).unwrap();
                let result = contract_command(
                    dir.path(),
                    &[
                        "-e",
                        script,
                        flag,
                        "--force",
                        "--no-backup",
                        "--json",
                        "input",
                    ],
                );
                let report: Value = serde_json::from_slice(&result.stdout).unwrap();
                assert_eq!(report["files"][0]["is_streaming"], flag == "--streaming");
                assert_eq!(fs::read(&path).unwrap(), expected);
            } else {
                let result = contract_command_with_input(dir.path(), &["-e", script], input);
                assert_eq!(result.stdout, expected);
            }
        }
    }
}

#[test]
fn compatibility_matrix() {
    let cases: Vec<Case> = serde_json::from_str(CORPUS).expect("well-formed corpus");
    let required = std::env::var_os("SEDX_REQUIRE_GNU_SED").is_some();
    let program = std::env::var_os("SEDX_GNU_SED").unwrap_or_else(|| "sed".into());
    let program = Path::new(&program);
    let mut report = Report::new();
    let mut reference_locales = BTreeSet::new();
    if required {
        match probe_gnu(program) {
            Ok(version) => {
                println!("Reference: {version} ({program:?})");
                for locale in cases
                    .iter()
                    .map(|case| case.locale.as_str())
                    .collect::<BTreeSet<_>>()
                {
                    if locale != "C"
                        && let Err(error) = check_locale(program, locale)
                    {
                        report
                            .failures
                            .push(format!("required GNU sed locale: {error}"));
                        continue;
                    }
                    reference_locales.insert(locale);
                }
            }
            Err(error) => report
                .failures
                .push(format!("required GNU sed reference: {error}")),
        }
    } else {
        println!("Reference: recorded GNU sed 4.10 bytes");
    }
    let mut ids = BTreeSet::new();
    for case in &cases {
        assert!(ids.insert(&case.id), "duplicate case {}", case.id);
        let context = case.context();
        let expected_file = if case.gnu.status != 0 || case.preserves_input {
            Some(&case.input)
        } else if case.printed.is_empty() {
            Some(&case.gnu.stdout)
        } else {
            None
        };
        if let Some(diff) = expected_file.and_then(|expected| expected.difference(&case.file)) {
            report
                .failures
                .push(format!("{context}: inconsistent file fixture: {diff}"));
        }
        if reference_locales.contains(case.locale.as_str()) {
            for file in [false, true] {
                let mut expected = case.gnu.clone();
                expected.file = file.then(|| case.input.clone());
                let args = case.gnu_args(file);
                let label = format!("{context} GNU {program:?} {args:?}");
                report.compare(&label, &expected, observe_gnu(case, program, file), None);
            }
        }
        let mut used = BTreeSet::new();
        for original in [false, true] {
            if original && case.id != INSERT_PRINT_NUMBER {
                continue;
            }
            for mode in MODES {
                let suffix = if original { "-original" } else { "" };
                let key = format!("{}{suffix}", mode.flag().unwrap_or("stdin"));
                let known = case.known.get(&key);
                if known.is_some() {
                    used.insert(key.clone());
                }
                let args = case.sedx_args(mode, original);
                let label = format!("{context} {key} sedx {args:?}");
                report.compare(
                    &label,
                    &case.expected(mode),
                    observe_sedx(case, mode, original),
                    known,
                );
            }
        }
        for unused in case.known.keys().filter(|key| !used.contains(*key)) {
            report
                .failures
                .push(format!("{context}: unused exception {unused}"));
        }
    }
    // Keep the coverage requirements independent of the corpus under test.
    let audit_ids = [("range", 20), ("bre", 12), ("insert", 6)]
        .into_iter()
        .flat_map(|(family, count)| (1..=count).map(move |number| format!("{family}-{number:02}")));
    let control_ids = [
        INSERT_PRINT_NUMBER,
        "gnu-append-inline",
        "gnu-insert-inline",
        "gnu-append-multiline",
        "gnu-insert-multiline",
        "gnu-insert-append-group",
        "bre-address-alternatives",
        "bre-address-class-delimiter",
        "bre-address-range-alternatives",
        "bre-nested-address-substitution",
        "ere-nested-address-substitution",
        "ere-substitution-class-delimiter",
        "bre-parentheses",
        "ere-parentheses",
        "ere-no-final-lf",
        "ere-invalid",
        "mixed-eol-edit",
        "record-empty",
        "record-cr-without-lf",
        "record-delete-duplicate",
        "record-join-split",
        "record-hold-append",
        "record-quiet-print",
        "record-quiet-collapse",
        "record-append-before-next",
        "record-restart",
        "record-quit",
        "record-quit-discard",
        "record-partial-insert",
        "record-partial-append",
        "record-quiet-partial-append",
        "list-controls",
        "list-width-override",
        "list-utf8-and-invalid",
        "list-groups-and-prints",
        "list-joined-quiet-selection",
    ];
    for id in audit_ids.chain(control_ids.map(str::to_owned)) {
        if !ids.contains(&id) {
            report.failures.push(format!("missing required case {id}"));
        }
    }
    if let Some(case) = cases.iter().find(|case| case.id == INSERT_PRINT_NUMBER)
        && case
            .sedx_script
            .as_ref()
            .is_none_or(|script| script == &case.gnu_script)
    {
        report.failures.push(format!(
            "{INSERT_PRINT_NUMBER}: missing distinct adapted script for stdin, --streaming and --no-streaming"
        ));
    }
    report.finish();
}

#[test]
#[should_panic(expected = "injected-fixture stdin: new difference: stdout: byte offset 1")]
fn changed_fixture_byte_fails_the_check() {
    let mut expected = Observation {
        status: 0,
        stdout: Bytes(b"ab\n".to_vec()),
        stderr: Bytes::default(),
        file: None,
        printed: None,
    };
    let actual = expected.clone();
    expected.stdout.0[1] = b'Z';
    let mut report = Report::new();
    report.compare("injected-fixture stdin", &expected, Ok(actual), None);
    report.finish();
}

fn contract_command(dir: &Path, args: &[&str]) -> Output {
    contract_command_with_input(dir, args, b"")
}

fn contract_command_with_input(dir: &Path, args: &[&str], input: &[u8]) -> Output {
    let output = run(
        common::sedx_isolated(&dir.join("state")).args(args),
        dir,
        "C",
        input,
    )
    .unwrap_or_else(|e| panic!("{args:?}: {e}"));
    assert!(output.status.success(), "{args:?}: {output:?}");
    assert!(output.stderr.is_empty(), "{args:?}: {output:?}");
    output
}

fn check_file_contract(mode: &str) {
    use std::io::Read;

    let dir = tempdir().unwrap();
    let dir = dir.path();
    let file = dir.join("input");
    let backups = dir.join("state/.sedx/backups");
    let input = b"aa\nbb\ncc\ndd\r\n";
    fs::write(&file, input).unwrap();
    OpenOptions::new()
        .write(true)
        .open(&file)
        .unwrap()
        .set_times(FileTimes::new().set_modified(UNIX_EPOCH + Duration::from_secs(946_684_800)))
        .unwrap();
    let pristine = file.metadata().unwrap();

    let check_untouched = || {
        assert_eq!(fs::read(&file).unwrap(), input);
        let current = file.metadata().unwrap();
        assert_eq!(current.modified().unwrap(), pristine.modified().unwrap());
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt;
            assert_eq!(current.ino(), pristine.ino());
            assert_eq!(current.dev(), pristine.dev());
        }
        assert!(!backups.exists());
    };
    let run_edit = |script: &str, preview: bool, operand: &str| {
        let mut args = vec![mode, "--json", "--no-context", "-B", "-e", script];
        args.extend(preview.then_some("--dry-run"));
        args.push(operand);
        let output = contract_command(dir, &args);
        let document: Value = serde_json::from_slice(&output.stdout).unwrap();
        assert_eq!(document["expression"], script);
        assert_eq!(document["files"].as_array().unwrap().len(), 1);
        let result = document["files"][0].clone();
        assert_eq!(result["is_streaming"], mode == "--streaming");
        result
    };

    for script in ["1i\\aa\n1d;4=", "1a\\bb\n2d;4="] {
        let preview = run_edit(script, true, "input");
        check_untouched();
        let applied = run_edit(script, false, "input");
        check_untouched();
        assert_eq!(preview, applied);
        assert_eq!(applied["printed_lines"], json!(["4"]));
        assert_eq!(applied["changes"], json!([]));
        assert_eq!(
            applied["summary"],
            json!({"total": 0, "modified": 0, "added": 0, "deleted": 0})
        );
        for flags in [&["--dry-run"][..], &[]] {
            let args = [flags, &[mode, "--no-context", "-B", "-e", script, "input"]].concat();
            let text = String::from_utf8(contract_command(dir, &args).stdout).unwrap();
            assert!(!text.lines().any(|line| line.starts_with("L")), "{text:?}");
            assert!(text.lines().any(|line| line == "4"), "{text:?}");
            check_untouched();
        }
    }

    let change = "2s/bb/XX/";
    let mut preview = run_edit(change, true, "input");
    check_untouched();
    let edited_file = dir.join("edited");
    fs::copy(&file, &edited_file).unwrap();
    let applied = run_edit(change, false, "edited");
    preview["path"] = applied["path"].clone();
    assert_eq!(preview, applied);
    assert_eq!(fs::read(file).unwrap(), input);
    assert_eq!(applied["printed_lines"], json!([]));
    assert_eq!(
        applied["changes"],
        json!([{
            "line_number": 2, "change_type": "modified", "old_content": "bb", "content": "XX"
        }])
    );
    assert_eq!(
        applied["summary"],
        json!({"total": 1, "modified": 1, "added": 0, "deleted": 0})
    );
    let cases: Vec<Case> = serde_json::from_str(CORPUS).unwrap();
    let fixture = cases
        .iter()
        .find(|case| case.id == "mixed-eol-edit")
        .unwrap();
    assert_eq!(fixture.input.0, input);
    assert_eq!(fixture.gnu_script, change);
    assert_eq!(fs::read(&edited_file).unwrap(), fixture.file.0);

    let operations: Vec<_> = fs::read_dir(backups)
        .unwrap()
        .map(Result::unwrap)
        .filter(|entry| entry.file_type().unwrap().is_dir())
        .collect();
    assert_eq!(operations.len(), 1);
    let operation = operations[0].path();
    let metadata: Value =
        serde_json::from_slice(&fs::read(operation.join("operation.json")).unwrap()).unwrap();
    assert_eq!(metadata["files"].as_array().unwrap().len(), 1);
    let payload = operation.join(metadata["files"][0]["backup_path"].as_str().unwrap());
    let mut original = Vec::new();
    zstd::stream::read::Decoder::new(File::open(payload).unwrap())
        .unwrap()
        .read_to_end(&mut original)
        .unwrap();
    assert_eq!(original, input);
    let id = metadata["id"].as_str().unwrap();
    contract_command(dir, &["rollback", id]);
    assert_eq!(fs::read(edited_file).unwrap(), input);
}

#[test]
fn long_streaming_records_keep_bytes_and_provenance_across_cycles() {
    // Each of the first two records spans multiple reader buffers.
    let padding = "a".repeat(10_000);
    let first = format!("foo{padding}foo{padding}foo\r\n");
    let mut second = vec![b'b'; 20_000];
    second.extend_from_slice(b"\x00\xff\n");
    let last = b"foo";
    let input = [first.as_bytes(), &second, last].concat();
    let shortened = format!("Z{padding}Z{padding}Z\r\n");
    let expanded = format!("longer{padding}longer{padding}longer\r\n");
    let cases = [
        ("s/absent/Z/g", input.clone(), None),
        (
            "s/foo/Z/g",
            [shortened.as_bytes(), &second, b"Z"].concat(),
            None,
        ),
        (
            "s/foo/longer/g",
            [expanded.as_bytes(), &second, b"longer"].concat(),
            None,
        ),
        (r"1N;/\n/D;$s/foo/Z/g", [&second[..], b"Z"].concat(), None),
        ("1z;1N", [b"\n", &second[..], last].concat(), None),
        (
            "1h;2x;3g",
            [first.as_bytes(), first.as_bytes(), &second].concat(),
            None,
        ),
        (
            "1n;$s/foo/Z/g;=",
            [first.as_bytes(), &second, b"Z"].concat(),
            Some([first.as_bytes(), b"2\n", &second, b"3\nZ"].concat()),
        ),
    ];
    for dialect in ["-B", "-E"] {
        for (script, expected, numbered) in &cases {
            let dir = tempdir().unwrap();
            let path = dir.path().join("input");
            fs::write(&path, &input).unwrap();
            if let Some(gnu) = gnu_text_output(
                dir.path(),
                "C",
                dialect,
                &["-e", script],
                b"",
                Some("input"),
            ) {
                assert!(gnu.status.success() && gnu.stderr.is_empty(), "{script}");
                assert!(
                    gnu.stdout == *numbered.as_ref().unwrap_or(expected),
                    "{script}"
                );
            }

            let args = [
                "--streaming",
                "--no-context",
                "--no-backup",
                "--force",
                "--json",
                dialect,
                "-e",
                script,
                "input",
            ];
            let preview = contract_command(dir.path(), &[&["--dry-run"][..], &args].concat());
            assert!(fs::read(&path).unwrap() == input, "{script}");
            let apply = contract_command(dir.path(), &args);
            let report: Value = serde_json::from_slice(&preview.stdout).unwrap();
            assert_eq!(report["files"][0]["is_streaming"], true, "{script}");
            assert_eq!(preview.stdout, apply.stdout, "{script}");
            assert!(fs::read(&path).unwrap() == *expected, "{script}");
            if numbered.is_some() {
                assert_eq!(report["files"][0]["printed_lines"], json!(["2", "3"]));
                assert_eq!(report["files"][0]["changes"][0]["line_number"], 3);
            }
            if script == &"s/absent/Z/g" {
                assert_eq!(report["files"][0]["changes"], json!([]));
            }
        }
    }
}

#[test]
fn streaming_file_contract() {
    check_file_contract("--streaming");
}

#[test]
fn in_memory_file_contract() {
    check_file_contract("--no-streaming");
}

#[test]
fn record_provenance_matches_in_both_file_reports() {
    for (script, quiet, input, expected) in [
        (
            r"1N;2s/dup/X\nY/",
            false,
            "dup\r\ndup\r\nlast",
            json!([
                {"line_number": 1, "change_type": "modified", "content": "X", "old_content": "dup\r"},
                {"line_number": 2, "change_type": "added", "content": "Y\r", "old_content": null}
            ]),
        ),
        (
            "2P",
            true,
            "dup\r\ndup\r\nlast",
            json!([
                {"line_number": 1, "change_type": "deleted", "content": "dup\r", "old_content": null},
                {"line_number": 3, "change_type": "deleted", "content": "last", "old_content": null}
            ]),
        ),
        (
            "1i\\Z\n1D;2a\\W",
            false,
            "aa\r\nbb\n",
            json!([
                {"line_number": 1, "change_type": "added", "content": "Z", "old_content": null},
                {"line_number": 1, "change_type": "deleted", "content": "aa\r", "old_content": null},
                {"line_number": 3, "change_type": "added", "content": "W", "old_content": null}
            ]),
        ),
    ] {
        for mode in ["--streaming", "--no-streaming"] {
            let dir = tempdir().unwrap();
            let input_path = dir.path().join("input");
            fs::write(&input_path, input).unwrap();
            let mut args = vec![mode, "--no-context", "--json", "--dry-run", "-B"];
            args.extend(quiet.then_some("-n"));
            args.extend(["-e", script, "input"]);
            let output = contract_command(dir.path(), &args);
            let report: Value = serde_json::from_slice(&output.stdout).unwrap();
            let changes: Vec<_> = report["files"][0]["changes"]
                .as_array()
                .unwrap()
                .iter()
                .filter(|change| change["change_type"] != "unchanged")
                .collect();
            assert_eq!(json!(changes), expected, "{mode} {script}");
            assert_eq!(fs::read(input_path).unwrap(), input.as_bytes());
        }
    }
}

#[test]
fn partial_cancellation_keeps_added_and_deleted_records() {
    let added = |line_number, content| {
        json!({"line_number": line_number, "change_type": "added",
               "content": content, "old_content": null})
    };
    let deleted = |line_number, content| {
        json!({"line_number": line_number, "change_type": "deleted",
               "content": content, "old_content": null})
    };
    let modified = |line_number, old_content, content| {
        json!({"line_number": line_number, "change_type": "modified",
               "content": content, "old_content": old_content})
    };
    check_record_reports(
        "1i\\aa\n1d;2s/bb/BB/",
        false,
        "aa\nbb\n",
        "aa\nBB\n",
        None,
        &json!([added(1, "aa"), deleted(1, "aa"), modified(2, "bb", "BB")]),
        "L1: + aa\nL1: - aa\nL2: ~ BB\n",
    );
    check_record_reports(
        "1a\\dup\\\ndup\n1i\\aa\n1d;2d;4s/end/END/",
        false,
        "aa\ndup\ndup\nend",
        "aa\ndup\ndup\ndup\nEND",
        None,
        &json!([
            added(1, "aa"),
            deleted(1, "aa"),
            added(2, "dup"),
            added(3, "dup"),
            deleted(2, "dup"),
            modified(5, "end", "END")
        ]),
        "L1: + aa\nL1: - aa\nL2: + dup\nL3: + dup\nL2: - dup\nL5: ~ END\n",
    );
    check_record_reports(
        "1a\\aa\n1n;2d;3p",
        true,
        "aa\naa\naa\n",
        "aa\naa\n",
        Some("aa"),
        &json!([deleted(1, "aa"), added(1, "aa"), deleted(2, "aa")]),
        "L1: - aa\nL1: + aa\nL2: - aa\n",
    );
}

#[test]
fn zero_width_prefix_keeps_the_original_record_origin() {
    for (script, quiet, input, rewritten, printed) in [
        (r"s/^/X\n/", false, "a\n", "X\na\n", None),
        (r"s/^/X\n/", false, "\n", "X\n\n", None),
        (r"s/^/X\n/", false, "a\r", "X\na\r", None),
        (
            r"1N;s/^/X\n/;p",
            false,
            "a\na\n",
            "X\na\na\n",
            Some("X\na\na"),
        ),
        (
            r"1N;s/^/X\n/;p",
            true,
            "a\na\n",
            "X\na\na\n",
            Some("X\na\na"),
        ),
    ] {
        check_record_reports(
            script,
            quiet,
            input,
            rewritten,
            printed,
            &json!([{"line_number": 1, "change_type": "added", "content": "X", "old_content": null}]),
            "L1: + X\n",
        );
    }
}

#[test]
fn insert_and_append_at_eof_match_gnu_sed() {
    let dir = tempdir().unwrap();
    // The address selects the last record ($), or the first record (1)
    // for the control. The backslash after i/a introduces the added text.
    for (input, address, command, before, after, first_added, added_lf) in [
        ("aa\nbb", "$", 'i', "aa\n", "bb", 2, false),
        ("aa\nbb", "$", 'a', "aa\nbb\n", "", 3, true),
        ("bb", "$", 'i', "", "bb", 1, false),
        ("bb", "$", 'a', "bb\n", "", 2, true),
        ("aa\nbb\n", "$", 'i', "aa\n", "bb\n", 2, false),
        ("aa\nbb\n", "$", 'a', "aa\nbb\n", "", 3, false),
        ("", "$", 'i', "", "", 1, false),
        ("", "$", 'a', "", "", 1, false),
        ("aa\nbb", "1", 'i', "", "aa\nbb", 1, false),
    ] {
        // A backslash followed by a physical script newline continues the text.
        for (text, lines) in [("M", &["M"][..]), ("M\\\nW", &["M", "W"][..])] {
            let script = format!("{address}{command}\\{text}");
            let args = ["-e", &script];
            let mut rewritten = before.to_owned();
            let mut changes = Vec::new();
            let mut report = String::new();
            if added_lf {
                let last = first_added - 1;
                changes.push(json!({"line_number": last, "change_type": "modified",
                                    "content": "bb", "old_content": "bb"}));
                report.push_str(&format!("L{last}: ~ bb\n"));
            }
            if !input.is_empty() {
                for (offset, line) in lines.iter().enumerate() {
                    let number = first_added + offset;
                    rewritten.push_str(line);
                    rewritten.push('\n');
                    changes.push(json!({"line_number": number, "change_type": "added",
                                        "content": line, "old_content": null}));
                    report.push_str(&format!("L{number}: + {line}\n"));
                }
            }
            rewritten.push_str(after);

            check_gnu_side_effect_script(
                dir.path(),
                "-B",
                &args,
                input.as_bytes(),
                rewritten.as_bytes(),
            );
            assert_eq!(
                contract_command_with_input(dir.path(), &["-B", "-e", &script], input.as_bytes())
                    .stdout,
                rewritten.as_bytes(),
                "{script} {input:?}",
            );
            check_record_reports(
                &script,
                false,
                input,
                &rewritten,
                None,
                &json!(changes),
                &report,
            );
        }
    }
}

#[test]
fn ranged_multiline_insertions_report_each_physical_line() {
    let dir = tempdir().unwrap();
    let input = "aa\nbb\ncc\n";
    for (command, before, after, first_added) in [('a', "aa\n", "bb\ncc\n", 2), ('i', "", input, 1)]
    {
        for lines in [&["M", "W"][..], &["M", "", "W"][..]] {
            // The first backslash introduces the text, and each subsequent
            // backslash-LF continues it, including across an empty line.
            let script = format!("1,1{command}\\\n{}", lines.join("\\\n"));
            let rewritten = format!("{before}{}\n{after}", lines.join("\n"));
            let mut changes = Vec::new();
            let mut report = String::new();
            for (offset, line) in lines.iter().enumerate() {
                let number = first_added + offset;
                changes.push(json!({
                    "line_number": number, "change_type": "added",
                    "content": line, "old_content": null
                }));
                report.push_str(&format!("L{number}: + {line}\n"));
            }

            check_gnu_side_effect_script(
                dir.path(),
                "-B",
                &["-e", &script],
                input.as_bytes(),
                rewritten.as_bytes(),
            );
            check_record_reports(
                &script,
                false,
                input,
                &rewritten,
                None,
                &json!(changes),
                &report,
            );
        }
    }
}

#[test]
fn queued_append_reports_the_separator_written_before_it() {
    for (input, content, rewritten) in [
        ("a", "a", "a\nM\n"),
        ("a\r", "a\r", "a\r\nM\n"),
        ("a\n", "a", "a\nM\n"),
        ("a\r\n", "a\r", "a\r\nM\n"),
    ] {
        let mut changes = Vec::new();
        let mut text = String::new();
        if !input.ends_with('\n') {
            changes.push(json!({"line_number": 1, "change_type": "modified",
                                "content": content, "old_content": content}));
            text.push_str(&format!("L1: ~ {content}\n"));
        }
        changes.push(json!({"line_number": 2, "change_type": "added",
                            "content": "M", "old_content": null}));
        text.push_str("L2: + M\n");
        for script in [r"1a\M", "1a\\M\nn", "1a\\M\nN", "1a\\M\nN;q", "1a\\M\n1q"] {
            check_record_reports(
                script,
                false,
                input,
                rewritten,
                None,
                &json!(changes),
                &text,
            );
        }
        check_record_reports(
            "1a\\M\np",
            true,
            input,
            rewritten,
            Some(content),
            &json!(changes),
            &text,
        );
    }
    check_record_reports(
        "1i\\M\nN",
        false,
        "a\r",
        "M\na\r",
        None,
        &json!([{"line_number": 1, "change_type": "added", "content": "M", "old_content": null}]),
        "L1: + M\n",
    );
}

#[test]
fn quit_rewrites_files_like_gnu_and_keeps_prints_separate() {
    // LC_ALL=C, GNU sed 4.10. Explicit prints are routed separately in SedX.
    let gnu = std::env::var_os("SEDX_REQUIRE_GNU_SED")
        .map(|_| std::env::var_os("SEDX_GNU_SED").unwrap_or_else(|| "sed".into()));
    for dialect in ["-B", "-E"] {
        for (input, script, quiet, code, expected, printed, fallback) in [
            ("aa\nbb\ncc\n", "q", false, 0, "aa\n", &[][..], false),
            ("aa\nbb\ncc\n", "Q", false, 0, "", &[], false),
            ("aa\nbb\ncc\n", "2q", false, 0, "aa\nbb\n", &[], false),
            ("aa\nbb\ncc\n", "2Q", false, 0, "aa\n", &[], false),
            ("aa\nbb\ncc\n", "3q", false, 0, "aa\nbb\ncc\n", &[], false),
            ("aa\nbb\ncc\n", "4q", false, 0, "aa\nbb\ncc\n", &[], false),
            ("aa\nbb\ncc\n", "2{{q;}}", false, 0, "aa\nbb\n", &[], false),
            ("aa\nbb\n", "q;s/a/A/", false, 0, "aa\n", &[], false),
            ("aa\nbb\n", "s/z/Z/;q", false, 0, "aa\n", &[], false),
            ("aa\nbb\n", "s/a/a/;q", false, 0, "aa\n", &[], false),
            ("aa\nbb\n", "s/a/A/;s/A/a/;q", false, 0, "aa\n", &[], false),
            ("aa\nbb\n", "h;q", false, 0, "aa\n", &[], false),
            ("aa\nbb\n", "Q;d", false, 0, "", &[], false),
            ("aa\nbb\ncc\n", "s/a/A/;q", false, 0, "Aa\n", &[], false),
            ("aa\nbb\ncc\n", "q5", false, 5, "aa\n", &[], false),
            ("aa\nbb\ncc\n", "Q7", false, 7, "", &[], false),
            ("aa\nbb\ncc\n", "b end;:end;2Q", false, 0, "aa\n", &[], true),
            ("aa\naa\naa\n", "2Q", false, 0, "aa\n", &[], false),
            ("aa\r\nbb\r\ncc", "2q", false, 0, "aa\r\nbb\r\n", &[], false),
            ("aa", "q", false, 0, "aa\n", &[], false),
            ("aa\r", "q", false, 0, "aa\r\n", &[], false),
            ("aa\n", "q", false, 0, "aa\n", &[], false),
            ("", "Q7", false, 0, "", &[], false),
            ("aa\nbb\n", "2q", true, 0, "", &[], false),
            ("aa\nbb\n", "4Q", true, 0, "", &[], false),
            (
                "aa\nbb\n",
                "F",
                true,
                0,
                "aa\nbb\n",
                &["./input", "./input"],
                false,
            ),
            ("aa\nbb\n", "F;1q", true, 0, "", &["./input"], false),
            ("aa\nbb\n", "F;1Q", true, 0, "", &["./input"], false),
            (
                "aa\nbb\n",
                "F;99q",
                true,
                0,
                "",
                &["./input", "./input"],
                false,
            ),
            (
                "aa\nbb\n",
                "F;99Q",
                true,
                0,
                "",
                &["./input", "./input"],
                false,
            ),
            ("aa\nbb\n", "2p;2q", true, 0, "bb\n", &["bb"], false),
            ("aa\nbb\n", "=;p;q", false, 0, "aa\n", &["1", "aa"], false),
            ("aa\nbb\n", "1a\\M\n1Q", false, 0, "", &[], false),
        ] {
            let dir = tempdir().unwrap();
            let dir = dir.path();
            let label = format!("{dialect} {script:?} {input:?} quiet={quiet}");
            let gnu_stdout = gnu.as_ref().map(|gnu| {
                fs::write(dir.join("reference"), input).unwrap();
                let mut reference = Command::new(gnu);
                reference
                    .args((dialect == "-E").then_some("-E"))
                    .args(quiet.then_some("-n"))
                    .args(["-e", script]);
                let stdin = run(&mut reference, dir, "C", input.as_bytes()).unwrap();
                assert_eq!(stdin.status.code(), Some(code), "{label}");
                assert!(stdin.stderr.is_empty(), "{stdin:?}");
                let inplace = run(reference.args(["-i", "reference"]), dir, "C", b"").unwrap();
                assert_eq!(inplace.status.code(), Some(code), "{label}");
                assert!(
                    inplace.stdout.is_empty() && inplace.stderr.is_empty(),
                    "{inplace:?}"
                );
                let gnu_bytes = match script {
                    "=;p;q" => "1\naa\naa\n",
                    "F;1q" | "F;1Q" => "reference\n",
                    "F" | "F;99q" | "F;99Q" => "reference\nreference\n",
                    _ => expected,
                };
                assert_eq!(
                    fs::read(dir.join("reference")).unwrap(),
                    gnu_bytes.as_bytes(),
                    "{label}"
                );
                stdin.stdout
            });
            for mode in ["--streaming", "--no-streaming"] {
                for args in [
                    &["--dry-run", "./input"][..],
                    &["-i", "./input"][..],
                    &["./input"][..],
                ] {
                    let path = dir.join("input");
                    fs::write(&path, input).unwrap();
                    let before = fs::metadata(&path).unwrap();
                    let mut command = common::sedx_isolated(&dir.join(mode));
                    command
                        .args([mode, dialect, "--json", "--no-context"])
                        .args(quiet.then_some("-n"))
                        .args(["-e", script])
                        .args(args);
                    let interactive = args.contains(&"-i");
                    let output = run(
                        &mut command,
                        dir,
                        "C",
                        if interactive { b"n\n" } else { b"" },
                    )
                    .unwrap();
                    assert_eq!(output.status.code(), Some(code), "{label}: {output:?}");
                    if interactive && input != expected {
                        assert!(
                            output.stderr.ends_with(b"Operation cancelled.\n"),
                            "{output:?}"
                        );
                    } else {
                        assert!(output.stderr.is_empty(), "{output:?}");
                    }
                    let report: Value = serde_json::from_slice(&output.stdout).unwrap();
                    let file = &report["files"][0];
                    assert_eq!(
                        file["is_streaming"],
                        mode == "--streaming" && !fallback,
                        "{label}"
                    );
                    assert_eq!(file["printed_lines"], json!(printed), "{label}");
                    if script.starts_with("F;") {
                        assert_eq!(file["summary"]["deleted"], 2, "{label}");
                        assert_eq!(
                            file["changes"],
                            json!([
                                {"line_number": 1, "change_type": "deleted",
                                 "content": "aa", "old_content": null},
                                {"line_number": 2, "change_type": "deleted",
                                 "content": "bb", "old_content": null}
                            ]),
                            "{label}"
                        );
                    }
                    assert_eq!(
                        file["summary"]["total"] == 0,
                        input == expected,
                        "{label}: {file}"
                    );
                    let apply = args.len() == 1;
                    assert_eq!(
                        fs::read(&path).unwrap(),
                        if apply { expected } else { input }.as_bytes(),
                        "{label}"
                    );
                    if !apply || input == expected {
                        let after = fs::metadata(&path).unwrap();
                        assert_eq!(after.modified().unwrap(), before.modified().unwrap());
                        #[cfg(unix)]
                        {
                            use std::os::unix::fs::MetadataExt;
                            assert_eq!(after.ino(), before.ino());
                        }
                        assert!(!dir.join(mode).join(".sedx/backups").exists(), "{label}");
                    } else {
                        let backups = dir.join(mode).join(".sedx/backups");
                        let operation = fs::read_dir(backups)
                            .unwrap()
                            .map(Result::unwrap)
                            .find(|entry| entry.path().is_dir())
                            .unwrap()
                            .path();
                        let metadata: Value = serde_json::from_slice(
                            &fs::read(operation.join("operation.json")).unwrap(),
                        )
                        .unwrap();
                        let rollback = run(
                            common::sedx_isolated(&dir.join(mode))
                                .args(["rollback", metadata["id"].as_str().unwrap()]),
                            dir,
                            "C",
                            b"",
                        )
                        .unwrap();
                        assert!(rollback.status.success(), "{rollback:?}");
                        assert_eq!(fs::read(path).unwrap(), input.as_bytes());
                    }
                }
                if let Some(gnu_stdout) = &gnu_stdout {
                    let mut stdin = common::sedx_isolated(&dir.join(mode));
                    stdin
                        .arg(dialect)
                        .args(quiet.then_some("-n"))
                        .args(["-e", script]);
                    let output = run(&mut stdin, dir, "C", input.as_bytes()).unwrap();
                    assert_eq!(output.status.code(), Some(code), "{label}");
                    assert!(output.stderr.is_empty(), "{output:?}");
                    assert_eq!(&output.stdout, gnu_stdout, "{label}");
                }
            }
        }
    }
}

#[test]
fn quiet_append_order_matches_gnu_sed_in_output_and_reports() {
    let input = b"aa\nbb\ncc\n";
    let gnu = std::env::var_os("SEDX_REQUIRE_GNU_SED")
        .map(|_| std::env::var_os("SEDX_GNU_SED").unwrap_or_else(|| "sed".into()));

    // Recorded with GNU sed 4.10 in LC_ALL=C.
    for (script, expected, printed, added) in [
        (
            "1a\\M\n1N\np",
            "M\naa\nbb\ncc\n",
            &["aa\nbb", "cc"][..],
            &[(1, "M")][..],
        ),
        (
            "1a\\M\n1a\\W\n1N\np",
            "M\nW\naa\nbb\ncc\n",
            &["aa\nbb", "cc"],
            &[(1, "M"), (2, "W")],
        ),
        ("1a\\M\n1n\np", "M\nbb\ncc\n", &["bb", "cc"], &[(1, "M")]),
        (
            "1i\\M\n1N\np",
            "M\naa\nbb\ncc\n",
            &["aa\nbb", "cc"],
            &[(1, "M")],
        ),
        (
            "1a\\M\np\n1N\np",
            "aa\nM\naa\nbb\ncc\ncc\n",
            &["aa", "aa\nbb", "cc", "cc"],
            &[(2, "M"), (3, "aa"), (6, "cc")],
        ),
    ] {
        let expected_rows: Vec<_> = added
            .iter()
            .map(|(line, content)| format!("L{line}: + {content}"))
            .collect();
        for dialect in [Dialect::Bre, Dialect::Ere] {
            let dir = tempdir().unwrap();
            let dir = dir.path();
            let args = [dialect.sedx_flag(), "-n", "-e", script];
            let case = format!("{dialect:?} {script:?}");
            if let Some(program) = &gnu {
                let mut command = Command::new(program);
                command.args(dialect.gnu_flag()).args(["-n", "-e", script]);
                let output = run(&mut command, dir, "C", input).unwrap();
                assert_eq!(output.status.code(), Some(0), "GNU sed {case}");
                assert!(output.stderr.is_empty(), "GNU sed {case}: {output:?}");
                assert_eq!(output.stdout, expected.as_bytes(), "GNU sed {case}");
            }
            let stdin = contract_command_with_input(dir, &args, input);
            assert_eq!(stdin.stdout, expected.as_bytes(), "stdin {case}");

            for mode in ["--streaming", "--no-streaming"] {
                for name in ["preview-json", "preview-text", "apply"] {
                    fs::write(dir.join(name), input).unwrap();
                }
                let command = |suffix: &[&str]| {
                    contract_command(dir, &[args.as_slice(), &[mode], suffix].concat()).stdout
                };
                for flags in [
                    &["--dry-run", "--json", "preview-json"][..],
                    &["--force", "--no-backup", "--json", "apply"][..],
                ] {
                    let report: Value = serde_json::from_slice(&command(flags)).unwrap();
                    let file = &report["files"][0];
                    assert_eq!(file["is_streaming"], mode == "--streaming", "{mode} {case}");
                    assert_eq!(file["printed_lines"], json!(printed), "{mode} {case}");
                    let actual: Vec<_> = file["changes"]
                        .as_array()
                        .unwrap()
                        .iter()
                        .filter(|change| change["change_type"] == "added")
                        .map(|change| {
                            (
                                change["line_number"].as_u64().unwrap(),
                                change["content"].as_str().unwrap(),
                            )
                        })
                        .collect();
                    assert_eq!(actual, added, "{mode} {case} {flags:?}");
                }
                let text = String::from_utf8(command(&["--dry-run", "preview-text"])).unwrap();
                let rows: Vec<_> = text
                    .lines()
                    .filter(|line| line.starts_with('L') && line.contains(": + "))
                    .collect();
                assert_eq!(rows, expected_rows, "{mode} {case}");
                for name in ["preview-json", "preview-text"] {
                    assert_eq!(fs::read(dir.join(name)).unwrap(), input, "{mode} {case}");
                }
                assert_eq!(
                    fs::read(dir.join("apply")).unwrap(),
                    expected.as_bytes(),
                    "{mode} {case}"
                );
            }
        }
    }
}

#[test]
fn deferred_append_reports_physical_output_in_emission_order() {
    // GNU sed 4.10, LC_ALL=C: LF ends the append text before the next command.
    let input = "a\r\nb\nc";
    for (script, output, rows) in [
        (
            "1a\\M\n1n;2Q",
            "a\r\nM\n",
            &["L1: = a\r", "L2: + M", "L2: - b", "L3: - c"][..],
        ),
        (
            "1a\\M\n1n;2q",
            "a\r\nM\nb\n",
            &["L1: = a\r", "L2: + M", "L3: = b", "L3: - c"],
        ),
        (
            "1a\\M\n1N;2Q",
            "M\n",
            &["L1: + M", "L1: - a\r", "L2: - b", "L3: - c"],
        ),
        (
            "1a\\M\n1N;2q",
            "M\na\r\nb\n",
            &["L1: + M", "L2: = a\r", "L3: = b", "L3: - c"],
        ),
        (
            "1a\\M\n1n",
            "a\r\nM\nb\nc",
            &["L1: = a\r", "L2: + M", "L3: = b", "L4: = c"],
        ),
        (
            "1a\\M\n1N",
            "M\na\r\nb\nc",
            &["L1: + M", "L2: = a\r", "L3: = b"],
        ),
        (
            "1a\\M\n1n;2s/b/B/",
            "a\r\nM\nB\nc",
            &["L1: = a\r", "L2: + M", "L3: ~ B", "L4: = c"],
        ),
        (
            "1a\\M\n1N;2s/a/A/",
            "M\nA\r\nb\nc",
            &["L1: + M", "L2: ~ A\r", "L3: = b", "L4: = c"],
        ),
    ] {
        for mode in ["--streaming", "--no-streaming"] {
            for dialect in ["-B", "-E"] {
                let dir = tempdir().unwrap();
                for name in ["preview", "apply"] {
                    fs::write(dir.path().join(name), input).unwrap();
                }
                let stdin = contract_command_with_input(
                    dir.path(),
                    &[dialect, "-e", script],
                    input.as_bytes(),
                );
                assert_eq!(stdin.stdout, output.as_bytes());
                let args = [mode, dialect, "-e", script];
                let command = |suffix: &[&str]| {
                    contract_command(dir.path(), &[args.as_slice(), suffix].concat()).stdout
                };
                for (flags, show_context) in [
                    (&["--dry-run", "preview"][..], true),
                    (&["--dry-run", "--no-context", "preview"][..], false),
                ] {
                    let text = String::from_utf8(command(flags)).unwrap();
                    let actual: Vec<_> = text
                        .split('\n')
                        .filter(|line| line.starts_with('L'))
                        .collect();
                    let expected: Vec<_> = rows
                        .iter()
                        .copied()
                        .filter(|line| show_context || !line.contains(": = "))
                        .map(|line| line.replace('\r', r"\r"))
                        .collect();
                    assert_eq!(actual, expected, "{mode} {dialect} {script}");
                }
                for flags in [
                    &["--dry-run", "--json", "preview"][..],
                    &["--json", "apply"][..],
                ] {
                    let report: Value = serde_json::from_slice(&command(flags)).unwrap();
                    let actual: Vec<_> = report["files"][0]["changes"]
                        .as_array()
                        .unwrap()
                        .iter()
                        .map(|change| {
                            let marker = match change["change_type"].as_str().unwrap() {
                                "added" => "+",
                                "deleted" => "-",
                                "modified" => "~",
                                "unchanged" => "=",
                                other => panic!("Unexpected change type {other}"),
                            };
                            format!(
                                "L{}: {marker} {}",
                                change["line_number"],
                                change["content"].as_str().unwrap()
                            )
                        })
                        .collect();
                    let expected: Vec<_> = rows
                        .iter()
                        .copied()
                        .filter(|line| mode == "--streaming" || !line.contains(": = "))
                        .collect();
                    assert_eq!(actual, expected, "{mode} {dialect} {script}");
                }
                assert_eq!(
                    fs::read(dir.path().join("preview")).unwrap(),
                    input.as_bytes()
                );
                assert_eq!(
                    fs::read(dir.path().join("apply")).unwrap(),
                    output.as_bytes()
                );
            }
        }
    }
}

#[test]
fn quiet_metadata_is_separate_from_file_selection() {
    for mode in ["--streaming", "--no-streaming"] {
        for dialect in ["-B", "-E"] {
            for (script, input, printed, selected, suppressed) in [
                ("=", "a\r", vec!["1"], None, 0),
                ("2=", "a\r", vec![], None, 0),
                ("1=", "a\r\nb", vec!["1"], None, 0),
                ("1{=;}", "a\r\nb", vec!["1"], None, 0),
                ("1=;1q", "a\r\nb", vec!["1"], Some(""), 2),
                ("1=;1Q", "a\r\nb", vec!["1"], Some(""), 2),
                ("1{=;q;}", "a\r\nb", vec!["1"], Some(""), 2),
                ("1{=;Q;}", "a\r\nb", vec!["1"], Some(""), 2),
                ("1=;9q", "a\r\nb", vec!["1"], Some(""), 2),
                ("q", "a\r\nb", vec![], Some(""), 2),
                ("1{q;}", "a\r\nb", vec![], Some(""), 2),
                ("1Q", "a\r\nb", vec![], Some(""), 2),
                ("n;=", "a\r\nb", vec!["2"], None, 2),
                ("N;=", "a\r\nb", vec!["2"], None, 2),
                ("1{n;=;q;}", "a\nb\na", vec!["2"], Some(""), 3),
                ("1{N;=;Q;}", "a\nb\na", vec!["2"], Some(""), 3),
                ("1{=;9n;}", "a\r\nb", vec!["1"], None, 0),
                ("=;2p", "a\r\nb", vec!["1", "2", "b"], Some("b"), 1),
            ] {
                let dir = tempdir().unwrap();
                let args = [mode, dialect, "-n", "--no-context", "-e", script];
                let command = |suffix: &[&str]| {
                    contract_command(dir.path(), &[args.as_slice(), suffix].concat()).stdout
                };
                for name in ["preview", "apply"] {
                    fs::write(dir.path().join(name), input).unwrap();
                }
                let path = dir.path().join("apply");
                let before = fs::metadata(&path).unwrap();
                for suffix in [
                    ["--dry-run", "--json", "preview"].as_slice(),
                    &["--json", "apply"],
                ] {
                    let report: Value = serde_json::from_slice(&command(suffix)).unwrap();
                    let file = &report["files"][0];
                    assert_eq!(file["is_streaming"], mode == "--streaming");
                    assert_eq!(file["printed_lines"], json!(printed));
                    assert_eq!(file["summary"]["total"], suppressed);
                    let changes: Vec<_> = input
                        .split('\n')
                        .take(suppressed)
                        .enumerate()
                        .map(|(index, content)| {
                            json!({
                                "line_number": index + 1, "change_type": "deleted",
                                "content": content, "old_content": null
                            })
                        })
                        .collect();
                    assert_eq!(file["changes"], json!(changes), "{mode} {script}");
                }
                let text = String::from_utf8(command(&["--dry-run", "preview"])).unwrap();
                let deletions: Vec<_> = text
                    .split('\n')
                    .filter(|line| line.starts_with('L') && line.contains(": - "))
                    .collect();
                let expected: Vec<_> = input
                    .split('\n')
                    .take(suppressed)
                    .enumerate()
                    .map(|(index, content)| {
                        format!("L{}: - {}", index + 1, content.replace('\r', r"\r"))
                    })
                    .collect();
                assert_eq!(deletions, expected, "{mode} {script}: {text:?}");
                for line in printed {
                    let line = line.replace('\r', r"\r");
                    assert!(text.split('\n').any(|entry| entry == line), "{text:?}");
                }
                assert_eq!(
                    fs::read(dir.path().join("preview")).unwrap(),
                    input.as_bytes()
                );
                assert_eq!(
                    fs::read(&path).unwrap(),
                    selected.unwrap_or(input).as_bytes()
                );
                let backups = contract_command(dir.path(), &["backup", "list"]).stdout;
                assert_eq!(backups.is_empty(), selected.is_none());
                if selected.is_none() {
                    let after = fs::metadata(&path).unwrap();
                    assert_eq!(after.modified().unwrap(), before.modified().unwrap());
                    #[cfg(unix)]
                    {
                        use std::os::unix::fs::MetadataExt;
                        assert_eq!(after.ino(), before.ino());
                    }
                }
            }
        }
    }
}

#[test]
#[cfg(unix)]
fn quit_rewrites_only_the_first_file_with_a_low_descriptor_limit() {
    use std::os::unix::{fs::MetadataExt, process::CommandExt};
    use std::process::Command;

    let dir = tempdir().unwrap();
    let inputs: Vec<_> = (0..40)
        .rev()
        .map(|index| {
            let path = dir.path().join(format!("{index:02}.txt"));
            let prefix = if index % 2 == 0 { "print" } else { "record" };
            let line = format!("{prefix}-{index:02}");
            let bytes = format!("{line}\r\nnever read\n");
            fs::write(&path, &bytes).unwrap();
            let before = fs::metadata(&path).unwrap();
            (path.canonicalize().unwrap(), line, bytes, before)
        })
        .collect();

    for mode in ["--streaming", "--no-streaming"] {
        for dry_run in [false, true] {
            for script in ["q", "1{q;}", "Q", "/^print/p;q"] {
                for json in [false, true] {
                    let (first, _, original, _) = &inputs[0];
                    fs::write(first, original).unwrap();
                    let mut command = Command::new(env!("CARGO_BIN_EXE_sedx"));
                    command
                        .env("LC_ALL", "C")
                        .env("NO_COLOR", "1")
                        .env("SEDX_HOME", dir.path().join("state"))
                        .args(["-B", mode, "--no-context", "--force", "--no-backup"])
                        .args(dry_run.then_some("--dry-run"))
                        .args(json.then_some("--json"))
                        .arg(script)
                        .args(inputs.iter().map(|(path, _, _, _)| path));
                    // SAFETY: The child hook only invokes setrlimit and reports its error.
                    unsafe {
                        command.pre_exec(|| {
                            let limit = libc::rlimit {
                                rlim_cur: 32,
                                rlim_max: 32,
                            };
                            if libc::setrlimit(libc::RLIMIT_NOFILE, &limit) == 0 {
                                Ok(())
                            } else {
                                Err(std::io::Error::last_os_error())
                            }
                        });
                    }
                    let output = command.output().unwrap();
                    assert!(output.status.success(), "{command:?}: {output:?}");
                    assert!(output.stderr.is_empty(), "{output:?}");
                    if json {
                        let report: Value = serde_json::from_slice(&output.stdout).unwrap();
                        let files = report["files"].as_array().unwrap();
                        assert_eq!(files.len(), 1);
                        for (file, (path, line, _, _)) in files.iter().zip(&inputs) {
                            assert_eq!(file["path"], path.to_str().unwrap());
                            assert_eq!(
                                file["summary"]["deleted"],
                                if script == "Q" { 2 } else { 1 }
                            );
                            let printed = if script == "/^print/p;q" && line.starts_with("print") {
                                json!([format!("{line}\r")])
                            } else {
                                json!([])
                            };
                            assert_eq!(file["printed_lines"], printed);
                        }
                    } else {
                        let text = String::from_utf8(output.stdout).unwrap();
                        assert!(text.contains("L2: - never read"), "{text:?}");
                        assert_eq!(text.contains("L1: - "), script == "Q", "{text:?}");
                    }
                    let expected = if dry_run {
                        original.as_str()
                    } else if script == "Q" {
                        ""
                    } else {
                        original.split_inclusive('\n').next().unwrap()
                    };
                    assert_eq!(fs::read(first).unwrap(), expected.as_bytes());
                }
            }
        }
    }

    for (path, _, bytes, before) in inputs.into_iter().skip(1) {
        let after = fs::metadata(&path).unwrap();
        assert_eq!(fs::read(path).unwrap(), bytes.as_bytes());
        assert_eq!(after.ino(), before.ino());
        assert_eq!(after.modified().unwrap(), before.modified().unwrap());
    }
    assert!(
        contract_command(dir.path(), &["backup", "list"])
            .stdout
            .is_empty()
    );
}

#[test]
fn quit_reports_the_lf_when_the_script_rewrites_the_file() {
    for (input, content) in [("a", "a"), ("a\r", "a\r")] {
        for (script, quiet, replacement, printed) in [
            ("q", false, content.to_owned(), None),
            ("p;q", true, content.to_owned(), Some(content)),
            ("s/a/A/;q", false, content.replacen('a', "A", 1), None),
        ] {
            check_record_reports(
                script,
                quiet,
                input,
                &format!("{replacement}\n"),
                printed,
                &json!([{"line_number": 1, "change_type": "modified",
                         "content": replacement, "old_content": content}]),
                &format!("L1: ~ {replacement}\n"),
            );
        }
    }
}

fn check_record_reports(
    script: &str,
    quiet: bool,
    input: &str,
    rewritten: &str,
    printed: Option<&str>,
    expected: &Value,
    expected_text: &str,
) {
    let rows = expected.as_array().unwrap();
    let total = rows.len();
    let count = |kind| rows.iter().filter(|row| row["change_type"] == kind).count();
    let (modified, added, deleted) = (count("modified"), count("added"), count("deleted"));
    for mode in ["--streaming", "--no-streaming"] {
        let dir = tempdir().unwrap();
        for name in ["preview", "apply", "apply-text"] {
            fs::write(dir.path().join(name), input).unwrap();
        }
        let mut args = vec![mode, "--no-context", "-B"];
        args.extend(quiet.then_some("-n"));
        args.extend(["-e", script]);
        let command = |suffix: &[&str]| {
            contract_command(dir.path(), &[args.as_slice(), suffix].concat()).stdout
        };
        for suffix in [
            ["--json", "--dry-run", "preview"].as_slice(),
            &["--json", "apply"],
        ] {
            let report: Value = serde_json::from_slice(&command(suffix)).unwrap();
            let file = &report["files"][0];
            assert_eq!(file["is_streaming"], mode == "--streaming");
            let changes: Vec<_> = file["changes"]
                .as_array()
                .unwrap()
                .iter()
                .filter(|change| change["change_type"] != "unchanged")
                .collect();
            assert_eq!(json!(changes), *expected, "{mode} {script} {input:?}");
            assert_eq!(
                file["printed_lines"],
                json!(printed.into_iter().collect::<Vec<_>>())
            );
            assert_eq!(
                file["summary"],
                json!({
                    "total": total, "modified": modified, "added": added, "deleted": deleted
                })
            );
        }
        for (suffix, answer) in [
            (&["--dry-run", "preview"][..], &b""[..]),
            (&["--interactive", "apply-text"][..], &b"y\n"[..]),
        ] {
            let output = contract_command_with_input(
                dir.path(),
                &[args.as_slice(), suffix].concat(),
                answer,
            );
            let text = String::from_utf8(output.stdout).unwrap();
            assert!(
                text.contains(&expected_text.replace('\r', r"\r")),
                "{mode} {script} {input:?}: {text:?}"
            );
            let summary = if total == 0 {
                "Total: 0 changes".to_owned()
            } else {
                format!(
                    "Total: {total} changes ({modified} modified, {added} added, {deleted} deleted)"
                )
            };
            assert!(text.lines().any(|line| line == summary), "{text:?}");
        }
        assert_eq!(
            fs::read(dir.path().join("preview")).unwrap(),
            input.as_bytes()
        );
        assert_eq!(
            fs::read(dir.path().join("apply")).unwrap(),
            rewritten.as_bytes()
        );
        assert_eq!(
            fs::read(dir.path().join("apply-text")).unwrap(),
            rewritten.as_bytes()
        );
    }
}

#[test]
fn invalid_utf8_survives_preview_edit_and_rollback() {
    for mode in ["--streaming", "--no-streaming"] {
        let dir = tempdir().unwrap();
        let dir = dir.path();
        let file = dir.join("input");
        let input = b"before\r\n\xffafter";
        fs::write(&file, input).unwrap();
        let modified = file.metadata().unwrap().modified().unwrap();
        let backups = dir.join("state/.sedx/backups");
        let args = [mode, "--json", "-B", "-e", "s/before/X/", "input"];
        let mut preview = args.to_vec();
        preview.push("--dry-run");
        contract_command(dir, &preview);
        assert_eq!(fs::read(&file).unwrap(), input);
        assert_eq!(file.metadata().unwrap().modified().unwrap(), modified);
        assert!(!backups.exists());
        contract_command(dir, &args);
        assert_eq!(fs::read(&file).unwrap(), b"X\r\n\xffafter");
        let operation = fs::read_dir(backups)
            .unwrap()
            .map(Result::unwrap)
            .find(|entry| entry.path().is_dir())
            .unwrap()
            .path();
        let metadata: Value =
            serde_json::from_slice(&fs::read(operation.join("operation.json")).unwrap()).unwrap();
        contract_command(dir, &["rollback", metadata["id"].as_str().unwrap()]);
        assert_eq!(fs::read(&file).unwrap(), input);
    }
}

#[test]
fn rejects_malformed_addresses_before_writing() {
    let dir = tempdir().unwrap();
    let dir = dir.path();
    let file = dir.join("input");
    let input = b"1\n2\n3\n";
    fs::write(&file, input).unwrap();

    for address in [
        "0p",
        "0,2p",
        "0,0p",
        "+1p",
        "~2p",
        "1,!p",
        "1,,2p",
        "1!,2p",
        "1,2! !p",
        "1,+-2p",
        "1,-2p",
        "1,\n2p",
        "1,\u{b}2p",
        "1,\u{a0}2p",
        "1\u{b}p",
        "1\u{a0}p",
        "1,2q",
        "/[[//d",
        r"\#[[/#d",
        "/[[/[:digit]/d",
        r"\#[[/[:digit]#d",
    ] {
        let script = format!("s/1/X/;{address}");
        for dialect in [Dialect::Bre, Dialect::Ere] {
            if std::env::var_os("SEDX_REQUIRE_GNU_SED").is_some() {
                let program = std::env::var_os("SEDX_GNU_SED").unwrap_or_else(|| "sed".into());
                let output = run(
                    Command::new(program).args(dialect.gnu_flag()).args([
                        "--sandbox",
                        "-e",
                        &script,
                    ]),
                    dir,
                    "C",
                    input,
                )
                .unwrap();
                assert_eq!(output.status.code(), Some(1), "{script:?}: {output:?}");
                assert!(output.stdout.is_empty(), "{script:?}: {output:?}");
                assert!(!output.stderr.is_empty(), "{script:?}: {output:?}");
            }
            for mode in MODES {
                let mut cmd = common::sedx_isolated(&dir.join("state"));
                cmd.args([dialect.sedx_flag(), "-e", &script]);
                if let Some(flag) = mode.flag() {
                    cmd.args([flag, "--force", "--no-backup", "input"]);
                }
                let output = run(&mut cmd, dir, "C", input).unwrap();
                assert_eq!(output.status.code(), Some(1), "{script:?}: {output:?}");
                assert!(output.stdout.is_empty(), "{script:?}: {output:?}");
                assert!(!output.stderr.is_empty(), "{script:?}: {output:?}");
                assert_eq!(fs::read(&file).unwrap(), input);
            }
        }
    }
}

#[test]
fn equivalent_range_changes_use_the_same_report_coordinates() {
    let row = |line_number, change_type, content, old_content: Option<&str>| {
        json!({"line_number": line_number, "change_type": change_type,
               "content": content, "old_content": old_content})
    };
    let deleted = |number, text| row(number, "deleted", text, None);
    let modified = |number, old, text| row(number, "modified", text, Some(old));
    let four = "1\n2\n3\n4\n";
    for (scripts, input, rewritten, expected, diff) in [
        (
            &[r"1,3c\X", r"1~9,3c\X", "1~9,3{\n1,3c\\X\n}"][..],
            four,
            "X\n4\n",
            vec![deleted(1, "1"), deleted(2, "2"), modified(1, "3", "X")],
            &["L1: - 1", "L2: - 2", "L1: ~ X"][..],
        ),
        (
            &[r"/^[135]$/,3c\X", r"1~2,3c\X"],
            "1\n2\n3\n4\n5\n6\n",
            "X\n4\nX\n6\n",
            vec![
                deleted(1, "1"),
                deleted(2, "2"),
                modified(1, "3", "X"),
                modified(3, "5", "X"),
            ],
            &["L1: - 1", "L2: - 2", "L1: ~ X", "L3: ~ X"],
        ),
        (
            &["1d\n2,4c\\\nX\\\nY\n", "1d\n2~9,4c\\\nX\\\nY\n"],
            "1\ndup\ndup\ndup\n5\n",
            "X\nY\n5\n",
            vec![
                deleted(1, "1"),
                deleted(2, "dup"),
                deleted(3, "dup"),
                modified(1, "dup", "X"),
                row(2, "added", "Y", None),
            ],
            &["L1: - 1", "L2: - dup", "L3: - dup", "L1: ~ X", "L2: + Y"],
        ),
        (
            &[r"1,9c\X", r"1~9,9c\X"],
            four,
            "",
            vec![
                deleted(1, "1"),
                deleted(2, "2"),
                deleted(3, "3"),
                deleted(4, "4"),
            ],
            &["L1: - 1", "L2: - 2", "L3: - 3", "L4: - 4"],
        ),
        (&[r"1c\1", r"1,1c\1", r"1~9,1c\1"], four, four, vec![], &[]),
    ] {
        for &script in scripts {
            let scratch = tempdir().unwrap();
            let dir = scratch.path();
            fs::write(dir.join("script.sed"), script).unwrap();
            for dialect in [Dialect::Bre, Dialect::Ere] {
                if std::env::var_os("SEDX_REQUIRE_GNU_SED").is_some() {
                    let program = std::env::var_os("SEDX_GNU_SED").unwrap_or_else(|| "sed".into());
                    let gnu = run(
                        Command::new(program)
                            .args(dialect.gnu_flag())
                            .args(["-f", "script.sed"]),
                        dir,
                        "C",
                        input.as_bytes(),
                    )
                    .unwrap();
                    assert!(
                        gnu.status.success() && gnu.stderr.is_empty(),
                        "{script:?}: {gnu:?}"
                    );
                    assert_eq!(gnu.stdout, rewritten.as_bytes(), "{script:?}");
                }
                for mode in ["--streaming", "--no-streaming"] {
                    for context in ["--no-context", "--context=1"] {
                        let file = dir.join("input");
                        for (format, preview, answer) in [
                            ("--json", true, &b""[..]),
                            ("--json", false, &b""[..]),
                            ("--interactive", true, &b""[..]),
                            ("--interactive", false, &b"y\n"[..]),
                        ] {
                            fs::write(&file, input).unwrap();
                            let mut args =
                                vec![dialect.sedx_flag(), mode, context, "-f", "script.sed"];
                            if preview {
                                args.push("--dry-run");
                            } else if format == "--json" {
                                args.extend(["--force", "--no-backup"]);
                            }
                            if format == "--json" || !preview {
                                args.push(format);
                            }
                            args.push("input");
                            let report = contract_command_with_input(dir, &args, answer);
                            let label = (script, &args);
                            if format == "--json" {
                                let report: Value = serde_json::from_slice(&report.stdout).unwrap();
                                let file = &report["files"][0];
                                assert_eq!(
                                    file["is_streaming"],
                                    mode == "--streaming",
                                    "{label:?}"
                                );
                                let changes: Vec<_> = file["changes"]
                                    .as_array()
                                    .unwrap()
                                    .iter()
                                    .filter(|change| change["change_type"] != "unchanged")
                                    .collect();
                                assert_eq!(
                                    changes,
                                    expected.iter().collect::<Vec<_>>(),
                                    "{label:?}"
                                );
                            } else {
                                let text = String::from_utf8(report.stdout).unwrap();
                                let changes: Vec<_> = text
                                    .lines()
                                    .filter(|line| {
                                        line.split_once(": ").is_some_and(|(number, content)| {
                                            number
                                                .strip_prefix('L')
                                                .is_some_and(|n| n.parse::<usize>().is_ok())
                                                && content.starts_with(['-', '+', '~'])
                                        })
                                    })
                                    .collect();
                                assert_eq!(changes, diff, "{label:?}");
                            }
                            let bytes = if preview { input } else { rewritten };
                            assert_eq!(fs::read(&file).unwrap(), bytes.as_bytes(), "{label:?}");
                        }
                    }
                }
            }
        }
    }
}

#[test]
fn stepped_change_reports_output_positions_and_closing_source_content() {
    let cases: Vec<Case> = serde_json::from_str(CORPUS).unwrap();
    for mode in ["--streaming", "--no-streaming"] {
        for (case_id, changed_lines) in [
            ("range-14", &["4"][..]),
            ("range-16", &["1", "2", "3", "4", "5", "6"][..]),
        ] {
            let case = cases.iter().find(|case| case.id == case_id).unwrap();
            let dir = tempdir().unwrap();
            let dir = dir.path();
            let input = dir.join("input");
            fs::write(&input, &case.input.0).unwrap();
            let args = [
                mode,
                "--json",
                "--no-context",
                "-B",
                "-e",
                &case.gnu_script,
                "input",
            ];
            let preview = contract_command(dir, &[&["--dry-run"][..], &args].concat());
            assert_eq!(fs::read(&input).unwrap(), case.input.0);
            let backups = dir.join("state/.sedx/backups");
            assert!(!backups.exists());

            let applied = contract_command(dir, &args);
            let doc: Value = serde_json::from_slice(&applied.stdout).unwrap();
            assert_eq!(
                serde_json::from_slice::<Value>(&preview.stdout).unwrap(),
                doc
            );
            let report = &doc["files"][0];
            assert_eq!(report["is_streaming"], mode == "--streaming");
            assert_eq!(report["printed_lines"], json!([]));
            let changes = report["changes"].as_array().unwrap();
            assert_eq!(changes.len(), 6);
            let mut output_number = 0;
            for (index, change) in changes.iter().enumerate() {
                let number = index + 1;
                let original = number.to_string();
                let expected = if changed_lines.contains(&original.as_str()) {
                    output_number += 1;
                    json!({"line_number": output_number, "change_type": "modified", "content": "X", "old_content": original})
                } else {
                    json!({"line_number": number, "change_type": "deleted", "content": original, "old_content": null})
                };
                assert_eq!(*change, expected, "{mode} {case_id}");
            }
            assert_eq!(fs::read(&input).unwrap(), case.file.0);

            let operations: Vec<_> = fs::read_dir(backups)
                .unwrap()
                .map(Result::unwrap)
                .filter(|entry| entry.path().is_dir())
                .collect();
            assert_eq!(operations.len(), 1);
            let metadata: Value = serde_json::from_slice(
                &fs::read(operations[0].path().join("operation.json")).unwrap(),
            )
            .unwrap();
            contract_command(dir, &["rollback", metadata["id"].as_str().unwrap()]);
            assert_eq!(fs::read(&input).unwrap(), case.input.0);
        }
    }
}

#[test]
fn branch_to_a_nested_label_visits_the_inner_range_only() {
    // At line 1 the jump enters the group below its address check. The
    // equal numeric endpoints close on that visit and stay closed at line 4.
    let script = "1b inside;4{:inside;1,1p;}";
    let input = b"1\n2\n3\n4\n5\n6\n";
    let dir = tempdir().unwrap();
    let dir = dir.path();
    let output = contract_command_with_input(dir, &["-B", "-n", "-e", script], input);
    assert_eq!(output.stdout, b"1\n");
    for flag in ["--no-streaming", "--streaming"] {
        fs::write(dir.join("input"), input).unwrap();
        let output = contract_command(
            dir,
            &[
                flag,
                "-B",
                "-n",
                "--force",
                "--no-backup",
                "--json",
                "-e",
                script,
                "input",
            ],
        );
        let doc: Value = serde_json::from_slice(&output.stdout).unwrap();
        assert_eq!(doc["files"][0]["is_streaming"], false);
        assert_eq!(doc["files"][0]["printed_lines"], json!(["1"]));
        assert_eq!(fs::read(dir.join("input")).unwrap(), b"1\n");
    }
}

#[test]
fn ranged_file_write_and_read_have_one_effect_per_selected_visit() {
    let input = b"1\n2\n3\n4\n5\n6\n";
    let written = b"1\n2\n3\n4\n5\n";
    let expected = [input.as_slice(), b"queued\n"].concat();
    let script = "1~2,4{w side\n};6r queued";
    let dir = tempdir().unwrap();
    let dir = dir.path();
    let side = dir.join("side");
    fs::write(dir.join("queued"), b"queued\n").unwrap();

    fs::write(&side, b"").unwrap();
    let output = contract_command_with_input(dir, &["-B", "-e", script], input);
    assert_eq!(output.stdout, expected);
    assert_eq!(fs::read(&side).unwrap(), written);

    for flag in ["--no-streaming", "--streaming"] {
        fs::write(dir.join("input"), input).unwrap();
        fs::write(&side, b"").unwrap();
        let output = contract_command(
            dir,
            &[
                flag,
                "-B",
                "--force",
                "--no-backup",
                "--json",
                "-e",
                script,
                "input",
            ],
        );
        let doc: Value = serde_json::from_slice(&output.stdout).unwrap();
        assert_eq!(doc["files"][0]["is_streaming"], false);
        assert_eq!(fs::read(dir.join("input")).unwrap(), expected);
        assert_eq!(fs::read(&side).unwrap(), written);
        let read_back = contract_command_with_input(dir, &["-B", "-e", "0r side"], b"end\n");
        assert_eq!(read_back.stdout, [written.as_slice(), b"end\n"].concat());
    }
}

#[test]
fn side_reads_observe_buffered_script_outputs() {
    let dir = tempdir().unwrap();
    let dir = dir.path();
    let input = b"1\n2\n3\n";
    for address in ["1", "1,2"] {
        let written = if address == "1" {
            &input[..2]
        } else {
            &input[..4]
        };
        for write in ["w", "W"] {
            for read in ["r", "R"] {
                for read_path in ["side", "other"] {
                    let write_command = format!("{address}{write} side");
                    let read_command = format!("{address}{read} {read_path}");
                    let script = ["-e", &write_command, "-e", &read_command];
                    let expected = match (read_path, read, address) {
                        ("side", _, _) => input.as_slice(),
                        (_, _, "1") => b"1\nold\n2\n3\n",
                        (_, "r", _) => b"1\nold\n2\nold\n3\n",
                        _ => b"1\nold\n2\n3\n",
                    };
                    let preview_additions = if address == "1" || read == "R" { 1 } else { 2 };

                    for dialect in ["-B", "-E"] {
                        let reset = || {
                            for file in ["side", "other"] {
                                fs::write(dir.join(file), b"old\n").unwrap();
                            }
                            fs::write(dir.join("input"), input).unwrap();
                        };

                        reset();
                        check_gnu_side_effect_script(dir, dialect, &script, input, expected);
                        reset();
                        let args = [&[dialect][..], &script].concat();
                        assert_eq!(
                            contract_command_with_input(dir, &args, input).stdout,
                            expected
                        );
                        assert_eq!(fs::read(dir.join("side")).unwrap(), written);

                        for mode in ["--streaming", "--no-streaming"] {
                            let args =
                                [&args[..], &[mode, "--json", "--force", "--no-backup"]].concat();
                            reset();
                            let output = contract_command(dir, &[&args[..], &["input"]].concat());
                            let json: Value = serde_json::from_slice(&output.stdout).unwrap();
                            assert_eq!(json["files"][0]["is_streaming"], false);
                            assert_eq!(
                                json["files"][0]["summary"]["added"],
                                if read_path == "side" {
                                    0
                                } else {
                                    preview_additions
                                }
                            );
                            assert_eq!(fs::read(dir.join("input")).unwrap(), expected);
                            assert_eq!(fs::read(dir.join("side")).unwrap(), written);

                            reset();
                            let output = contract_command(
                                dir,
                                &[&args[..], &["--dry-run", "input"]].concat(),
                            );
                            let json: Value = serde_json::from_slice(&output.stdout).unwrap();
                            assert_eq!(json["files"][0]["is_streaming"], false);
                            let changes = json["files"][0]["changes"].as_array().unwrap();
                            assert_eq!(changes.len(), preview_additions);
                            assert!(changes.iter().all(|change| change["content"] == "old"));
                            assert_eq!(fs::read(dir.join("input")).unwrap(), input);
                            assert_eq!(fs::read(dir.join("side")).unwrap(), b"old\n");
                        }
                    }
                }
            }
        }
    }
}

#[cfg(target_os = "linux")]
#[test]
fn file_json_respects_side_output_read_access_and_source_order() -> anyhow::Result<()> {
    use std::os::unix::{fs::PermissionsExt, process::CommandExt};

    if std::env::var_os("SEDX_REQUIRE_GNU_SED").is_none() {
        return Ok(());
    }
    let gnu = std::env::var_os("SEDX_GNU_SED").unwrap_or_else(|| "sed".into());

    for dialect in [Dialect::Bre, Dialect::Ere] {
        for mode in ["--streaming", "--no-streaming"] {
            for (mask, existing_mode) in [
                (0o0400, None),
                (0o0600, None),
                (0o0200, Some(0o200)),
                (0o0400, Some(0o200)),
                (0o0600, Some(0o200)),
                (0o0077, None),
                (0o0077, Some(0o600)),
                (0o0077, Some(0o200)),
            ] {
                for size in [1, 4096] {
                    for writer in ["w side", "W side", "s/a/a/w side"] {
                        for reader in ["r side", "R side"] {
                            for read_first in [false, true] {
                                let mut parts = [writer, reader];
                                if read_first {
                                    parts.swap(0, 1);
                                }
                                let script = ["-e", parts[0], "-e", parts[1], "f"];
                                let input = [vec![b'a'; size], vec![b'\n']].concat();
                                let temp = tempdir()?;
                                let run_side =
                                    |program: &Path,
                                     flags: &[&str],
                                     directory: &str|
                                     -> anyhow::Result<_> {
                                        let root = temp.path().join(directory);
                                        fs::create_dir(&root)?;
                                        fs::write(root.join("f"), &input)?;
                                        let side = root.join("side");
                                        if let Some(permissions) = existing_mode {
                                            fs::write(&side, b"old\n")?;
                                            fs::set_permissions(
                                                &side,
                                                fs::Permissions::from_mode(permissions),
                                            )?;
                                        }
                                        let mut child = std::process::Command::new(program);
                                        child
                                            .env("SEDX_HOME", root.join("home"))
                                            .env("TMPDIR", &root)
                                            .args(flags)
                                            .args(script);
                                        // SAFETY: umask only changes the forked child.
                                        unsafe {
                                            child.pre_exec(move || {
                                                libc::umask(mask);
                                                Ok(())
                                            });
                                        }
                                        let output =
                                            run(&mut Command::from_std(child), &root, "C", b"")?;
                                        assert_eq!(
                                            output.status.code(),
                                            Some(0),
                                            "{program:?} {script:?} {mask:04o} {existing_mode:?} {size}: {output:?}"
                                        );
                                        assert!(output.stderr.is_empty(), "{output:?}");
                                        let permissions =
                                            fs::metadata(&side)?.permissions().mode() & 0o777;
                                        fs::set_permissions(
                                            &side,
                                            fs::Permissions::from_mode(0o600),
                                        )?;
                                        assert!(!fs::read_dir(&root)?.any(|entry| {
                                            entry
                                                .unwrap()
                                                .file_name()
                                                .to_string_lossy()
                                                .starts_with(".sedx-")
                                        }));
                                        Ok((
                                            output.stdout,
                                            fs::read(root.join("f"))?,
                                            fs::read(side)?,
                                            permissions,
                                        ))
                                    };
                                let mut gnu_flags: Vec<_> =
                                    dialect.gnu_flag().into_iter().collect();
                                gnu_flags.push("-i");
                                let (stdout, expected, reference_side, reference_mode) =
                                    run_side(Path::new(&gnu), &gnu_flags, "gnu")?;
                                assert!(stdout.is_empty());
                                let (stdout, actual, side, permissions) = run_side(
                                    Path::new(env!("CARGO_BIN_EXE_sedx")),
                                    &[dialect.sedx_flag(), mode, "--json"],
                                    "sedx",
                                )?;
                                let report: Value = serde_json::from_slice(&stdout)?;
                                assert_eq!(report["expression"], parts.join("\n"));
                                assert_eq!(report["files"].as_array().unwrap().len(), 1);
                                assert!(
                                    actual == expected,
                                    "{script:?} {mask:04o} {existing_mode:?} {size}: input length {} vs {}",
                                    actual.len(),
                                    expected.len()
                                );
                                assert_eq!(reference_side, input);
                                assert_eq!(side, input);
                                assert_eq!(permissions, reference_mode);
                            }
                        }
                    }
                }
            }
        }
    }
    Ok(())
}

#[test]
fn side_write_buffer_survives_between_file_operands() {
    let dir = tempdir().unwrap();
    let dir = dir.path();
    let script = ["-e", "1w side", "-e", "1,2r side", "-e", "1R side"];
    let first = b"1\n2\n";
    let second = b"3\n4\n";
    let expected_side = b"1\n3\n";
    let reset = || {
        fs::write(dir.join("first"), first).unwrap();
        fs::write(dir.join("second"), second).unwrap();
        fs::write(dir.join("side"), b"old\n").unwrap();
    };

    for dialect in ["-B", "-E"] {
        reset();
        let gnu_args = [&["-s"][..], &script, &["first", "second"]].concat();
        check_gnu_side_effect_script(
            dir,
            dialect,
            &gnu_args,
            b"",
            &[first.as_slice(), second].concat(),
        );
        for mode in ["--streaming", "--no-streaming"] {
            reset();
            let args = [
                &[dialect, mode, "--json"][..],
                &script,
                &["first", "second"],
            ]
            .concat();
            let output = contract_command(dir, &args);
            let doc: Value = serde_json::from_slice(&output.stdout).unwrap();
            let files = doc["files"].as_array().unwrap();
            assert_eq!(files.len(), 2);
            for file in files {
                assert_eq!(file["is_streaming"], false);
                assert_eq!(file["changes"], json!([]));
            }
            assert_eq!(fs::read(dir.join("first")).unwrap(), first);
            assert_eq!(fs::read(dir.join("second")).unwrap(), second);
            assert_eq!(fs::read(dir.join("side")).unwrap(), expected_side);
        }
    }
}

#[cfg(unix)]
#[test]
fn side_reads_respect_stdio_boundaries_and_read_timing() {
    if std::env::var_os("SEDX_REQUIRE_GNU_SED").is_none() {
        return;
    }
    let sed = std::env::var_os("SEDX_GNU_SED").unwrap_or_else(|| "sed".into());
    let dir = tempdir().unwrap();
    let dir = dir.path();
    let side = dir.join("side");
    let mut input = b"short\n".to_vec();
    input.extend(vec![b'x'; 65_541]);
    input.extend_from_slice(b"\nlast\n");

    for script in [
        ["-e", "1,3r side", "-e", "2w side"],
        ["-e", "1,3R side", "-e", "2W side"],
        ["-e", "2R side", "-e", "2w side"],
        ["-e", "2w side", "-e", "2R side"],
        ["-e", "2r side", "-e", "2w side\n2n"],
        ["-e", "2w side", "-e", "2r side\n2Q"],
    ] {
        for initially_exists in [false, true] {
            let reset = || {
                if side.exists() {
                    fs::remove_file(&side).unwrap();
                }
                if initially_exists {
                    fs::write(&side, b"old\n").unwrap();
                }
            };
            for dialect in ["-B", "-E"] {
                reset();
                let mut reference = Command::new(&sed);
                reference
                    .args((dialect == "-E").then_some("-E"))
                    .args(script);
                let reference = run(&mut reference, dir, "C", &input).unwrap();
                assert!(
                    reference.status.success(),
                    "{script:?}: {:?}",
                    reference.stderr
                );
                let written = fs::read(&side).ok();

                reset();
                let args = [&[dialect][..], &script].concat();
                let actual = contract_command_with_input(dir, &args, &input);
                assert!(
                    actual.stdout == reference.stdout,
                    "{script:?}, initially_exists={initially_exists}, {dialect}. Expected {} bytes, got {}",
                    reference.stdout.len(),
                    actual.stdout.len()
                );
                assert_eq!(fs::read(&side).ok(), written, "{script:?}");
            }
        }
    }
}

#[test]
fn explicit_equal_numeric_range_closes_before_branch_reentry() {
    // At the second visit to the print command, the input line number is
    // still 1 and the pattern space has changed to ONE.
    let dir = tempdir().unwrap();
    for (script, expected) in [
        (":again;1,1p;/^1$/{s/1/ONE/;b again;}", &b"1\n"[..]),
        (":again;1p;/^1$/{s/1/ONE/;b again;}", &b"1\nONE\n"[..]),
    ] {
        let output =
            contract_command_with_input(dir.path(), &["-B", "-n", "-e", script], b"1\n2\n");
        assert_eq!(output.stdout, expected, "{script}");
    }
}

#[test]
fn open_range_resets_between_file_operands() {
    let script = "/OPEN/,/CLOSE/c\\X";
    let first = b"before\nOPEN\nitem\n";
    let second = b"outside\nOPEN\nitem\nCLOSE\n";
    for mode in ["--streaming", "--no-streaming"] {
        let dir = tempdir().unwrap();
        let dir = dir.path();
        fs::write(dir.join("first"), first).unwrap();
        fs::write(dir.join("second"), second).unwrap();

        let output = contract_command(
            dir,
            &[
                mode,
                "-B",
                "--force",
                "--no-backup",
                "--json",
                "-e",
                script,
                "first",
                "second",
            ],
        );
        let doc: Value = serde_json::from_slice(&output.stdout).unwrap();
        for file in doc["files"].as_array().unwrap() {
            assert_eq!(file["is_streaming"], mode == "--streaming");
            assert_eq!(file["printed_lines"], json!([]));
        }
        assert_eq!(fs::read(dir.join("first")).unwrap(), b"before\n");
        assert_eq!(fs::read(dir.join("second")).unwrap(), b"outside\nX\n");
    }
}

#[test]
fn shared_script_keeps_hold_space_and_branches_local_to_each_file() {
    // GNU sed 4.10, LC_ALL=C, sed -i -e SCRIPT first empty last.
    // Save "seed" only on line 1. On line 2, read the hold space and
    // replace an empty value with EMPTY or a saved seed with HELD.
    let scripts = [
        ("1{/^seed$/h;};2{g;s/^$/EMPTY/;s/seed/HELD/;}", true),
        (
            "1{/^seed$/h;};2{g;s/^$/EMPTY/;t done;s/.*/HELD/;:done;}",
            false,
        ),
    ];
    let fixtures: [(&str, &[u8], &[u8]); 3] = [
        ("first", b"seed\nitem\n", b"seed\nHELD\n"),
        ("empty", b"", b""),
        ("last", b"other\nitem\nend", b"other\nEMPTY\nend"),
    ];
    for (script, supports_streaming) in scripts {
        for mode in [None, Some("--streaming"), Some("--no-streaming")] {
            for jobs in [&[][..], &["--jobs", "1"][..], &["--jobs", "4"][..]] {
                let dir = tempdir().unwrap();
                for (file, input, _) in fixtures {
                    fs::write(dir.path().join(file), input).unwrap();
                }
                let args: Vec<_> = ["-B", "--force", "--no-backup", "--json"]
                    .into_iter()
                    .chain(mode)
                    .chain(jobs.iter().copied())
                    .chain(["-e", script, "first", "empty", "last"])
                    .collect();
                let preview =
                    contract_command(dir.path(), &[args.as_slice(), &["--dry-run"]].concat());
                for (file, input, _) in fixtures {
                    assert_eq!(fs::read(dir.path().join(file)).unwrap(), input);
                }
                let applied = contract_command(dir.path(), &args);
                assert_eq!(preview.stdout, applied.stdout, "{args:?}");
                let report: Value = serde_json::from_slice(&applied.stdout).unwrap();
                let reports = report["files"].as_array().unwrap();
                assert_eq!(reports.len(), fixtures.len(), "{args:?}");
                for (report, (file, _, expected)) in reports.iter().zip(fixtures) {
                    assert!(
                        Path::new(report["path"].as_str().unwrap()).ends_with(file),
                        "{args:?}"
                    );
                    if !supports_streaming || mode.is_some() {
                        assert_eq!(
                            report["is_streaming"],
                            supports_streaming && mode == Some("--streaming"),
                            "{args:?}"
                        );
                    }
                    assert_eq!(
                        fs::read(dir.path().join(file)).unwrap(),
                        expected,
                        "{args:?}"
                    );
                }
            }
        }
    }
}

#[test]
fn addressed_side_reads_keep_raw_bytes_and_defer_read_line() {
    let dir = tempdir().unwrap();
    let dir = dir.path();
    let cases = [
        (&["-e", "0r side"][..], &b"S"[..], &b"S1\n2\n3\n"[..]),
        (&["-e", "0r side"], b"S\r\nT\n", b"S\r\nT\n1\n2\n3\n"),
        (&["-e", "1R side", "-e", "d"], b"A\nB", b"A\n"),
        (&["-e", "1,3R side", "-e", "d"], b"A\r\nB", b"A\r\nB"),
        (
            &["-n", "-e", "1,2R side", "-e", "p"],
            b"A\r\nB",
            b"1\nA\r\n2\nB3\n",
        ),
        (
            &["-e", "1,2R side", "-e", "1,2R side", "-e", "d"],
            b"A\nB\n",
            b"A\nB\n",
        ),
    ];
    let input = b"1\n2\n3\n";
    for (args, side, expected) in cases {
        fs::write(dir.join("side"), side).unwrap();
        for dialect in ["-B", "-E"] {
            check_gnu_side_effect_script(dir, dialect, args, input, expected);
            let script = [vec![dialect], args.to_vec()].concat();
            assert_eq!(
                contract_command_with_input(dir, &script, input).stdout,
                expected,
                "{script:?}"
            );
            for mode in ["--streaming", "--no-streaming"] {
                fs::write(dir.join("input"), input).unwrap();
                let command = [
                    script.clone(),
                    vec![mode, "--force", "--no-backup", "--json", "input"],
                ]
                .concat();
                let output = contract_command(dir, &command);
                let doc: Value = serde_json::from_slice(&output.stdout).unwrap();
                assert_eq!(doc["files"][0]["is_streaming"], false);
                if args.starts_with(&["-n"]) {
                    assert_eq!(doc["files"][0]["printed_lines"], json!(["1", "2", "3"]));
                }
                assert_eq!(
                    fs::read(dir.join("input")).unwrap(),
                    expected,
                    "{command:?}"
                );
                assert_eq!(fs::read(dir.join("side")).unwrap(), side);
            }
        }
    }
}

#[test]
#[cfg(unix)]
fn unreadable_r_source_preserves_edits_and_prior_output() {
    use std::os::unix::fs::PermissionsExt;

    let dir = tempdir().unwrap();
    let dir = dir.path();
    let side = dir.join("side");
    fs::write(&side, b"A\n").unwrap();
    fs::set_permissions(&side, fs::Permissions::from_mode(0o000)).unwrap();
    match File::open(&side) {
        Ok(_) => {
            eprintln!("Skipping: this runner can read mode-000 files");
            return;
        }
        Err(error) => assert_eq!(error.kind(), std::io::ErrorKind::PermissionDenied),
    }

    let input = b"1\n2\n3\n";
    let expected = b"X\n2\n3\n";
    let expected_stdout = b"X\nX\n2\n3\n";
    let output_path = dir.join("out");
    let input_path = dir.join("input");
    let changes = json!([{
        "line_number": 1, "change_type": "modified", "old_content": "1", "content": "X"
    }]);
    for dialect in ["-B", "-E"] {
        for read in [
            &["-e", "r side"][..],
            &["-e", "1r side"],
            &["-e", "0r side"],
            &["-e", "4r side"],
            &["-e", "4,5r side"],
            &["-e", "4{r side\n}"],
            &["-e", "b end", "-e", "r side", "-e", ":end"],
            &["-e", "4R side"],
            &["-e", "4,5R side"],
            &["-e", "4{R side\n}"],
            &["-e", "b end", "-e", "R side", "-e", ":end"],
            &["-e", "1R side"],
        ] {
            let script = [&["-e", "s/1/X/", "-e", "1w out", "-e", "1p"][..], read].concat();
            fs::write(&output_path, b"old\n").unwrap();
            check_gnu_side_effect_script(dir, dialect, &script, input, expected_stdout);
            if std::env::var_os("SEDX_REQUIRE_GNU_SED").is_some() {
                assert_eq!(fs::read(&output_path).unwrap(), b"X\n");
            }

            let args = [&[dialect][..], &script].concat();
            fs::write(&output_path, b"old\n").unwrap();
            let result = contract_command_with_input(dir, &args, input);
            assert_eq!(result.stdout, expected_stdout, "{args:?}");
            assert_eq!(fs::read(&output_path).unwrap(), b"X\n", "{args:?}");

            for mode in ["--streaming", "--no-streaming"] {
                for preview in [true, false] {
                    fs::write(&input_path, input).unwrap();
                    fs::write(&output_path, b"old\n").unwrap();
                    let mut args = args.clone();
                    args.extend([mode, "--force", "--no-backup", "--json"]);
                    args.extend(preview.then_some("--dry-run"));
                    args.push("input");
                    let result = contract_command(dir, &args);
                    let doc: Value = serde_json::from_slice(&result.stdout).unwrap();
                    assert_eq!(doc["files"][0]["changes"], changes, "{args:?}");
                    assert_eq!(doc["files"][0]["printed_lines"], json!(["X"]), "{args:?}");
                    assert_eq!(doc["files"][0]["is_streaming"], false, "{args:?}");
                    assert_eq!(
                        fs::read(&input_path).unwrap(),
                        if preview { input } else { expected },
                        "{args:?}"
                    );
                    assert_eq!(
                        fs::read(&output_path).unwrap(),
                        if preview { &b"old\n"[..] } else { &b"X\n"[..] },
                        "{args:?}"
                    );
                }
            }
        }
    }
}

#[test]
fn ranged_side_writes_prepare_once_even_when_no_line_is_selected() {
    let dir = tempdir().unwrap();
    let dir = dir.path();
    let side = dir.join("side");
    let input = b"1\r\n2";
    for dialect in ["-B", "-E"] {
        for command in ["4,5w side", "4,5W side"] {
            for mode in ["stdin", "--streaming", "--no-streaming"] {
                for exists in [false, true] {
                    if exists {
                        fs::write(&side, b"KEEP").unwrap();
                    }
                    fs::write(dir.join("input"), input).unwrap();
                    let mut args = vec![dialect, "-e", command];
                    if mode != "stdin" {
                        args.extend([mode, "--force", "--no-backup", "--json", "input"]);
                    }
                    let mut preview = args.clone();
                    preview.push("--dry-run");
                    contract_command_with_input(dir, &preview, input);
                    assert_eq!(fs::read(&side).ok(), exists.then(|| b"KEEP".to_vec()));
                    contract_command_with_input(dir, &args, input);
                    assert_eq!(fs::read(&side).unwrap(), b"");
                    assert_eq!(fs::read(dir.join("input")).unwrap(), input);
                    fs::remove_file(&side).unwrap();
                }
            }
        }

        for mode in ["--streaming", "--no-streaming"] {
            fs::write(dir.join("a"), input).unwrap();
            fs::write(dir.join("b"), b"3\n4\n").unwrap();
            contract_command(
                dir,
                &[
                    dialect,
                    mode,
                    "--force",
                    "--no-backup",
                    "--json",
                    "-e",
                    "1,2w side",
                    "-e",
                    "1,2W side",
                    "a",
                    "b",
                ],
            );
            assert_eq!(fs::read(&side).unwrap(), b"1\r\n1\r\n2\n2\n3\n3\n4\n4\n");
        }
        fs::remove_file(&side).unwrap();
        let output = contract_command_with_input(
            dir,
            &[dialect, "-e", "1N", "-e", "1,2W side;d"],
            b"1\r\n2",
        );
        assert_eq!(output.stdout, b"1\r\n2");
        assert_eq!(fs::read(dir.join("side;d")).unwrap(), b"1\r\n");
    }
}

#[test]
fn comments_after_group_closes_match_gnu_sed() {
    let dir = tempdir().unwrap();
    let dir = dir.path();
    let input = b"a\n";
    let file = dir.join("input");
    let state = dir.join("state");
    let gnu = std::env::var_os("SEDX_GNU_SED").unwrap_or_else(|| "sed".into());
    let live = std::env::var_os("SEDX_REQUIRE_GNU_SED").is_some();
    if live {
        probe_gnu(Path::new(&gnu)).unwrap();
    }

    for (script, expected) in [
        ("{s/a/b/}#x\ns/b/c/", Some("c\n")),
        ("{s/a/b/} #x\ns/b/c/", Some("c\n")),
        ("{s/a/b/}\t#x\ns/b/c/", Some("c\n")),
        ("{{s/a/b/}#x\ns/b/c/}", Some("c\n")),
        ("{s/a/b/}#x; s/b/c/", Some("b\n")),
        ("{s/a/b/}p", None),
        ("{s/a/b/} junk", None),
    ] {
        fs::write(dir.join("script.sed"), script).unwrap();
        let status = i32::from(expected.is_none());
        for dialect in [Dialect::Bre, Dialect::Ere] {
            for args in [["-e", script], ["-f", "script.sed"]] {
                if live {
                    let output = run(
                        Command::new(&gnu)
                            .args(dialect.gnu_flag())
                            .arg("--sandbox")
                            .args(args),
                        dir,
                        "C",
                        input,
                    )
                    .unwrap();
                    assert_eq!(
                        output.status.code(),
                        Some(status),
                        "{args:?} {script:?}: {output:?}"
                    );
                    assert_eq!(output.stdout, expected.unwrap_or_default().as_bytes());
                    assert_eq!(output.stderr.is_empty(), expected.is_some());
                }

                for mode in MODES {
                    let context = format!("{script:?}, {args:?}, {dialect:?}, {mode:?}");
                    let mut cmd = common::sedx_isolated(&state);
                    cmd.arg(dialect.sedx_flag()).args(args);
                    let stdin = if let Some(flag) = mode.flag() {
                        fs::write(&file, input).unwrap();
                        cmd.args([flag, "--force", "--no-backup", "--json", "input"]);
                        &[][..]
                    } else {
                        input.as_slice()
                    };
                    let output = run(&mut cmd, dir, "C", stdin).unwrap();
                    assert_eq!(output.status.code(), Some(status), "{context}: {output:?}");
                    if let Some(expected) = expected {
                        assert!(output.stderr.is_empty(), "{context}: {output:?}");
                        if let Some(flag) = mode.flag() {
                            let report: Value = serde_json::from_slice(&output.stdout).unwrap();
                            assert_eq!(report["files"].as_array().unwrap().len(), 1, "{context}");
                            assert_eq!(
                                report["files"][0]["is_streaming"],
                                flag == "--streaming",
                                "{context}"
                            );
                            assert_eq!(report["files"][0]["printed_lines"], json!([]), "{context}");
                            assert_eq!(fs::read(&file).unwrap(), expected.as_bytes(), "{context}");
                        } else {
                            assert_eq!(output.stdout, expected.as_bytes(), "{context}");
                        }
                    } else {
                        assert_startup_stdout(&output, mode, script);
                        assert!(
                            String::from_utf8_lossy(&output.stderr)
                                .contains("unexpected trailing content after group command"),
                            "{context}: {output:?}"
                        );
                        if mode.flag().is_some() {
                            assert_eq!(fs::read(&file).unwrap(), input, "{context}");
                        }
                    }
                }
            }
        }
    }
}

#[test]
fn script_sources_execute_in_argument_order() {
    let dir = tempdir().unwrap();
    let dir = dir.path();
    let input = b"X\n";
    for (name, script) in [
        ("one.sed", "s/X/Y/\n"),
        ("two.sed", "s/Y/Z/\n"),
        ("four.sed", "s/Q/R/"),
        ("repeat.sed", "s/X/XX/"),
        ("empty.sed", ""),
        ("comment.sed", "# no final newline"),
    ] {
        fs::write(dir.join(name), script).unwrap();
    }

    let cases: &[(&[&str], &str)] = &[
        (&["-e", "s/X/Y/", "-f", "two.sed"], "Z"),
        (&["-f", "one.sed", "-e", "s/Y/Z/"], "Z"),
        (&["-e", "s/X/Y/", "-e", "s/Y/Z/"], "Z"),
        (&["-f", "one.sed", "-f", "two.sed"], "Z"),
        (&["-f", "two.sed", "-e", "s/X/Y/"], "Y"),
        (&["-f", "two.sed", "-f", "one.sed"], "Y"),
        (
            &[
                "-e", "s/X/Y/", "-f", "two.sed", "-e", "s/Z/Q/", "-f", "four.sed",
            ],
            "R",
        ),
        (&["-f", "repeat.sed", "-f", "repeat.sed"], "XXX"),
        (&["--expression=s/X/Y/", "--file=two.sed"], "Z"),
        (&["-e", "s/X/Y/", "-ftwo.sed"], "Z"),
        (
            &[
                "-e",
                "s/X/Y/",
                "-e",
                "",
                "-f",
                "empty.sed",
                "-f",
                "comment.sed",
                "-f",
                "two.sed",
            ],
            "Z",
        ),
        (&["-f", "comment.sed", "-f", "empty.sed"], "X"),
        (&["-f", "four.sed", "-e", "s/X/Q/"], "Q"),
        (&["-e", "s/X/Q/", "-f", "four.sed", "-e", "s/R/Z/"], "Z"),
        (&["-e", "s/X/Y/"], "Y"),
        (&["-f", "one.sed"], "Y"),
        (&["s/X/Y/"], "Y"),
    ];

    for dialect in ["-B", "-E"] {
        for &(sources, expected) in cases {
            let expected_bytes = format!("{expected}\n");
            let expected_bytes = expected_bytes.as_bytes();
            check_gnu_side_effect_script(dir, dialect, sources, input, expected_bytes);
            let args = [&[dialect], sources].concat();
            assert_eq!(
                contract_command_with_input(dir, &args, input).stdout,
                expected_bytes,
                "{args:?}"
            );
            for mode in ["--streaming", "--no-streaming"] {
                let path = dir.join("input");
                fs::write(&path, input).unwrap();
                let flags = [mode, "--force", "--no-backup", "--json"];
                if expected != "X" {
                    let preview = contract_command(
                        dir,
                        &[&flags[..], &["--dry-run"], &args, &["input"]].concat(),
                    );
                    let report: Value = serde_json::from_slice(&preview.stdout).unwrap();
                    let file = &report["files"][0];
                    assert_eq!(file["is_streaming"], mode == "--streaming", "{args:?}");
                    assert_eq!(file["changes"][0]["content"], expected, "{args:?}");
                    assert_eq!(fs::read(&path).unwrap(), input, "{args:?}");
                }
                contract_command(dir, &[&flags[..], &args, &["input"]].concat());
                assert_eq!(fs::read(&path).unwrap(), expected_bytes, "{args:?}");
            }
        }
    }
}

#[test]
fn incomplete_delimited_fields_stop_at_script_source_boundary() {
    let dir = tempdir().unwrap();
    let dir = dir.path();
    let input = b"X\n";
    let path = dir.join("input");
    for (first, second) in [
        ("s/X/A\\", "B/"),
        ("s|X|A\\", "B|"),
        ("{s/X/A\\", "B/}"),
        ("s/X\\", "B/A/"),
        ("/X\\", "B/d"),
        ("\\|X\\", "B|d"),
        ("1,/X\\", "B/d"),
        ("y/XB/A\\", "/"),
    ] {
        fs::write(dir.join("first.sed"), first).unwrap();
        fs::write(dir.join("second.sed"), second).unwrap();
        for sources in [
            ["-e", first, "-e", second],
            ["-e", first, "-f", "second.sed"],
            ["-f", "first.sed", "-e", second],
            ["-f", "first.sed", "-f", "second.sed"],
        ] {
            for dialect in [Dialect::Bre, Dialect::Ere] {
                for mode in MODES {
                    fs::write(&path, input).unwrap();
                    if std::env::var_os("SEDX_REQUIRE_GNU_SED").is_some() {
                        let program =
                            std::env::var_os("SEDX_GNU_SED").unwrap_or_else(|| "sed".into());
                        let mut gnu = Command::new(program);
                        gnu.args(dialect.gnu_flag()).args(sources);
                        if mode.flag().is_some() {
                            gnu.arg("input");
                        }
                        let output = run(&mut gnu, dir, "C", input).unwrap();
                        assert_eq!(output.status.code(), Some(1), "{sources:?}: {output:?}");
                        assert!(output.stdout.is_empty(), "{sources:?}: {output:?}");
                        assert_eq!(fs::read(&path).unwrap(), input);
                    }
                    for preview in [false, true] {
                        if preview && mode.flag().is_none() {
                            continue;
                        }
                        let mut command = common::sedx_isolated(&dir.join("state"));
                        command.arg(dialect.sedx_flag()).args(sources);
                        if let Some(flag) = mode.flag() {
                            command.args([flag, "--force", "--no-backup", "--json", "input"]);
                        }
                        command.args(preview.then_some("--dry-run"));
                        let output = run(&mut command, dir, "C", input).unwrap();
                        let context = (first, second, sources, dialect, mode, preview);
                        assert_eq!(output.status.code(), Some(1), "{context:?}: {output:?}");
                        assert_startup_stdout(&output, mode, &format!("{first}\n{second}"));
                        assert_eq!(fs::read(&path).unwrap(), input, "{context:?}");
                    }
                }
            }
        }
    }
}

#[test]
fn command_arguments_stop_at_script_source_boundary() {
    let input = b"X\n";
    for (first, second, expected, writes_side_file) in [
        (":x\\", "s/X/Y/\n", Some("Y\n"), false),
        (":x\\", "}", None, false),
        ("2b x\\", "s/X/Y/\n:x\\", Some("Y\n"), false),
        ("2t x\\", "s/X/Y/\n:x\\", Some("Y\n"), false),
        ("2T x\\", "s/X/Y/\n:x\\", Some("Y\n"), false),
        ("r r\\", "s/X/Y/\n", Some("Y\nR\n"), false),
        ("R r\\", "s/X/Y/\n", Some("Y\nR\n"), false),
        ("w out\\", "d", Some(""), true),
        ("W out\\", "d", Some(""), true),
        (":x\\\n", "s/X/Y/\n", Some("Y\n"), false),
        ("1,1r r\\", "s/X/Y/\n", Some("Y\nR\n"), false),
    ] {
        let dir = tempdir().unwrap();
        let dir = dir.path();
        let path = dir.join("input");
        let side = dir.join("out\\");
        fs::write(dir.join("r\\"), b"R\n").unwrap();
        fs::write(dir.join("first.sed"), first).unwrap();
        fs::write(dir.join("second.sed"), second).unwrap();

        for sources in [
            ["-e", first, "-e", second],
            ["-e", first, "-f", "second.sed"],
            ["-f", "first.sed", "-e", second],
            ["-f", "first.sed", "-f", "second.sed"],
        ] {
            for dialect in [Dialect::Bre, Dialect::Ere] {
                let status = i32::from(expected.is_none());
                let expected_bytes = expected.unwrap_or_default().as_bytes();
                if std::env::var_os("SEDX_REQUIRE_GNU_SED").is_some() {
                    let program = std::env::var_os("SEDX_GNU_SED").unwrap_or_else(|| "sed".into());
                    let output = run(
                        Command::new(program).args(dialect.gnu_flag()).args(sources),
                        dir,
                        "C",
                        input,
                    )
                    .unwrap();
                    assert_eq!(
                        output.status.code(),
                        Some(status),
                        "{sources:?}: {output:?}"
                    );
                    assert_eq!(output.stdout, expected_bytes, "{sources:?}");
                    assert_eq!(output.stderr.is_empty(), expected.is_some(), "{sources:?}");
                    if writes_side_file {
                        assert_eq!(fs::read(&side).unwrap(), input);
                        fs::remove_file(&side).unwrap();
                    }
                }
                for mode in MODES {
                    for preview in [false, true] {
                        if preview && mode.flag().is_none() {
                            continue;
                        }
                        let context = (first, second, sources, dialect, mode, preview);
                        let mut command = common::sedx_isolated(&dir.join("state"));
                        command.arg(dialect.sedx_flag()).args(sources);
                        if let Some(flag) = mode.flag() {
                            fs::write(&path, input).unwrap();
                            command.args([flag, "--force", "--no-backup", "--json", "input"]);
                        }
                        command.args(preview.then_some("--dry-run"));
                        let output = run(&mut command, dir, "C", input).unwrap();
                        assert_eq!(
                            output.status.code(),
                            Some(status),
                            "{context:?}: {output:?}"
                        );
                        assert_eq!(output.stderr.is_empty(), expected.is_some(), "{context:?}");
                        if expected.is_none() {
                            assert_startup_stdout(&output, mode, &format!("{first}\n{second}"));
                        } else if mode.flag().is_none() {
                            assert_eq!(output.stdout, expected_bytes, "{context:?}");
                        } else {
                            let report: Value = serde_json::from_slice(&output.stdout).unwrap();
                            let file = &report["files"][0];
                            assert_eq!(file["is_streaming"], false, "{context:?}");
                            let expected_changes = if writes_side_file {
                                vec![("deleted", "X")]
                            } else if expected_bytes.ends_with(b"R\n") {
                                vec![("modified", "Y"), ("added", "R")]
                            } else {
                                vec![("modified", "Y")]
                            };
                            let changes: Vec<_> = file["changes"]
                                .as_array()
                                .unwrap()
                                .iter()
                                .map(|change| {
                                    (
                                        change["change_type"].as_str().unwrap(),
                                        change["content"].as_str().unwrap(),
                                    )
                                })
                                .collect();
                            assert_eq!(changes, expected_changes, "{context:?}");
                        }
                        if mode.flag().is_some() {
                            let bytes = if preview || expected.is_none() {
                                input.as_slice()
                            } else {
                                expected_bytes
                            };
                            assert_eq!(fs::read(&path).unwrap(), bytes, "{context:?}");
                        }
                        if writes_side_file && !preview {
                            assert_eq!(fs::read(&side).unwrap(), input, "{context:?}");
                            fs::remove_file(&side).unwrap();
                        }
                        assert!(
                            fs::read_dir(dir).unwrap().all(|entry| {
                                !entry
                                    .unwrap()
                                    .file_name()
                                    .to_string_lossy()
                                    .starts_with("out")
                            }),
                            "{context:?}: unexpected output file"
                        );
                    }
                }
            }
        }
    }
}

#[test]
fn text_commands_distinguish_script_file_eof_from_physical_lf() {
    let dir = tempdir().unwrap();
    let dir = dir.path();
    let path = dir.join("input");
    let input = b"1\n2\n";
    fs::write(dir.join("next.sed"), "2d\n").unwrap();

    for (command, empty_text, continued_text) in [
        ('a', "1\n\n", "1\n2d\n2\n"),
        ('i', "\n1\n", "2d\n1\n2\n"),
        ('c', "\n", "2d\n2\n"),
    ] {
        for sources in [
            ["-f", "text.sed", "-f", "next.sed"],
            ["-f", "text.sed", "-e", "2d"],
        ] {
            for spaces in ["", " \t"] {
                let incomplete = format!("1{command}{spaces}");
                fs::write(dir.join("text.sed"), &incomplete).unwrap();
                for dialect in [Dialect::Bre, Dialect::Ere] {
                    for mode in MODES {
                        fs::write(&path, input).unwrap();
                        if std::env::var_os("SEDX_REQUIRE_GNU_SED").is_some() {
                            let program =
                                std::env::var_os("SEDX_GNU_SED").unwrap_or_else(|| "sed".into());
                            let mut gnu = Command::new(program);
                            gnu.args(dialect.gnu_flag()).args(sources);
                            gnu.args(mode.flag().map(|_| "input"));
                            let output = run(&mut gnu, dir, "C", input).unwrap();
                            assert_eq!(output.status.code(), Some(1), "{output:?}");
                            assert!(output.stdout.is_empty(), "{output:?}");
                            assert_eq!(fs::read(&path).unwrap(), input);
                        }
                        for preview in [false, true] {
                            if preview && mode.flag().is_none() {
                                continue;
                            }
                            let mut cmd = common::sedx_isolated(&dir.join("state"));
                            cmd.arg(dialect.sedx_flag()).args(sources);
                            if let Some(flag) = mode.flag() {
                                cmd.args([flag, "--force", "--no-backup", "--json", "input"]);
                            }
                            cmd.args(preview.then_some("--dry-run"));
                            let output = run(&mut cmd, dir, "C", input).unwrap();
                            let context = (&incomplete, sources, dialect, mode, preview);
                            assert_eq!(output.status.code(), Some(1), "{context:?}: {output:?}");
                            let next = if sources[2] == "-f" { "2d\n" } else { "2d" };
                            assert_startup_stdout(&output, mode, &format!("{incomplete}\n{next}"));
                            assert!(
                                String::from_utf8_lossy(&output.stderr)
                                    .contains(&format!("missing text for '{command}' command")),
                                "{context:?}: {output:?}"
                            );
                            assert_eq!(fs::read(&path).unwrap(), input, "{context:?}");
                        }
                    }
                }

                fs::write(dir.join("text.sed"), format!("{incomplete}\n")).unwrap();
                check_text_continuation(dir, &sources, empty_text, Some(""));
                fs::write(dir.join("text.sed"), format!("{incomplete}\\")).unwrap();
                check_text_continuation(dir, &sources, continued_text, Some("2d"));
            }
        }
    }
}

#[test]
fn escaped_physical_newline_inside_substitution_still_continues() {
    let dir = tempdir().unwrap();
    let dir = dir.path();
    let input = b"X\n";
    let expected = b"A\nB\n";
    let script = "s/X/A\\\nB/";
    fs::write(dir.join("script.sed"), script).unwrap();
    for sources in [["-e", script, "-e", ""], ["-f", "script.sed", "-e", ""]] {
        for dialect in ["-B", "-E"] {
            check_gnu_side_effect_script(dir, dialect, &sources, input, expected);
            assert_eq!(
                contract_command_with_input(dir, &[&[dialect], &sources[..]].concat(), input)
                    .stdout,
                expected
            );
            for mode in ["--streaming", "--no-streaming"] {
                let path = dir.join("input");
                fs::write(&path, input).unwrap();
                contract_command(
                    dir,
                    &[
                        &[dialect, mode, "--force", "--no-backup", "--json"][..],
                        &sources,
                        &["input"],
                    ]
                    .concat(),
                );
                assert_eq!(fs::read(&path).unwrap(), expected);
            }
        }
    }
}

#[test]
fn unreadable_script_source_stops_before_processing_input() {
    let dir = tempdir().unwrap();
    let dir = dir.path();
    let input = b"X\n";
    fs::write(dir.join("one.sed"), b"s/X/Y/\n").unwrap();
    for sources in [
        ["-f", "missing.sed", "-e", "s/X/Y/", "-f", "one.sed"],
        ["-e", "s/X/Y/", "-f", "missing.sed", "-f", "one.sed"],
        ["-f", "one.sed", "-e", "s/Y/Z/", "-f", "missing.sed"],
    ] {
        for dialect in [Dialect::Bre, Dialect::Ere] {
            if std::env::var_os("SEDX_REQUIRE_GNU_SED").is_some() {
                let program = std::env::var_os("SEDX_GNU_SED").unwrap_or_else(|| "sed".into());
                let output = run(
                    Command::new(program).args(dialect.gnu_flag()).args(sources),
                    dir,
                    "C",
                    input,
                )
                .unwrap();
                assert_eq!(output.status.code(), Some(4), "{sources:?}");
                assert!(output.stdout.is_empty(), "{sources:?}");
                assert!(
                    String::from_utf8_lossy(&output.stderr).contains("missing.sed"),
                    "{sources:?}"
                );
            }
            for mode in MODES {
                let path = dir.join("input");
                fs::write(&path, input).unwrap();
                let mut cmd = common::sedx_isolated(&dir.join("state"));
                cmd.arg(dialect.sedx_flag()).args(sources);
                if let Some(flag) = mode.flag() {
                    cmd.args([flag, "input"]);
                }
                let output = run(&mut cmd, dir, "C", input).unwrap();
                assert_eq!(output.status.code(), Some(1), "{sources:?} {mode:?}");
                assert!(output.stdout.is_empty(), "{sources:?} {mode:?}");
                assert!(
                    String::from_utf8_lossy(&output.stderr)
                        .contains("Failed to read script file: missing.sed"),
                    "{sources:?} {mode:?}"
                );
                assert_eq!(fs::read(&path).unwrap(), input, "{sources:?} {mode:?}");
            }
        }
    }
}

#[test]
fn inline_change_matches_gnu_in_every_script_source() {
    let dir = tempdir().unwrap();
    let dir = dir.path();
    let file = dir.join("input");
    let script_path = dir.join("change.sed");
    let input = "a\nb\nc\n";
    for (script, input, expected, fallback, locale) in [
        ("c hello", "a\n", Some("hello\n"), false, "C"),
        ("chello", "a", Some("hello\n"), false, "C"),
        (" \tc \thello  ", "a\n", Some("hello  \n"), false, "C"),
        ("c X;d#}", "a\n", Some("X;d#}\n"), false, "C"),
        ("c\\ hello", "a\n", Some(" hello\n"), false, "C"),
        ("c Grüß", "a\n", Some("Grüß\n"), false, "en_US.utf8"),
        (r"c A\nB", "a\n", Some("A\nB\n"), false, "C"),
        ("c A\\\nB", "a\n", Some("A\nB\n"), false, "C"),
        ("1,2c X\n3d", input, Some("X\n"), false, "C"),
        ("1,2!c X", input, Some("a\nb\nX\n"), false, "C"),
        ("2c X", input, Some("a\nX\nc\n"), false, "C"),
        ("/b/c X", input, Some("a\nX\nc\n"), false, "C"),
        ("3,/z/c X", input, Some("a\nb\n"), false, "C"),
        ("/z/c X", input, Some(input), false, "C"),
        ("c X", "", Some(""), false, "C"),
        ("2b;1c X", input, Some("X\nb\nc\n"), true, "C"),
        ("1c\n", input, Some("\nb\nc\n"), false, "C"),
        ("1c\\\n", input, Some("\nb\nc\n"), false, "C"),
        ("1c\\", input, Some("b\nc\n"), false, "C"),
        ("c", input, None, false, "C"),
        ("1c \t", input, None, false, "C"),
    ] {
        fs::write(&script_path, script).unwrap();
        for args in [vec![script], vec!["-e", script], vec!["-f", "change.sed"]] {
            for dialect in [Dialect::Bre, Dialect::Ere] {
                let status = i32::from(expected.is_none());
                let expected_bytes = expected.unwrap_or_default().as_bytes();
                let gnu_file = dir.join("gnu-input");
                fs::write(&gnu_file, input).unwrap();
                for source_file in [None, Some("gnu-input")] {
                    if let Some(gnu) = gnu_text_output(
                        dir,
                        locale,
                        dialect.sedx_flag(),
                        &args,
                        input.as_bytes(),
                        source_file,
                    ) {
                        assert_eq!(gnu.status.code(), Some(status), "{script:?}: {gnu:?}");
                        assert_eq!(gnu.stdout, expected_bytes, "{script:?}");
                        assert_eq!(gnu.stderr.is_empty(), expected.is_some(), "{script:?}");
                    }
                }
                assert_eq!(fs::read(&gnu_file).unwrap(), input.as_bytes());
                for mode in MODES {
                    let context = (script, &args, dialect, mode);
                    let mut execute = common::sedx_isolated(&dir.join("state"));
                    execute.arg(dialect.sedx_flag()).args(&args);
                    if let Some(flag) = mode.flag() {
                        fs::write(&file, input).unwrap();
                        execute.args([flag, "--force", "--no-backup", "--json", "input"]);
                    }
                    let output = run(&mut execute, dir, locale, input.as_bytes()).unwrap();
                    assert_eq!(
                        output.status.code(),
                        Some(status),
                        "{context:?}: {output:?}"
                    );
                    assert_eq!(output.stderr.is_empty(), expected.is_some(), "{context:?}");
                    if expected.is_none() {
                        assert_startup_stdout(&output, mode, script);
                        assert!(
                            String::from_utf8_lossy(&output.stderr)
                                .contains("missing text for 'c' command"),
                            "{context:?}: {output:?}"
                        );
                    }
                    if let Some(flag) = mode.flag() {
                        assert_eq!(
                            fs::read(&file).unwrap(),
                            expected.unwrap_or(input).as_bytes(),
                            "{context:?}"
                        );
                        if expected.is_some() {
                            let report: Value = serde_json::from_slice(&output.stdout).unwrap();
                            assert_eq!(
                                report["files"][0]["is_streaming"],
                                flag == "--streaming" && !fallback,
                                "{context:?}"
                            );
                        }
                        fs::write(&file, input).unwrap();
                        let preview =
                            run(execute.arg("--dry-run"), dir, locale, input.as_bytes()).unwrap();
                        assert_eq!(
                            preview.status.code(),
                            Some(status),
                            "{context:?}: {preview:?}"
                        );
                        assert_eq!(preview.stderr.is_empty(), expected.is_some(), "{context:?}");
                        assert_eq!(preview.stdout, output.stdout, "{context:?}");
                        assert_eq!(fs::read(&file).unwrap(), input.as_bytes(), "{context:?}");
                    } else {
                        assert_eq!(output.stdout, expected_bytes, "{context:?}");
                    }
                }
            }
        }
    }
}

#[test]
fn script_file_text_stops_before_the_next_command() {
    let dir = tempdir().unwrap();
    let dir = dir.path();
    let input = b"1\n2\n3\n4\n5\n6\n";
    for (script, next, expected) in [
        ("1,3c\\X\n4d\n", None, Some("X\n5\n6\n")),
        ("1c\\X\n4d\n", None, Some("X\n2\n3\n5\n6\n")),
        ("1a\\X\n# comment\n4d\n", None, Some("1\nX\n2\n3\n5\n6\n")),
        ("1i\\X\n4d\n", None, Some("X\n1\n2\n3\n5\n6\n")),
        ("1,2a\\X\n4d\n", None, Some("1\nX\n2\nX\n3\n5\n6\n")),
        ("1,2i\\X\n4d\n", None, Some("X\n1\nX\n2\n3\n5\n6\n")),
        ("1,3{\n1i\\X;}\n2d\n}\n", None, Some("X;}\n1\n3\n4\n5\n6\n")),
        ("1c\\\nX\\\nY\n4d\n", None, Some("X\nY\n2\n3\n5\n6\n")),
        (
            "1,2a\\\nX\\\nY\n4d\n",
            None,
            Some("1\nX\nY\n2\nX\nY\n3\n5\n6\n"),
        ),
        ("1c\\X", Some("4d"), Some("X\n2\n3\n5\n6\n")),
        ("1c\\", Some("X\n4d"), Some("X\n2\n3\n5\n6\n")),
        ("1c\\\\\n4d\n", None, Some("\n2\n3\n5\n6\n")),
        ("1,3c\\\\\n4d\n", None, Some("\n5\n6\n")),
        ("1a\\\\\n4d\n", None, Some("1\n\n2\n3\n5\n6\n")),
        ("1i\\\\\n4d\n", None, Some("\n1\n2\n3\n5\n6\n")),
        ("1,2a\\\\\n4d\n", None, Some("1\n\n2\n\n3\n5\n6\n")),
        ("1,2i\\\\\n4d\n", None, Some("\n1\n\n2\n3\n5\n6\n")),
        ("1,3{\n1c\\\\\n}\n4d\n", None, Some("\n2\n3\n5\n6\n")),
        ("1c\\\\", None, Some("\n2\n3\n4\n5\n6\n")),
        ("1c\\\\", Some("4d"), Some("\n2\n3\n5\n6\n")),
        ("1c\\\\\\\nY\n4d\n", None, Some("\\\nY\n2\n3\n5\n6\n")),
        ("1c\\\\\\\\\n4d\n", None, Some("\\\n2\n3\n5\n6\n")),
        ("1c\\X\\\\\n4d\n", None, Some("X\\\n2\n3\n5\n6\n")),
        ("1,3c\\X\n4,d\n", None, None),
        ("1i\\X\n4,d\n", None, None),
        ("1,3c\\\\\n4,d\n", None, None),
        ("1,2a\\\\\n4,d\n", None, None),
        ("1,2i\\\\\n4,d\n", None, None),
        ("1,3{\n1c\\\\\n}\n4,d\n", None, None),
    ] {
        fs::write(dir.join("script.sed"), script).unwrap();
        let mut args = vec!["-f", "script.sed"];
        if let Some(next) = next {
            args.extend(["-e", next]);
        }
        for dialect in [Dialect::Bre, Dialect::Ere] {
            let status = i32::from(expected.is_none());
            if std::env::var_os("SEDX_REQUIRE_GNU_SED").is_some() {
                let program = std::env::var_os("SEDX_GNU_SED").unwrap_or_else(|| "sed".into());
                let gnu = run(
                    Command::new(program).args(dialect.gnu_flag()).args(&args),
                    dir,
                    "C",
                    input,
                )
                .unwrap();
                assert_eq!(gnu.status.code(), Some(status), "{script:?}: {gnu:?}");
                assert_eq!(gnu.stdout, expected.unwrap_or_default().as_bytes());
            }
            for mode in MODES {
                let file = dir.join("input");
                fs::write(&file, input).unwrap();
                let mut cmd = common::sedx_isolated(&dir.join("state"));
                cmd.arg(dialect.sedx_flag()).args(&args);
                if let Some(flag) = mode.flag() {
                    if expected.is_some() {
                        cmd.args(["--no-backup", "--force"]);
                    }
                    cmd.args([flag, "--no-context", "--json", "input"]);
                }
                let output = run(&mut cmd, dir, "C", input).unwrap();
                assert_eq!(output.status.code(), Some(status), "{cmd:?}: {output:?}");
                match (mode.flag(), expected) {
                    (Some(flag), Some(expected)) => {
                        assert_eq!(fs::read(&file).unwrap(), expected.as_bytes());
                        let doc: Value = serde_json::from_slice(&output.stdout).unwrap();
                        assert_eq!(doc["files"][0]["is_streaming"], flag == "--streaming");
                        assert_eq!(doc["files"][0]["printed_lines"], json!([]));
                        if script == "1,3c\\X\n4d\n" {
                            let changes = doc["files"][0]["changes"].as_array().unwrap();
                            assert_eq!(changes.len(), 4);
                            assert_eq!(changes[2]["line_number"], 1);
                            assert_eq!(changes[2]["old_content"], "3");
                            assert_eq!(changes[2]["content"], "X");
                            assert_eq!(changes[3]["line_number"], 4);
                            assert_eq!(changes[3]["change_type"], "deleted");
                        }
                        if matches!(script, "1,3c\\X\n4d\n" | "1,3c\\\\\n4d\n") {
                            fs::write(&file, input).unwrap();
                            let mut preview = common::sedx_isolated(&dir.join("state"));
                            let preview = run(
                                preview.arg(dialect.sedx_flag()).args(&args).args([
                                    flag,
                                    "--dry-run",
                                    "--no-context",
                                    "--json",
                                    "input",
                                ]),
                                dir,
                                "C",
                                input,
                            )
                            .unwrap();
                            assert!(preview.status.success(), "{preview:?}");
                            assert_eq!(
                                serde_json::from_slice::<Value>(&preview.stdout).unwrap(),
                                doc
                            );
                            assert_eq!(fs::read(&file).unwrap(), input);
                        }
                    }
                    (None, Some(expected)) => assert_eq!(output.stdout, expected.as_bytes()),
                    (_, None) => {
                        let expression = next
                            .map_or_else(|| script.to_owned(), |next| format!("{script}\n{next}"));
                        assert_startup_stdout(&output, mode, &expression);
                        assert!(!output.stderr.is_empty());
                        assert_eq!(fs::read(&file).unwrap(), input);
                        if let Some(flag) = mode.flag() {
                            let home = dir.join("state");
                            let mut preview = common::sedx_isolated(&home);
                            let preview = run(
                                preview.arg(dialect.sedx_flag()).args(&args).args([
                                    flag,
                                    "--dry-run",
                                    "--json",
                                    "input",
                                ]),
                                dir,
                                "C",
                                input,
                            )
                            .unwrap();
                            assert_eq!(preview.status.code(), Some(1), "{preview:?}");
                            assert_startup_stdout(&preview, mode, &expression);
                            assert_eq!(fs::read(&file).unwrap(), input);
                            let backups = run(
                                common::sedx_isolated(&home).args(["backup", "list"]),
                                dir,
                                "C",
                                b"",
                            )
                            .unwrap();
                            assert!(backups.status.success(), "{backups:?}");
                            assert!(backups.stdout.is_empty(), "{backups:?}");
                        }
                    }
                }
            }
        }
    }

    fs::write(dir.join("script.sed"), "1c\\X\n").unwrap();
    assert_eq!(
        contract_command_with_input(dir, &["-B", "-f", "script.sed", "-e", "2a\\Y\\\nZ"], input)
            .stdout,
        b"X\n2\nY\nZ\n3\n4\n5\n6\n"
    );
}

#[test]
fn append_and_insert_text_match_gnu_sed_and_report_output_positions() {
    let dir = tempdir().unwrap();
    let dir = dir.path();
    let input = b"aa\nbb\n";
    for (script, expected, additions) in [
        ("1a text", "aa\ntext\nbb\n", &[(2, "text")][..]),
        ("1i text", "text\naa\nbb\n", &[(1, "text")][..]),
        ("1a\\M;d", "aa\nM;d\nbb\n", &[(2, "M;d")][..]),
        (
            "1i\\ leading ",
            " leading \naa\nbb\n",
            &[(1, " leading ")][..],
        ),
        ("1a\\\nM\\\nW", "aa\nM\nW\nbb\n", &[(2, "M"), (3, "W")][..]),
        ("1i\\\nM\\\nW", "M\nW\naa\nbb\n", &[(1, "M"), (2, "W")][..]),
        (
            "1{\ni\\\nM\na\\\nW\n}",
            "M\naa\nW\nbb\n",
            &[(1, "M"), (3, "W")][..],
        ),
        (
            "1{\ni\tM;} \naW\n}",
            "M;} \naa\nW\nbb\n",
            &[(1, "M;} "), (3, "W")][..],
        ),
        ("1a\n", "aa\n\nbb\n", &[(2, "")][..]),
        ("1i\\\n", "\naa\nbb\n", &[(1, "")][..]),
        (
            "1aM\\\n\\\nW",
            "aa\nM\n\nW\nbb\n",
            &[(2, "M"), (3, ""), (4, "W")][..],
        ),
        ("1iM\\\\W", "M\\W\naa\nbb\n", &[(1, "M\\W")][..]),
        ("aX", "aa\nX\nbb\nX\n", &[(2, "X"), (4, "X")][..]),
        ("1,2iX", "X\naa\nX\nbb\n", &[(1, "X"), (3, "X")][..]),
    ] {
        fs::write(dir.join("text.sed"), script).unwrap();
        for source in [&[script][..], &["-e", script], &["-f", "text.sed"]] {
            for dialect in ["-B", "-E"] {
                check_gnu_side_effect_script(dir, dialect, source, input, expected.as_bytes());
                let args = [&[dialect], source].concat();
                assert_eq!(
                    contract_command_with_input(dir, &args, input).stdout,
                    expected.as_bytes(),
                    "{args:?}"
                );
                for mode in ["--streaming", "--no-streaming"] {
                    let path = dir.join("input");
                    fs::write(&path, input).unwrap();
                    let args =
                        [args.as_slice(), &[mode, "--force", "--no-backup", "--json"]].concat();
                    for preview in [true, false] {
                        let mut invocation = args.clone();
                        invocation.extend(preview.then_some("--dry-run"));
                        invocation.push("input");
                        let output = contract_command(dir, &invocation);
                        let report: Value = serde_json::from_slice(&output.stdout).unwrap();
                        let file = &report["files"][0];
                        assert_eq!(
                            file["is_streaming"],
                            mode == "--streaming",
                            "{invocation:?}"
                        );
                        assert_eq!(file["printed_lines"], json!([]), "{invocation:?}");
                        assert_eq!(
                            file["summary"],
                            json!({"total": additions.len(), "modified": 0, "added": additions.len(), "deleted": 0}),
                            "{invocation:?}"
                        );
                        let changes: Vec<_> = file["changes"]
                            .as_array()
                            .unwrap()
                            .iter()
                            .filter(|change| change["change_type"] != "unchanged")
                            .collect();
                        assert_eq!(changes.len(), additions.len(), "{invocation:?}");
                        for (change, &(line, content)) in changes.iter().zip(additions) {
                            assert_eq!(change["change_type"], "added", "{invocation:?}");
                            assert_eq!(change["line_number"], line, "{invocation:?}");
                            assert_eq!(change["content"], content, "{invocation:?}");
                        }
                        assert_eq!(
                            fs::read(&path).unwrap(),
                            if preview { input } else { expected.as_bytes() },
                            "{invocation:?}"
                        );
                    }
                }
            }
        }
    }
}

#[test]
fn append_and_insert_reject_missing_text_at_source_eof() {
    let dir = tempdir().unwrap();
    let dir = dir.path();
    let input = b"aa\nbb\n";
    for script in ["1a", "1a \t", "1i", "1i \t"] {
        fs::write(dir.join("text.sed"), script).unwrap();
        for source in [
            &[script][..],
            &["-e", script],
            &["-e", script, "-e", "2d"],
            &["-f", "text.sed"],
            &["-f", "text.sed", "-e", "2d"],
        ] {
            for dialect in [Dialect::Bre, Dialect::Ere] {
                if std::env::var_os("SEDX_REQUIRE_GNU_SED").is_some() {
                    let program = std::env::var_os("SEDX_GNU_SED").unwrap_or_else(|| "sed".into());
                    let reference = run(
                        Command::new(program).args(dialect.gnu_flag()).args(source),
                        dir,
                        "C",
                        input,
                    )
                    .unwrap();
                    assert_eq!(
                        reference.status.code(),
                        Some(1),
                        "{source:?}: {reference:?}"
                    );
                    assert!(reference.stdout.is_empty(), "{source:?}: {reference:?}");
                }
                for mode in MODES {
                    let file = dir.join("input");
                    fs::write(&file, input).unwrap();
                    let mut command = common::sedx_isolated(&dir.join("state"));
                    command.arg(dialect.sedx_flag()).args(source);
                    if let Some(flag) = mode.flag() {
                        command.args([flag, "--force", "--no-backup", "input"]);
                    }
                    let output = run(&mut command, dir, "C", input).unwrap();
                    assert_eq!(output.status.code(), Some(1), "{command:?}: {output:?}");
                    assert!(output.stdout.is_empty(), "{command:?}: {output:?}");
                    assert!(String::from_utf8_lossy(&output.stderr).contains("missing text"));
                    assert_eq!(fs::read(&file).unwrap(), input, "{command:?}");
                }
            }
        }
    }
}

#[test]
fn text_continuations_match_gnu_sed() {
    let dir = tempdir().unwrap();
    let dir = dir.path();

    // Each command addresses line 1. a appends after it, i inserts before
    // it, and c replaces it. The optional command 2d deletes line 2.
    for command in ['a', 'i', 'c'] {
        for (encoded, decoded, delete_second) in [
            ("X", "X", false),
            ("X\\\nY", "X\nY", false),
            ("  X\\\n\\\nY\t\\\nZ ", "  X\n\nY\t\nZ ", false),
            ("X\\\\\n2d", "X\\", true),
            ("X\\\\\\\nY\n2d", "X\\\nY", true),
            ("X\\\\Y;}", "X\\Y;}", false),
            ("\\\\X\\\nY", "\\X\nY", false),
            ("\\\\\\X\\\nY", "\\X\nY", false),
            ("X\\\n", "X\n", false),
        ] {
            let selected = match command {
                'a' => format!("1\n{decoded}\n"),
                'i' => format!("{decoded}\n1\n"),
                _ => format!("{decoded}\n"),
            };
            let expected = if delete_second {
                selected
            } else {
                selected + "2\n"
            };
            for lead in ["\\", "\\\n"] {
                let script = format!("1{command}{lead}{encoded}");
                // Use a separate physical line for the group's closing brace.
                let grouped = if let Some(text) = encoded.strip_suffix("\n2d") {
                    format!("1{{\n{command}{lead}{text}\n}}\n2d")
                } else {
                    format!("1{{\n{command}{lead}{encoded}\n}}")
                };
                for script in [grouped, script] {
                    check_text_sources(dir, &script, &expected, Some(decoded));
                }
            }
        }
        // Inline text consumes one lead byte before looking for a continuation.
        // These different run lengths both end the text and leave 2d as a command.
        for (lead, count) in [("\\", 3), ("\\\n", 2)] {
            let script = format!("1{command}{lead}{}\n2d", "\\".repeat(count));
            let expected = match command {
                'a' => "1\n\\\n",
                'i' => "\\\n1\n",
                _ => "\\\n",
            };
            check_text_sources(dir, &script, expected, Some("\\"));
        }
        for (lead, count, decoded) in [("\\", 4, "\\\\\nY"), ("\\\n", 3, "\\\nY")] {
            let script = format!("1{{\n{command}{lead}{}\nY\n}}", "\\".repeat(count));
            let expected = match command {
                'a' => format!("1\n{decoded}\n2\n"),
                'i' => format!("{decoded}\n1\n2\n"),
                _ => format!("{decoded}\n2\n"),
            };
            check_text_sources(dir, &script, &expected, Some(decoded));
        }
    }
}

#[test]
fn text_continuations_distinguish_source_boundaries_from_physical_newlines() {
    let dir = tempdir().unwrap();
    let dir = dir.path();
    for command in ['a', 'i', 'c'] {
        for (slashes, boundary_text, physical_text, deletes_second) in [
            (2, "", "", true),
            (3, "\n2d", "\\\n2d", false),
            (4, "\\", "\\", true),
            (5, "\\\n2d", "\\\\\n2d", false),
        ] {
            for group in [false, true] {
                let mut first = format!("1{command}{}", "\\".repeat(slashes));
                let second = if group { "2d\n}" } else { "2d" };
                if group {
                    first.insert_str(0, "{\n");
                }
                let expected = |text| {
                    let mut output = match command {
                        'a' => format!("1\n{text}\n"),
                        'i' => format!("{text}\n1\n"),
                        _ => format!("{text}\n"),
                    };
                    if !deletes_second {
                        output.push_str("2\n");
                    }
                    output
                };
                fs::write(dir.join("first.sed"), &first).unwrap();
                fs::write(dir.join("second.sed"), second).unwrap();
                for source in [
                    ["-e", first.as_str(), "-e", second],
                    ["-f", "first.sed", "-e", second],
                    ["-e", first.as_str(), "-f", "second.sed"],
                    ["-f", "first.sed", "-f", "second.sed"],
                ] {
                    check_text_continuation(
                        dir,
                        &source,
                        &expected(boundary_text),
                        Some(boundary_text),
                    );
                }
                check_text_sources(
                    dir,
                    &format!("{first}\n{second}"),
                    &expected(physical_text),
                    Some(physical_text),
                );
            }
        }
    }
}

#[test]
fn text_commands_keep_source_boundaries_after_mixed_prefixes() {
    let dir = tempdir().unwrap();
    let dir = dir.path();
    fs::write(dir.join("prefix.sed"), b"s/1/1/\n").unwrap();
    fs::write(dir.join("delete.sed"), b"2d\n").unwrap();
    fs::write(dir.join("text.sed"), b"1a X;d").unwrap();
    check_text_continuation(
        dir,
        &[
            "-f",
            "prefix.sed",
            "-e",
            "s/2/2/",
            "-f",
            "text.sed",
            "-f",
            "delete.sed",
        ],
        "1\nX;d\n",
        Some("X;d"),
    );

    for (script, expected, text) in [
        ("1a\\X\\", "1\nX\n2d\n2\n", "X\n2d"),
        ("1a\\X\\\n", "1\nX\n\n", "X\n"),
        ("1c X;d", "X;d\n", "X;d"),
        ("1c X\\", "X\n2d\n2\n", "X\n2d"),
        ("1c X\\\n", "X\n\n", "X\n"),
        ("1c\n", "\n", ""),
    ] {
        fs::write(dir.join("text.sed"), script).unwrap();
        for sources in [
            ["-f", "prefix.sed", "-e", script, "-f", "delete.sed"],
            ["-e", "s/1/1/", "-f", "text.sed", "-f", "delete.sed"],
        ] {
            check_text_continuation(dir, &sources, expected, Some(text));
        }
    }
}

#[test]
fn text_commands_distinguish_script_end_from_empty_line() {
    let dir = tempdir().unwrap();
    let dir = dir.path();
    for (command, no_text, empty_line, trailing_slashes, continued) in [
        ('a', "1\n2\n", "1\n\n2\n", "1\nX\\\\\n2\n", "1\nX\n2\n"),
        ('i', "1\n2\n", "\n1\n2\n", "X\\\\\n1\n2\n", "X\n1\n2\n"),
        ('c', "2\n", "\n2\n", "X\\\\\n2\n", "X\n2\n"),
    ] {
        let script = format!("1{command}\\");
        check_text_sources(dir, &script, no_text, None);
        check_text_continuation(dir, &["-n", "-e", &script], "", None);
        check_text_sources(dir, &format!("{script}\n"), empty_line, Some(""));
        for separator in ["", "\n"] {
            let script = format!("{script}{separator}X{}", "\\".repeat(3));
            check_text_sources(dir, &script, trailing_slashes, Some("X\\\\"));
        }

        check_text_continuation(dir, &["-e", &script, "-e", "X"], continued, Some("X"));
    }
}

#[test]
fn command_text_escapes_match_gnu_sed() {
    let dir = tempdir().unwrap();
    let dir = dir.path();
    for locale in ["C", "en_US.utf8"] {
        for command in ['a', 'i', 'c'] {
            for (encoded, decoded) in [
                (r"X\a\f\n\r\t\v\cAZ", b"X\x07\x0c\n\r\t\x0b\x01Z".as_slice()),
                (r"X\d065\o101\x41Z", b"XAAAZ"),
                (r"X\x414\d2567\o7778", b"XA4\x007\xff8"),
                (r"X\xG\o8\dQ\q\x", b"XxGo8dQqx"),
                (r"X\\t\x5ct\c\\Z", b"X\\t\\t\x1cZ"),
                (r"X\c", b"X"),
                (r"X\c?", b"X\x7f"),
                (r"X\cÉ\xc3\xa9", b"X\x83\x89\xc3\xa9"),
                ("X\\t\\\nY\\x41", b"X\t\nYA"),
                (r"X\t\", br"X\t"),
                (r"X\r", b"X\r"),
                (r"X\n", b"X\n"),
            ] {
                let joins_next = command == 'a' && encoded == r"X\c";
                let rows = [decoded, b"\n"].concat();
                let expected = match command {
                    'a' if joins_next => b"1\nXJ2\n".to_vec(),
                    'a' => [b"1\n", rows.as_slice(), b"2\n"].concat(),
                    'i' => [rows.as_slice(), b"1\n2\n"].concat(),
                    _ => [rows.as_slice(), b"2\n"].concat(),
                };
                for lead in ["\\", "\\\n"] {
                    let script = format!("1{command}{lead}{encoded}");
                    fs::write(dir.join("text.sed"), &script).unwrap();
                    for source in [["-e", script.as_str()], ["-f", "text.sed"]] {
                        let preview = if joins_next {
                            "XJ2".into()
                        } else {
                            String::from_utf8_lossy(decoded)
                        };
                        check_text_bytes(dir, locale, &source, &expected, Some(&preview));
                    }
                }
            }

            let first = format!("1{command}\\X\\t\\");
            let second = r"Y\x41";
            let expected = match command {
                'a' => "1\nX\t\nYA\n2\n",
                'i' => "X\t\nYA\n1\n2\n",
                _ => "X\t\nYA\n2\n",
            };
            fs::write(dir.join("first.sed"), &first).unwrap();
            for source in [
                ["-e", first.as_str(), "-e", second],
                ["-f", "first.sed", "-e", second],
            ] {
                check_text_bytes(dir, locale, &source, expected.as_bytes(), Some("X\t\nYA"));
            }
        }
    }
    check_text_sources(dir, r"2a\X\c", "1\n2\nXJ", Some("XJ"));
}

#[test]
fn raw_append_join_preserves_origins_of_shifted_rows() {
    let dir = tempdir().unwrap();
    let dir = dir.path();
    let input = b"1\n2\n3\n";
    // A final \c consumes the append's LF and emits J, joining the next
    // output row. The second command can shift rows or supply the joined row.
    for (script, quiet, expected, changes) in [
        (
            "2a\\X\\c\n1i\\Y\\tZ",
            false,
            "Y\tZ\n1\n2\nXJ3\n",
            json!([["added", 1, "Y\tZ", null], ["modified", 4, "XJ3", "3"]]),
        ),
        (
            "1a\\X\\c\n2c\\Y\\nZ",
            false,
            "1\nXJY\nZ\n3\n",
            json!([["modified", 2, "XJY", "2"], ["added", 3, "Z", null]]),
        ),
        (
            "2a\\X\\c\n1c\\Y\\nZ",
            false,
            "Y\nZ\n2\nXJ3\n",
            json!([
                ["modified", 1, "Y", "1"],
                ["added", 2, "Z", null],
                ["modified", 4, "XJ3", "3"]
            ]),
        ),
        (
            "2a\\X\\c\n1d",
            false,
            "2\nXJ3\n",
            json!([["deleted", 1, "1", null], ["modified", 2, "XJ3", "3"]]),
        ),
        (
            "1a\\W\\nX\\c\n2i\\Y",
            false,
            "1\nW\nXJY\n2\n3\n",
            json!([["added", 2, "W", null], ["added", 3, "XJY", null]]),
        ),
        (
            "3a\\W\\nX\\c",
            false,
            "1\n2\n3\nW\nXJ",
            json!([["added", 4, "W", null], ["added", 5, "XJ", null]]),
        ),
        (
            "1a\\X\\c\n2d",
            false,
            "1\nXJ3\n",
            json!([["deleted", 2, "2", null], ["modified", 2, "XJ3", "3"]]),
        ),
        (
            "1a\\W\\nX\\c",
            false,
            "1\nW\nXJ2\n3\n",
            json!([["added", 2, "W", null], ["modified", 3, "XJ2", "2"]]),
        ),
        (
            "1a\\W\\nX\\c\n2c\\Y",
            false,
            "1\nW\nXJY\n3\n",
            json!([["added", 2, "W", null], ["modified", 3, "XJY", "2"]]),
        ),
        (
            "1a\\X\\c\n2Q",
            false,
            "1\nXJ",
            json!([
                ["deleted", 2, "2", null],
                ["deleted", 3, "3", null],
                ["added", 2, "XJ", null]
            ]),
        ),
        (
            "1a\\X\\c\n2p",
            true,
            "XJ2\n",
            json!([
                ["deleted", 1, "1", null],
                ["modified", 1, "XJ2", "2"],
                ["deleted", 3, "3", null]
            ]),
        ),
        (
            "1a\\X\\c\n2c\\Y",
            true,
            "XJY\n",
            json!([
                ["deleted", 1, "1", null],
                ["modified", 1, "XJY", "2"],
                ["deleted", 3, "3", null]
            ]),
        ),
        (
            "1a\\X\\c\n2i\\Y",
            true,
            "XJY\n",
            json!([
                ["deleted", 1, "1", null],
                ["added", 1, "XJY", null],
                ["deleted", 2, "2", null],
                ["deleted", 3, "3", null]
            ]),
        ),
        (
            "1a\\X\\c\n2a\\Y\\c\n2d",
            false,
            "1\nXJYJ3\n",
            json!([["deleted", 2, "2", null], ["modified", 2, "XJYJ3", "3"]]),
        ),
        (
            "1a\\W\\nX\\c\n1n\n2p",
            true,
            "W\nXJ2\n",
            json!([
                ["deleted", 1, "1", null],
                ["added", 1, "W", null],
                ["modified", 2, "XJ2", "2"],
                ["deleted", 3, "3", null]
            ]),
        ),
        (
            "1a\\X\\c\n2Q",
            true,
            "XJ",
            json!([
                ["deleted", 1, "1", null],
                ["deleted", 2, "2", null],
                ["deleted", 3, "3", null],
                ["added", 1, "XJ", null]
            ]),
        ),
    ] {
        fs::write(dir.join("text.sed"), script).unwrap();
        for locale in ["C", "en_US.utf8"] {
            for source in [["-e", script], ["-f", "text.sed"]] {
                let script_args: Vec<_> = quiet.then_some("-n").into_iter().chain(source).collect();
                for dialect in ["-B", "-E"] {
                    if let Some(output) =
                        gnu_text_output(dir, locale, dialect, &script_args, input, None)
                    {
                        assert_eq!(output.status.code(), Some(0), "{source:?}: {output:?}");
                        assert!(output.stderr.is_empty(), "{output:?}");
                        assert_eq!(output.stdout, expected.as_bytes(), "{source:?}");
                    }
                    let stdout = run(
                        common::sedx_isolated(&dir.join("state"))
                            .arg(dialect)
                            .args(&script_args),
                        dir,
                        locale,
                        input,
                    )
                    .unwrap();
                    assert_eq!(stdout.status.code(), Some(0), "{script_args:?}: {stdout:?}");
                    assert!(stdout.stderr.is_empty(), "{stdout:?}");
                    assert_eq!(stdout.stdout, expected.as_bytes(), "{script_args:?}");

                    for mode in ["--streaming", "--no-streaming"] {
                        let path = dir.join("input");
                        for preview in [true, false] {
                            fs::write(&path, input).unwrap();
                            let mut args = vec![dialect];
                            args.extend(&script_args);
                            args.extend([mode, "--force", "--no-backup", "--json"]);
                            args.extend(preview.then_some("--dry-run"));
                            args.push("input");
                            let output = run(
                                common::sedx_isolated(&dir.join("state")).args(&args),
                                dir,
                                locale,
                                b"",
                            )
                            .unwrap();
                            assert_eq!(output.status.code(), Some(0), "{args:?}: {output:?}");
                            assert!(output.stderr.is_empty(), "{args:?}: {output:?}");
                            let report: Value = serde_json::from_slice(&output.stdout).unwrap();
                            let file = &report["files"][0];
                            assert_eq!(file["is_streaming"], mode == "--streaming", "{args:?}");
                            let actual: Vec<_> = file["changes"]
                                .as_array()
                                .unwrap()
                                .iter()
                                .map(|change| {
                                    json!([
                                        change["change_type"],
                                        change["line_number"],
                                        change["content"],
                                        change["old_content"]
                                    ])
                                })
                                .collect();
                            assert_eq!(json!(actual), changes, "{args:?}");
                            assert_eq!(
                                fs::read(&path).unwrap(),
                                if preview { input } else { expected.as_bytes() },
                                "{args:?}"
                            );
                        }
                    }
                }
            }
        }
    }
}

#[test]
fn rejects_recursive_control_escape_before_emitting_command_text() {
    let dir = tempdir().unwrap();
    let dir = dir.path();
    let input = b"1\n2\n";
    for command in ['a', 'i', 'c'] {
        for encoded in [r"X\c\x", "X\\c\\\nY"] {
            let script = format!("1{command}\\{encoded}");
            fs::write(dir.join("text.sed"), &script).unwrap();
            for source in [["-e", script.as_str()], ["-f", "text.sed"]] {
                for dialect in ["-B", "-E"] {
                    for mode in MODES {
                        let path = dir.join("input");
                        fs::write(&path, input).unwrap();
                        let gnu_file = mode.flag().map(|_| "input");
                        if let Some(output) =
                            gnu_text_output(dir, "C", dialect, &source, input, gnu_file)
                        {
                            assert!(output.stdout.is_empty(), "{source:?}: {output:?}");
                            assert_control_escape_error(&output, &source);
                        }

                        let mut args = [&[dialect], source.as_slice()].concat();
                        if let Some(flag) = mode.flag() {
                            args.extend([flag, "--force", "--no-backup", "--json"]);
                        }
                        let file_args: &[&[&str]] = if mode.flag().is_some() {
                            &[&["--dry-run", "input"], &["input"]]
                        } else {
                            &[&[]]
                        };
                        for file_args in file_args {
                            let args = [args.as_slice(), file_args].concat();
                            let output = run(
                                common::sedx_isolated(&dir.join("state")).args(&args),
                                dir,
                                "C",
                                input,
                            )
                            .unwrap();
                            assert_startup_stdout(&output, mode, &script);
                            assert_control_escape_error(&output, &args);
                            assert_eq!(fs::read(&path).unwrap(), input, "{args:?}");
                        }
                    }
                }
            }
        }
    }
}

fn assert_control_escape_error(output: &Output, args: &[&str]) {
    assert_eq!(output.status.code(), Some(1), "{args:?}: {output:?}");
    assert!(
        String::from_utf8_lossy(&output.stderr)
            .contains(r"recursive escaping after \c not allowed"),
        "{args:?}: {output:?}"
    );
}

fn check_text_sources(dir: &Path, script: &str, expected: &str, text: Option<&str>) {
    fs::write(dir.join("text.sed"), script).unwrap();
    for source in [["-e", script], ["-f", "text.sed"]] {
        check_text_continuation(dir, &source, expected, text);
    }
}

fn check_text_continuation(dir: &Path, source: &[&str], expected: &str, text: Option<&str>) {
    check_text_bytes(dir, "C", source, expected.as_bytes(), text);
}

fn check_text_bytes(
    dir: &Path,
    locale: &str,
    source: &[&str],
    expected: &[u8],
    text: Option<&str>,
) {
    let execute = |args: &[&str], input: &[u8]| {
        let output = run(
            common::sedx_isolated(&dir.join("state")).args(args),
            dir,
            locale,
            input,
        )
        .unwrap_or_else(|error| panic!("{args:?}: {error}"));
        assert_eq!(output.status.code(), Some(0), "{args:?}: {output:?}");
        assert!(output.stderr.is_empty(), "{args:?}: {output:?}");
        output
    };
    let input = b"1\n2\n";
    for dialect in ["-B", "-E"] {
        let gnu_file = dir.join("gnu-input");
        fs::write(&gnu_file, input).unwrap();
        for file in [None, Some("gnu-input")] {
            if let Some(output) = gnu_text_output(dir, locale, dialect, source, input, file) {
                assert_eq!(output.status.code(), Some(0), "{source:?}: {output:?}");
                assert!(output.stderr.is_empty(), "{source:?}: {output:?}");
                assert_eq!(output.stdout, expected, "{source:?}");
            }
        }
        assert_eq!(fs::read(gnu_file).unwrap(), input, "{source:?}");
        let args = [&[dialect], source].concat();
        assert_eq!(execute(&args, input).stdout, expected, "{args:?}",);
        for mode in ["--streaming", "--no-streaming"] {
            let path = dir.join("input");
            fs::write(&path, input).unwrap();
            let args = [args.as_slice(), &[mode, "--force", "--no-backup", "--json"]].concat();
            let preview = execute(&[args.as_slice(), &["--dry-run", "input"]].concat(), b"");
            let preview: Value = serde_json::from_slice(&preview.stdout).unwrap();
            let file = &preview["files"][0];
            assert_eq!(file["is_streaming"], mode == "--streaming", "{args:?}");
            let changes: Vec<_> = file["changes"]
                .as_array()
                .unwrap()
                .iter()
                .filter(|change| {
                    matches!(change["change_type"].as_str(), Some("added" | "modified"))
                })
                .map(|change| change["content"].as_str().unwrap())
                .collect();
            let expected_changes: Vec<_> =
                text.into_iter().flat_map(|text| text.split('\n')).collect();
            assert_eq!(changes, expected_changes, "{args:?}");
            assert_eq!(fs::read(&path).unwrap(), input, "{args:?}");

            execute(&[args.as_slice(), &["input"]].concat(), b"");
            assert_eq!(fs::read(&path).unwrap(), expected, "{args:?}");
        }
    }
}

fn gnu_text_output(
    dir: &Path,
    locale: &str,
    dialect: &str,
    source: &[&str],
    input: &[u8],
    file: Option<&str>,
) -> Option<Output> {
    std::env::var_os("SEDX_REQUIRE_GNU_SED")?;
    let program = std::env::var_os("SEDX_GNU_SED").unwrap_or_else(|| "sed".into());
    let mut command = Command::new(program);
    command
        .arg("--sandbox")
        .args((dialect == "-E").then_some("-E"))
        .args(source)
        .args(file);
    Some(run(&mut command, dir, locale, input).unwrap())
}

#[test]
fn ranged_append_and_insert_stop_at_a_script_line_boundary() {
    let dir = tempdir().unwrap();
    let dir = dir.path();
    let input = b"1\n2\n3\n";
    for (script, next, expected) in [
        (r"1,2a\X;d", None, b"1\nX;d\n2\nX;d\n3\n".as_slice()),
        (r"1,2i\X;d", None, b"X;d\n1\nX;d\n2\n3\n".as_slice()),
        (r"1,2a\X;}", Some("3d"), b"1\nX;}\n2\nX;}\n".as_slice()),
        ("1,2a\\", Some("X;d"), b"1\nX;d\n2\nX;d\n3\n".as_slice()),
        (
            "1,2{\n1,2i\\\nX;}\n}\n3d",
            None,
            b"X;}\n1\nX;}\n2\n".as_slice(),
        ),
        ("1,2a\\X\\\nY\n3d", None, b"1\nX\nY\n2\nX\nY\n".as_slice()),
    ] {
        for dialect in ["-B", "-E"] {
            let mut args = vec![dialect, "-e", script];
            if let Some(next) = next {
                args.extend(["-e", next]);
            }
            check_gnu_side_effect_script(dir, dialect, &args[1..], input, expected);
            assert_eq!(
                contract_command_with_input(dir, &args, input).stdout,
                expected,
                "{args:?}"
            );
            for mode in ["--streaming", "--no-streaming"] {
                fs::write(dir.join("input"), input).unwrap();
                let command = [
                    args.clone(),
                    vec![mode, "--force", "--no-backup", "--json", "input"],
                ]
                .concat();
                let output = contract_command(dir, &command);
                let doc: Value = serde_json::from_slice(&output.stdout).unwrap();
                let additions: Vec<_> = doc["files"][0]["changes"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .filter(|change| change["change_type"] == "added")
                    .map(|change| change["content"].as_str().unwrap())
                    .collect();
                let text: Vec<_> = std::str::from_utf8(expected)
                    .unwrap()
                    .lines()
                    .filter(|line| matches!(line.chars().next(), Some('X' | 'Y')))
                    .collect();
                assert_eq!(additions, text, "{command:?}");
                assert_eq!(
                    fs::read(dir.join("input")).unwrap(),
                    expected,
                    "{command:?}"
                );
            }
        }
    }
}

fn check_gnu_side_effect_script(
    dir: &Path,
    dialect: &str,
    args: &[&str],
    input: &[u8],
    expected: &[u8],
) {
    if std::env::var_os("SEDX_REQUIRE_GNU_SED").is_none() {
        return;
    }
    let program = std::env::var_os("SEDX_GNU_SED").unwrap_or_else(|| "sed".into());
    let mut command = Command::new(program);
    command.args((dialect == "-E").then_some("-E")).args(args);
    let output = run(&mut command, dir, "C", input).unwrap();
    assert!(output.status.success(), "{args:?}: {output:?}");
    assert!(output.stderr.is_empty(), "{args:?}: {output:?}");
    assert_eq!(output.stdout, expected, "{args:?}");
}

#[test]
fn rejects_malformed_transliteration_before_writing() {
    let bad_scripts = [
        ("y", "missing delimiter"),
        ("y/a", "unterminated"),
        ("y/a/b", "unterminated"),
        ("y/a/b\n/", "unterminated"),
        ("y/a/b/p", "unexpected content"),
        ("y/a/b/\r\np", "unexpected content"),
        ("y/aa/b/", "different lengths"),
        ("y🍐a🍐b🍐", "not a single-byte character"),
    ];
    let input = b"a\nb";
    for dialect in [Dialect::Bre, Dialect::Ere] {
        for (script, message) in bad_scripts {
            if std::env::var_os("SEDX_REQUIRE_GNU_SED").is_some() {
                let program = std::env::var_os("SEDX_GNU_SED").unwrap_or_else(|| "sed".into());
                let dir = tempdir().unwrap();
                let mut reference = Command::new(program);
                reference
                    .args(dialect.gnu_flag())
                    .args(["--sandbox", "-e", script]);
                let output = run(&mut reference, dir.path(), "en_US.utf8", input).unwrap();
                assert_eq!(output.status.code(), Some(1), "{script:?}: {output:?}");
                assert!(output.stdout.is_empty(), "{script:?}: {output:?}");
            }
            for mode in MODES {
                let dir = tempdir().unwrap();
                let file = dir.path().join("input");
                let home = dir.path().join("state");
                fs::write(&file, input).unwrap();
                let mut command = common::sedx_isolated(&home);
                command.args([dialect.sedx_flag(), "-e", script]);
                if let Some(flag) = mode.flag() {
                    command.args([flag, "input"]);
                }
                let output = run(&mut command, dir.path(), "en_US.utf8", input).unwrap();
                assert_eq!(output.status.code(), Some(1), "{script:?}: {output:?}");
                assert!(output.stdout.is_empty(), "{script:?}: {output:?}");
                assert!(
                    String::from_utf8_lossy(&output.stderr).contains(message),
                    "{script:?}: {output:?}",
                );
                assert_eq!(fs::read(file).unwrap(), input);
                assert!(!home.join(".sedx/backups").exists());
            }
        }
    }
}

#[test]
#[cfg(all(target_os = "linux", target_env = "gnu"))]
fn transliteration_uses_libc_character_boundaries() {
    let locales = tempdir().unwrap();
    let euc_jp = "ja_JP.EUC-JP";
    let generated = Command::new("localedef")
        .args(["--no-archive", "-i", "ja_JP", "-f", "EUC-JP"])
        .arg(locales.path().join(euc_jp))
        .timeout(std::time::Duration::from_secs(5))
        .output();
    type LocaleCase = (
        &'static str,
        &'static str,
        &'static [u8],
        Option<&'static [u8]>,
    );
    let mut cases: Vec<LocaleCase> = vec![
        ("C", "y/aa/12/", b"aa", Some(b"22")),
        ("en_US.utf8", "y/aa/12/", b"aa", Some(b"11")),
        (
            "en_US.utf8",
            r"y/\xC3\xA9/X/",
            b"\xc3\xa9\xc3\n",
            Some(b"XX\n"),
        ),
        ("en_US.utf8", r"y/\xE2\x82/AB/", b"\xe2\x82", Some(b"AB")),
        (
            "en_US.utf8",
            r"y/\xF4\x90\x80\x80/X/",
            b"\xf4\x90\x80\x80\n",
            Some(b"X\n"),
        ),
        (
            "en_US.utf8",
            r"y/\xF8\x88\x80\x80\x80/X/",
            b"\xf8\x88\x80\x80\x80\n",
            Some(b"X\n"),
        ),
    ];
    if generated
        .as_ref()
        .is_ok_and(|output| output.status.success())
    {
        cases.extend([
            (
                euc_jp,
                r"y/\xA4\xA2/X/",
                &b"\xa4\xa2\n"[..],
                Some(&b"X\n"[..]),
            ),
            (euc_jp, r"y/\xA4\xA2/XY/", &b"\xa4\xa2\n"[..], None),
            (
                euc_jp,
                r"y/X/\xA4\xA2/",
                &b"X\n"[..],
                Some(&b"\xa4\xa2\n"[..]),
            ),
            (
                euc_jp,
                r"y/\xA4/X/",
                &b"\xa4\xa2\n"[..],
                Some(&b"\xa4\xa2\n"[..]),
            ),
            (
                euc_jp,
                r"y/\x8F\xA2\xAF/X/",
                &b"\x8f\xa2\xaf\n"[..],
                Some(&b"X\n"[..]),
            ),
            (
                euc_jp,
                r"y/\xA4\xA2\xA4\xA2/XY/",
                &b"\xa4\xa2\xa4\n"[..],
                Some(&b"XX\n"[..]),
            ),
        ]);
    } else {
        eprintln!("Skipping EUC-JP transliteration cases: localedef unavailable: {generated:?}");
    }

    for (locale, script, input, expected) in cases {
        let status = i32::from(expected.is_none());
        for dialect in [Dialect::Bre, Dialect::Ere] {
            let label = format!("{locale} {dialect:?} {script}");
            if std::env::var_os("SEDX_REQUIRE_GNU_SED").is_some() {
                let program = std::env::var_os("SEDX_GNU_SED").unwrap_or_else(|| "sed".into());
                let mut reference = Command::new(program);
                reference
                    .args(dialect.gnu_flag())
                    .args(["--sandbox", "-e", script]);
                if locale == euc_jp {
                    reference.env("LOCPATH", locales.path());
                }
                let output = run(&mut reference, locales.path(), locale, input).unwrap();
                assert_eq!(
                    output.status.code(),
                    Some(status),
                    "GNU sed {label}: {output:?}"
                );
                assert_eq!(
                    output.stdout,
                    expected.unwrap_or_default(),
                    "GNU sed {label}"
                );
            }
            for mode in MODES {
                let dir = tempdir().unwrap();
                let file = dir.path().join("input");
                let home = dir.path().join("state");
                let mut command = common::sedx_isolated(&home);
                command.args([dialect.sedx_flag(), "-e", script]);
                if locale == euc_jp {
                    command.env("LOCPATH", locales.path());
                }
                if let Some(flag) = mode.flag() {
                    fs::write(&file, input).unwrap();
                    command.args([flag, "--json", "input"]);
                }
                let output = run(&mut command, dir.path(), locale, input).unwrap();
                assert_eq!(
                    output.status.code(),
                    Some(status),
                    "{label} {mode:?}: {output:?}"
                );
                if let Some(flag) = mode.flag() {
                    assert_eq!(
                        fs::read(&file).unwrap(),
                        expected.unwrap_or(input),
                        "{label} {mode:?}"
                    );
                    if expected.is_some() {
                        let report: Value = serde_json::from_slice(&output.stdout).unwrap();
                        assert_eq!(
                            report["files"][0]["is_streaming"],
                            flag == "--streaming",
                            "{label}"
                        );
                    } else {
                        assert!(!home.join(".sedx/backups").exists(), "{label}");
                    }
                } else {
                    assert_eq!(output.stdout, expected.unwrap_or_default(), "{label}");
                }
                if expected.is_none() {
                    assert!(
                        String::from_utf8_lossy(&output.stderr).contains("different lengths"),
                        "{label}: {output:?}"
                    );
                }
            }
        }
    }
}

#[test]
fn transliteration_preview_apply_and_rollback_preserve_source_bytes() {
    // N joins the first two records with LF. y maps that LF to a colon
    // and changes each Cyrillic я to a crab. GNU sed preserves the missing
    // final LF on the joined pattern space.
    let script = r"N;y/\nя/:🦀/";
    let input = "яa\nbя".as_bytes();
    let expected = "🦀a:b🦀".as_bytes();
    for flag in ["--streaming", "--no-streaming"] {
        let dir = tempdir().unwrap();
        let file = dir.path().join("input");
        let home = dir.path().join("state");
        fs::write(&file, input).unwrap();
        let execute = |args: &[&str]| {
            let output = run(
                common::sedx_isolated(&home).args(args),
                dir.path(),
                "en_US.utf8",
                b"",
            )
            .unwrap();
            assert!(output.status.success(), "{args:?}: {output:?}");
            output.stdout
        };
        let args = ["-E", flag, "--json", "-e", script, "input"];
        let mut preview_args = args.to_vec();
        preview_args.push("--dry-run");
        let preview: Value = serde_json::from_slice(&execute(&preview_args)).unwrap();
        assert_eq!(fs::read(&file).unwrap(), input);
        assert!(!home.join(".sedx/backups").exists());

        let applied: Value = serde_json::from_slice(&execute(&args)).unwrap();
        assert_eq!(applied["files"], preview["files"]);
        assert_eq!(applied["files"][0]["is_streaming"], flag == "--streaming");
        assert_eq!(fs::read(&file).unwrap(), expected);

        execute(&["rollback"]);
        assert_eq!(fs::read(&file).unwrap(), input);
    }
}

#[test]
fn substitution_distinguishes_bare_cr_from_crlf() {
    let dir = tempdir().unwrap();
    let dir = dir.path();
    let input = b"11\n2\n3\n";
    fs::write(dir.join("bare-cr.sed"), b"s/1/X/\r").unwrap();
    fs::write(dir.join("crlf.sed"), b"s/1/X/\r\n").unwrap();

    let first = Some(b"X1\n2\n3\n".as_slice());
    let all = Some(b"XX\n2\n3\n".as_slice());
    let cases: &[(&[&str], Option<&[u8]>)] = &[
        (&["-e", "s/1/X/"], first),
        (&["-e", "s/1/X/\n"], first),
        (&["-e", "s/1/X/g \t"], all),
        (&["-e", "s/1/X/\r\n"], first),
        (&["-e", "s/1/X/g \t\r\n"], all),
        (&["-e", "{s/1/X/\r\n};s/2/Y/"], Some(b"X1\nY\n3\n")),
        (&["-e", "s/1/X/\r\n", "-e", "s/2/Y/"], Some(b"X1\nY\n3\n")),
        (&["-f", "crlf.sed", "-e", "s/2/Y/"], Some(b"X1\nY\n3\n")),
        (&["-e", "s/1/X\r/"], Some(b"X\r1\n2\n3\n")),
        (&["-e", "s\r1\rX\r\n"], first),
        (&["-e", "s/1/X/\r"], None),
        (&["-e", "s/1/X/g\r"], None),
        (&["-e", "s/1/X/\r \n"], None),
        (&["-e", "s/1/X/\r\r\n"], None),
        (&["-e", "{s/1/X/\r}"], None),
        (&["-e", "s/1/X/;s/2/Y/\r"], None),
        (&["-e", "s/1/X/\r", "-e", "s/2/Y/"], None),
        (&["-f", "bare-cr.sed", "-e", "s/2/Y/"], None),
    ];

    for dialect in [Dialect::Bre, Dialect::Ere] {
        for &(args, expected) in cases {
            let code = if expected.is_some() { 0 } else { 1 };
            if std::env::var_os("SEDX_REQUIRE_GNU_SED").is_some() {
                let program = std::env::var_os("SEDX_GNU_SED").unwrap_or_else(|| "sed".into());
                let output = run(
                    Command::new(program)
                        .args(dialect.gnu_flag())
                        .arg("--sandbox")
                        .args(args),
                    dir,
                    "C",
                    input,
                )
                .unwrap();
                assert_eq!(output.status.code(), Some(code), "{args:?}: {output:?}");
                assert_eq!(output.stdout, expected.unwrap_or_default(), "{args:?}");
                if expected.is_none() {
                    assert!(
                        String::from_utf8_lossy(&output.stderr).contains("unknown option to 's'")
                    );
                } else {
                    assert!(output.stderr.is_empty(), "{output:?}");
                }
            }

            for mode in MODES {
                let mut command = common::sedx_isolated(&dir.join("state"));
                command.arg(dialect.sedx_flag()).args(args);
                let file = dir.join("input");
                let stdin = if let Some(flag) = mode.flag() {
                    fs::write(&file, input).unwrap();
                    command.args([flag, "--force", "--no-backup", "--json", "input"]);
                    b"".as_slice()
                } else {
                    input
                };
                let output = run(&mut command, dir, "C", stdin).unwrap();
                let label = format!("{dialect:?} {mode:?} {args:?}");
                assert_eq!(output.status.code(), Some(code), "{label}: {output:?}");
                if expected.is_none() {
                    let (sources, _) = args.as_chunks::<2>();
                    let expression = sources
                        .iter()
                        .map(|&[flag, source]| if flag == "-f" { "s/1/X/\r" } else { source })
                        .collect::<Vec<_>>()
                        .join("\n");
                    assert_startup_stdout(&output, mode, &expression);
                    assert!(
                        String::from_utf8_lossy(&output.stderr)
                            .contains(r"unknown substitution flag '\r'"),
                        "{label}: {output:?}"
                    );
                } else {
                    assert!(output.stderr.is_empty(), "{label}: {output:?}");
                }
                if mode.flag().is_some() {
                    assert_eq!(
                        fs::read(&file).unwrap(),
                        expected.unwrap_or(input),
                        "{label}"
                    );
                    if expected.is_some() {
                        let report: Value = serde_json::from_slice(&output.stdout).unwrap();
                        assert_eq!(
                            report["files"][0]["is_streaming"],
                            matches!(mode, Mode::Streaming),
                            "{label}"
                        );
                    }
                    fs::remove_file(file).unwrap();
                } else {
                    assert_eq!(output.stdout, expected.unwrap_or_default(), "{label}");
                }
            }
        }
    }
}

#[test]
fn list_rejects_extra_operands_before_output_or_file_edits() {
    let dir = tempdir().unwrap();
    let dir = dir.path();
    let input = b"a\n";
    for script in ["s/a/A/;l -1", "l+3", "l 1 2", "l 2p", "l٣", "l\r\n"] {
        let source = ["-n", "-e", script];
        for dialect in ["-B", "-E"] {
            for mode in MODES {
                fs::write(dir.join("input"), input).unwrap();
                let file = mode.flag().map(|_| "input");
                let stdin = if file.is_some() { &[][..] } else { input };
                if let Some(gnu) = gnu_text_output(dir, "C", dialect, &source, stdin, file) {
                    assert_eq!(gnu.status.code(), Some(1), "{script:?}");
                    assert!(gnu.stdout.is_empty(), "{script:?}");
                    assert!(String::from_utf8_lossy(&gnu.stderr).contains("extra characters"));
                }
                let mut cmd = common::sedx_isolated(&dir.join("state"));
                cmd.arg(dialect).args(source).args(mode.flag()).args(file);
                let actual = run(&mut cmd, dir, "C", stdin).unwrap();
                assert_eq!(actual.status.code(), Some(1), "{script:?}");
                assert!(actual.stdout.is_empty(), "{script:?}");
                assert!(String::from_utf8_lossy(&actual.stderr).contains("extra characters"));
                assert_eq!(fs::read(dir.join("input")).unwrap(), input);
                assert!(!dir.join("state/.sedx/backups").exists());
            }
        }
    }
}

#[test]
fn list_uses_cli_width_for_each_script_source() {
    let dir = tempdir().unwrap();
    let input = b"abcdef\n";
    fs::write(dir.path().join("list.sed"), b"l 0\n").unwrap();
    let args = [
        "-n", "-l2", "-l", "5", "-e", "l", "-f", "list.sed", "-e", "l",
    ];
    let expected = b"abcd\\\nef$\nabcdef$\nabcd\\\nef$\n";
    if let Some(gnu) = gnu_text_output(dir.path(), "C", "-B", &args, input, None) {
        assert!(gnu.status.success() && gnu.stderr.is_empty());
        assert_eq!(gnu.stdout, expected);
    }
    for dialect in [None, Some("-B"), Some("-E")] {
        let args: Vec<_> = dialect.into_iter().chain(args).collect();
        let actual = contract_command_with_input(dir.path(), &args, input);
        assert_eq!(actual.stdout, expected);
    }
}

#[test]
fn list_reports_in_file_order_through_preview_apply_and_restore() {
    for mode in ["--streaming", "--no-streaming"] {
        let dir = tempdir().unwrap();
        let dir = dir.path();
        let backups = dir.join("state/.sedx/backups");
        let files = [("one", b"a\tb\n"), ("two", b"a\\c\n")];
        for (name, input) in files {
            fs::write(dir.join(name), input).unwrap();
        }

        let read_only = contract_command(dir, &[mode, "-n", "-l", "0", "1l", "one", "two"]);
        let text = String::from_utf8(read_only.stdout).unwrap();
        let one = dir.join("one").canonicalize().unwrap();
        let two = dir.join("two").canonicalize().unwrap();
        let expected = format!("{}\na\\tb$\n{}\na\\\\c$\n", one.display(), two.display());
        assert!(text.starts_with(&expected), "{text:?}");
        assert!(!backups.exists());
        for (name, input) in files {
            assert_eq!(fs::read(dir.join(name)).unwrap(), input);
        }

        let args = [mode, "--json", "-e", "1{l;s/a/A/;l;}", "one", "two"];
        let preview_args = [&["--dry-run"][..], &args].concat();
        let preview: Value =
            serde_json::from_slice(&contract_command(dir, &preview_args).stdout).unwrap();
        for (name, input) in files {
            assert_eq!(fs::read(dir.join(name)).unwrap(), input);
        }
        assert!(!backups.exists());

        let apply: Value = serde_json::from_slice(&contract_command(dir, &args).stdout).unwrap();
        assert_eq!(apply["files"], preview["files"]);
        for (index, (name, before, after, listed)) in [
            ("one", "a\tb", "A\tb", ["a\\tb$", "A\\tb$"]),
            ("two", "a\\c", "A\\c", ["a\\\\c$", "A\\\\c$"]),
        ]
        .into_iter()
        .enumerate()
        {
            let file = &apply["files"][index];
            assert_eq!(file["is_streaming"], mode == "--streaming");
            assert_eq!(file["printed_lines"], json!(listed));
            assert_eq!(file["changes"].as_array().unwrap().len(), 1);
            assert_eq!(file["changes"][0]["old_content"], before);
            assert_eq!(file["changes"][0]["content"], after);
            assert_eq!(
                fs::read(dir.join(name)).unwrap(),
                format!("{after}\n").as_bytes()
            );
        }
        assert!(backups.exists());
        contract_command(dir, &["rollback"]);
        for (name, input) in files {
            assert_eq!(fs::read(dir.join(name)).unwrap(), input);
        }
    }
}

#[test]
fn list_does_not_change_quiet_file_selection() {
    let input = b"a\nb\n";
    for (script, selection, stdout, printed, deleted) in [
        ("/z/p;l", "/z/p", "a$\nb$\n", &["a$", "b$"][..], 2),
        ("l;/z/p", "/z/p", "a$\nb$\n", &["a$", "b$"], 2),
        ("1{l;/z/P;}", "1{/z/P;}", "a$\n", &["a$"], 2),
        ("2l;/z/P", "/z/P", "b$\n", &["b$"], 2),
        ("3l;s/z/Z/p", "s/z/Z/p", "", &[], 2),
        ("s/z/Z/p;1l", "s/z/Z/p", "a$\n", &["a$"], 2),
        ("l;s/z/Z/", "s/z/Z/", "a$\nb$\n", &["a$", "b$"], 2),
        ("l;/z/d", "/z/d", "a$\nb$\n", &["a$", "b$"], 2),
        (r"l;/z/c\X", r"/z/c\X", "a$\nb$\n", &["a$", "b$"], 2),
        ("1{l};/z/{d}", "/z/{d}", "a$\n", &["a$"], 2),
        ("l;/b/p", "/b/p", "a$\nb$\nb\n", &["a$", "b$", "b"], 1),
        ("/b/P;l", "/b/P", "a$\nb\nb$\n", &["a$", "b", "b$"], 1),
        ("1{l;s/a/A/p;}", "1{s/a/A/p;}", "a$\nA\n", &["a$", "A"], 1),
    ] {
        for dialect in ["-B", "-E"] {
            let args = ["-n", script];
            for mode in ["--streaming", "--no-streaming"] {
                let dir = tempdir().unwrap();
                let dir = dir.path();
                let path = dir.join("input");
                let backups = dir.join("state/.sedx/backups");
                fs::write(&path, input).unwrap();

                if let Some(gnu) = gnu_text_output(dir, "C", dialect, &args, b"", Some("input")) {
                    assert!(gnu.status.success() && gnu.stderr.is_empty(), "{script}");
                    assert_eq!(gnu.stdout, stdout.as_bytes(), "{script}");
                }
                let stdin = contract_command_with_input(dir, &[dialect, "-n", script], input);
                assert_eq!(stdin.stdout, stdout.as_bytes(), "{script}");
                let expected_file =
                    contract_command_with_input(dir, &[dialect, "-n", selection], input).stdout;
                if let Some(gnu) =
                    gnu_text_output(dir, "C", dialect, &["-n", selection], b"", Some("input"))
                {
                    assert!(gnu.status.success() && gnu.stderr.is_empty(), "{selection}");
                    assert_eq!(gnu.stdout, expected_file, "{selection}");
                }

                let preview: Value = serde_json::from_slice(
                    &contract_command(
                        dir,
                        &[dialect, mode, "-n", "--dry-run", "--json", script, "input"],
                    )
                    .stdout,
                )
                .unwrap();
                let file = &preview["files"][0];
                assert_eq!(file["is_streaming"], mode == "--streaming");
                assert_eq!(file["printed_lines"], json!(printed), "{script} {mode}");
                assert_eq!(file["summary"]["deleted"], deleted, "{script} {mode}");
                assert_eq!(fs::read(&path).unwrap(), input);
                assert!(!backups.exists());

                let apply: Value = serde_json::from_slice(
                    &contract_command(dir, &[dialect, mode, "-n", "--json", script, "input"])
                        .stdout,
                )
                .unwrap();
                assert_eq!(apply["files"], preview["files"], "{script} {mode}");
                assert_eq!(fs::read(&path).unwrap(), expected_file, "{script} {mode}");
                assert!(backups.exists());
                contract_command(dir, &["rollback"]);
                assert_eq!(fs::read(&path).unwrap(), input, "{script} {mode}");
            }
        }
    }
}

#[test]
fn list_cli_width_matches_gnu_signed_decimal_prefix() {
    let dir = tempdir().unwrap();
    let dir = dir.path();
    let input = b"abcdef\n";
    for (width, expected) in [
        ("5", "abcd\\\nef$"),
        ("+5", "abcd\\\nef$"),
        (" 5", "abcd\\\nef$"),
        ("\t5", "abcd\\\nef$"),
        ("\n5", "abcd\\\nef$"),
        ("\x0b5", "abcd\\\nef$"),
        ("\x0c5", "abcd\\\nef$"),
        ("\r5", "abcd\\\nef$"),
        (" \t\x0b+5tail", "abcd\\\nef$"),
        ("\x0b-5", "abcdef$"),
        ("\x0b0", "abcdef$"),
        ("\x0b", "abcdef$"),
        ("\u{a0}5", "abcdef$"),
        ("0", "abcdef$"),
        ("-0", "abcdef$"),
        ("-5", "abcdef$"),
        ("9223372036854775807", "abcdef$"),
        ("9223372036854775808", "abcdef$"),
        ("-9223372036854775808", "abcdef$"),
        ("-9223372036854775809", "abcdef$"),
        ("-18446744073709551611", "abcdef$"),
        ("-18446744073709551614", "abcdef$"),
        ("-18446744073709551615", "abcdef$"),
        ("-18446744073709551616", "abcdef$"),
    ] {
        let long = format!("--line-length={width}");
        for opt in [&["-l", width][..], &[long.as_str()]] {
            let args = [&["-n"][..], opt, &["l"]].concat();
            let expected_stdout = format!("{expected}\n");
            if let Some(gnu) = gnu_text_output(dir, "C", "-B", &args, input, None) {
                assert!(gnu.status.success() && gnu.stderr.is_empty(), "{opt:?}");
                assert_eq!(gnu.stdout, expected_stdout.as_bytes(), "{opt:?}");
            }
            let stdin_args = [&["-B"][..], &args].concat();
            let actual = contract_command_with_input(dir, &stdin_args, input);
            assert_eq!(actual.stdout, expected_stdout.as_bytes(), "{opt:?}");

            let file = dir.join("input");
            fs::write(&file, input).unwrap();
            for mode in ["--streaming", "--no-streaming"] {
                let args = [&[mode, "--json"][..], &stdin_args, &["input"]].concat();
                let report: Value =
                    serde_json::from_slice(&contract_command(dir, &args).stdout).unwrap();
                assert_eq!(report["files"][0]["is_streaming"], mode == "--streaming");
                assert_eq!(
                    report["files"][0]["printed_lines"],
                    json!([expected]),
                    "{opt:?} {mode}"
                );
                assert_eq!(report["files"][0]["changes"], json!([]));
                assert_eq!(fs::read(&file).unwrap(), input);
                assert!(!dir.join("state/.sedx/backups").exists());
            }
        }
    }
}

#[test]
fn quit_exit_status_matches_gnu_sed() {
    let dir = tempdir().unwrap();
    let dir = dir.path();
    let gnu = std::env::var_os("SEDX_REQUIRE_GNU_SED")
        .map(|_| std::env::var_os("SEDX_GNU_SED").unwrap_or_else(|| "sed".into()));
    type QuitCase = (&'static str, &'static [u8], bool, i32, &'static [u8]);
    let cases: &[QuitCase] = &[
        ("q", b"a", false, 0, b"a\n"),
        ("Q", b"a\n", false, 0, b""),
        ("q5", b"a\n", false, 5, b"a\n"),
        ("Q5", b"a\n", false, 5, b""),
        ("q 005 # comment", b"a\n", false, 5, b"a\n"),
        ("q0", b"a\nb\n", false, 0, b"a\n"),
        ("q1", b"a\n", false, 1, b"a\n"),
        ("Q2", b"a\n", false, 2, b""),
        ("q127", b"a\n", false, 127, b"a\n"),
        ("Q255", b"a\n", false, 255, b""),
        ("q256", b"a\n", false, 0, b"a\n"),
        ("Q257", b"a\n", false, 1, b""),
        ("q2147483648", b"a\n", false, 255, b"a\n"),
        ("q18446744073709551616", b"a\n", false, 255, b"a\n"),
        ("2q5", b"a\nb\n", false, 5, b"a\nb\n"),
        ("2Q5", b"a\nb\n", false, 5, b"a\n"),
        ("3q5", b"a\nb\n", false, 0, b"a\nb\n"),
        ("2{/^b/{Q5}}", b"a\nb\n", false, 5, b"a\n"),
        ("/^a/!q5", b"a\nb", false, 5, b"a\nb\n"),
        ("q5;Q7", b"a\n", false, 5, b"a\n"),
        ("q5", b"", false, 0, b""),
        ("q5", b"a\n", true, 5, b""),
        ("p;q5", b"a\n", true, 5, b"a\n"),
        ("s/a/A/;q5;d", b"a\nb\n", false, 5, b"A\n"),
        ("a X\nq5", b"a", false, 5, b"a\nX\n"),
        ("a X\nQ5", b"a", false, 5, b""),
        ("n;q5", b"a", false, 0, b"a"),
        ("N;q5", b"a", false, 0, b"a"),
    ];
    for dialect in ["-B", "-E"] {
        for &(script, input, quiet, status, stdout) in cases {
            let args = quiet.then_some("-n").into_iter().chain(["-e", script]);
            let actual = run(
                common::sedx_isolated(&dir.join("state"))
                    .arg(dialect)
                    .args(args.clone()),
                dir,
                "C",
                input,
            )
            .unwrap();
            let check = |output: Output| {
                assert_eq!(
                    output.status.code(),
                    Some(status),
                    "{dialect} {script:?}: {output:?}"
                );
                assert!(output.stderr.is_empty(), "{dialect} {script:?}: {output:?}");
                assert_eq!(output.stdout, stdout, "{dialect} {script:?}");
            };
            check(actual);
            if let Some(gnu) = &gnu {
                let mut command = Command::new(gnu);
                command.args((dialect == "-E").then_some("-E")).args(args);
                check(run(&mut command, dir, "C", input).unwrap());
            }
        }
        for script in [
            "q-5", "Q+5", "q5x", "Q5 7", "1,2q5", "q\r", "q\x0b5", "q5;Qx",
        ] {
            fs::write(dir.join("input"), b"a\nb\n").unwrap();
            for mode in ["--streaming", "--no-streaming"] {
                let actual = run(
                    common::sedx_isolated(&dir.join("state"))
                        .args([dialect, mode, "-e", script, "input"]),
                    dir,
                    "C",
                    b"",
                )
                .unwrap();
                assert_eq!(actual.status.code(), Some(1), "{script:?}: {actual:?}");
                assert!(actual.stdout.is_empty(), "{actual:?}");
                assert!(!actual.stderr.is_empty(), "{actual:?}");
                assert_eq!(fs::read(dir.join("input")).unwrap(), b"a\nb\n");
            }
            if let Some(gnu) = &gnu {
                let mut command = Command::new(gnu);
                command
                    .args((dialect == "-E").then_some("-E"))
                    .args(["-e", script]);
                let actual = run(&mut command, dir, "C", b"a\nb\n").unwrap();
                assert_eq!(actual.status.code(), Some(1), "{script:?}: {actual:?}");
                assert!(actual.stdout.is_empty() && !actual.stderr.is_empty());
            }
        }
    }
}

#[test]
fn quit_finalizes_the_file_batch_and_preview() {
    for mode in ["--streaming", "--no-streaming"] {
        for dialect in ["-B", "-E"] {
            for (script, code, fallback, expected) in [
                ("s/a/A/;2{p;q5;}", 5, false, "A\nb\n"),
                ("s/a/A/;b end;:end;2Q7", 7, true, "A\n"),
                ("s/a/A/;2q0", 0, false, "A\nb\n"),
                ("2q256", 0, false, "a\nb\n"),
            ] {
                let dir = tempdir().unwrap();
                let dir = dir.path();
                fs::write(dir.join("first"), b"a\n").unwrap();
                fs::write(dir.join("stop"), b"a\nb\nc\n").unwrap();
                fs::write(dir.join("later"), b"a\nz\n").unwrap();
                let later_before = fs::metadata(dir.join("later")).unwrap();
                let backups = dir.join("state/.sedx/backups");
                if std::env::var_os("SEDX_REQUIRE_GNU_SED").is_some() {
                    let gnu = std::env::var_os("SEDX_GNU_SED").unwrap_or_else(|| "sed".into());
                    fs::write(dir.join("gnu-first"), b"a\n").unwrap();
                    fs::write(dir.join("gnu-stop"), b"a\nb\nc\n").unwrap();
                    fs::write(dir.join("gnu-later"), b"a\nz\n").unwrap();
                    let output = run(
                        Command::new(gnu)
                            .args((dialect == "-E").then_some("-E"))
                            .args(["-i", "-e", script, "gnu-first", "gnu-stop", "gnu-later"]),
                        dir,
                        "C",
                        b"",
                    )
                    .unwrap();
                    assert_eq!(output.status.code(), Some(code), "{script}: {output:?}");
                    assert!(output.stdout.is_empty() && output.stderr.is_empty());
                    assert_eq!(fs::read(dir.join("gnu-later")).unwrap(), b"a\nz\n");
                    // GNU sed -i writes explicit p output into the file.
                    let gnu_bytes = match script {
                        "s/a/A/;2{p;q5;}" => "A\nb\nb\n",
                        _ => expected,
                    };
                    assert_eq!(
                        fs::read(dir.join("gnu-stop")).unwrap(),
                        gnu_bytes.as_bytes()
                    );
                }
                for preview in [true, false] {
                    let output = run(
                        common::sedx_isolated(&dir.join("state"))
                            .args([mode, dialect, "--json", "--jobs", "2"])
                            .args(preview.then_some("--dry-run"))
                            .args(["-e", script, "first", "stop", "later", "missing"]),
                        dir,
                        "C",
                        b"",
                    )
                    .unwrap();
                    assert_eq!(output.status.code(), Some(code), "{script}: {output:?}");
                    assert!(output.stderr.is_empty(), "{output:?}");
                    let report: Value = serde_json::from_slice(&output.stdout).unwrap();
                    let files = report["files"].as_array().unwrap();
                    assert_eq!(files.len(), 2, "{report}");
                    assert!(files[0]["path"].as_str().unwrap().ends_with("first"));
                    assert!(files[1]["path"].as_str().unwrap().ends_with("stop"));
                    assert_eq!(files[1]["is_streaming"], mode == "--streaming" && !fallback);
                    assert_eq!(
                        files[1]["printed_lines"],
                        if script.contains("p;") {
                            json!(["b"])
                        } else {
                            json!([])
                        }
                    );
                    assert_eq!(
                        fs::read(dir.join("stop")).unwrap(),
                        if preview {
                            b"a\nb\nc\n"
                        } else {
                            expected.as_bytes()
                        }
                    );
                    assert_eq!(fs::read(dir.join("later")).unwrap(), b"a\nz\n");
                    assert_eq!(
                        fs::metadata(dir.join("later")).unwrap().modified().unwrap(),
                        later_before.modified().unwrap()
                    );
                    if preview {
                        assert!(!backups.exists());
                    }
                }
                {
                    assert_eq!(
                        fs::read(dir.join("first")).unwrap(),
                        if script.starts_with('s') {
                            b"A\n"
                        } else {
                            b"a\n"
                        }
                    );
                    let operation = fs::read_dir(backups)
                        .unwrap()
                        .map(Result::unwrap)
                        .find(|entry| entry.path().is_dir())
                        .unwrap()
                        .path();
                    let metadata: Value = serde_json::from_slice(
                        &fs::read(operation.join("operation.json")).unwrap(),
                    )
                    .unwrap();
                    contract_command(dir, &["rollback", metadata["id"].as_str().unwrap()]);
                    assert_eq!(fs::read(dir.join("first")).unwrap(), b"a\n");
                    assert_eq!(fs::read(dir.join("stop")).unwrap(), b"a\nb\nc\n");
                }
            }
        }
    }
}

#[test]
fn genuine_file_errors_take_precedence_over_a_quit_status() {
    let dir = tempdir().unwrap();
    let dir = dir.path();
    fs::write(dir.join("input"), b"a\n").unwrap();
    fs::create_dir(dir.join("directory")).unwrap();
    for mode in ["--streaming", "--no-streaming"] {
        for (operands, code, stderr) in [
            (["missing", "input"], 2, true),
            (["input", "missing"], 5, false),
            (["input", "directory"], 5, false),
            (["directory", "input"], 1, true),
        ] {
            let output = run(
                common::sedx_isolated(&dir.join("state"))
                    .args(["-B", mode, "q5"])
                    .args(operands),
                dir,
                "C",
                b"",
            )
            .unwrap();
            assert_eq!(output.status.code(), Some(code), "{operands:?}: {output:?}");
            assert_eq!(!output.stderr.is_empty(), stderr, "{output:?}");
        }
    }
}

#[test]
fn quit_flushes_side_outputs_before_returning_the_requested_status() {
    for mode in ["--streaming", "--no-streaming"] {
        let dir = tempdir().unwrap();
        let dir = dir.path();
        fs::write(dir.join("input"), b"a\nb\n").unwrap();
        fs::write(dir.join("later"), b"c\n").unwrap();
        let script = "w output\nq5";
        for preview in [true, false] {
            let output = run(
                common::sedx_isolated(&dir.join("state"))
                    .args(["-B", mode, "--json", "--jobs", "2"])
                    .args(preview.then_some("--dry-run"))
                    .args(["-e", script, "input", "later"]),
                dir,
                "C",
                b"",
            )
            .unwrap();
            assert_eq!(output.status.code(), Some(5), "{output:?}");
            assert!(output.stderr.is_empty(), "{output:?}");
            let report: Value = serde_json::from_slice(&output.stdout).unwrap();
            assert_eq!(report["files"].as_array().unwrap().len(), 1);
            assert_eq!(report["files"][0]["is_streaming"], false);
            if preview {
                assert!(!dir.join("output").exists());
            } else {
                assert_eq!(fs::read(dir.join("output")).unwrap(), b"a\n");
            }
            assert_eq!(
                fs::read(dir.join("input")).unwrap(),
                if preview { &b"a\nb\n"[..] } else { &b"a\n"[..] }
            );
            assert_eq!(fs::read(dir.join("later")).unwrap(), b"c\n");
        }
    }
}

#[cfg(target_os = "linux")]
#[test]
fn quit_protects_positional_inputs_beyond_the_first_bad_operand() {
    let dir = tempdir().unwrap();
    let dir = dir.path();
    fs::create_dir(dir.join("directory")).unwrap();
    fs::write(dir.join("input"), b"a\nb\n").unwrap();
    fs::write(dir.join("later"), b"keep\n").unwrap();
    fs::hard_link(dir.join("later"), dir.join("alias")).unwrap();
    for dialect in ["-B", "-E"] {
        for mode in ["--streaming", "--no-streaming"] {
            for jobs in [&[][..], &["--jobs", "2"][..]] {
                for (script, code) in [
                    ("w later\nq5", 1),
                    ("W alias\nq5", 1),
                    ("s/a/A/w alias\nq5", 1),
                    ("q5\nw later", 5),
                    ("q5\ns/a/A/w alias", 5),
                    ("q5\nw absent", 5),
                    ("w absent\nq5", 1),
                ] {
                    fs::write(dir.join("input"), b"a\nb\n").unwrap();
                    let output = run(
                        common::sedx_isolated(&dir.join("state"))
                            .args([dialect, mode, "--json"])
                            .args(jobs)
                            .args(["-e", script, "input", "directory", "later", "absent"]),
                        dir,
                        "C",
                        b"",
                    )
                    .unwrap();
                    assert_eq!(output.status.code(), Some(code), "{script}: {output:?}");
                    assert_eq!(output.stderr.is_empty(), code == 5, "{script}: {output:?}");
                    if code == 1 {
                        assert!(
                            String::from_utf8_lossy(&output.stderr)
                                .contains("Script output refers to an input file"),
                            "{script}: {output:?}"
                        );
                    }
                    let report: Value = serde_json::from_slice(&output.stdout).unwrap();
                    assert_eq!(
                        report["files"].as_array().unwrap().len(),
                        usize::from(code == 5)
                    );
                    assert_eq!(
                        fs::read(dir.join("input")).unwrap(),
                        if code == 5 {
                            &b"a\n"[..]
                        } else {
                            &b"a\nb\n"[..]
                        }
                    );
                    assert_eq!(fs::read(dir.join("later")).unwrap(), b"keep\n");
                    assert_eq!(fs::read(dir.join("alias")).unwrap(), b"keep\n");
                    assert!(!dir.join("absent").exists());
                }
            }
        }
    }
}

#[cfg(target_os = "linux")]
#[test]
fn quit_defers_reading_positional_inputs_until_reached() {
    use std::os::unix::fs::PermissionsExt;

    let dir = tempdir().unwrap();
    let dir = dir.path();
    fs::write(dir.join("input"), b"a\nb\n").unwrap();
    let unreadable = dir.join("unreadable");
    fs::write(&unreadable, b"keep\n").unwrap();
    fs::set_permissions(&unreadable, fs::Permissions::from_mode(0o200)).unwrap();
    if File::open(&unreadable).is_ok() {
        return; // A privileged runner can read a write-only file.
    }
    fs::hard_link(&unreadable, dir.join("alias")).unwrap();
    for dialect in ["-B", "-E"] {
        for mode in ["--streaming", "--no-streaming"] {
            for jobs in [&[][..], &["--jobs", "2"][..]] {
                for preview in [false, true] {
                    for reached in [false, true] {
                        fs::write(dir.join("input"), b"a\nb\n").unwrap();
                        let operands = if reached {
                            ["unreadable", "input"]
                        } else {
                            ["input", "unreadable"]
                        };
                        let output = run(
                            common::sedx_isolated(&dir.join("state"))
                                .args([dialect, mode, "--json"])
                                .args(jobs)
                                .args(preview.then_some("--dry-run"))
                                .args(["-e", "w output\nq5"])
                                .args(operands),
                            dir,
                            "C",
                            b"",
                        )
                        .unwrap();
                        assert_eq!(
                            output.status.code(),
                            Some(if reached { 1 } else { 5 }),
                            "{output:?}"
                        );
                        assert_eq!(output.stderr.is_empty(), !reached, "{output:?}");
                        if reached {
                            assert!(
                                String::from_utf8_lossy(&output.stderr)
                                    .contains("Permission denied")
                            );
                        }
                        let report: Value = serde_json::from_slice(&output.stdout).unwrap();
                        assert_eq!(
                            report["files"].as_array().unwrap().len(),
                            usize::from(!reached)
                        );
                        let side = dir.join("output");
                        if reached || preview {
                            assert!(!side.exists());
                        } else {
                            assert_eq!(fs::read(&side).unwrap(), b"a\n");
                            fs::remove_file(side).unwrap();
                        }
                    }
                }
                fs::write(dir.join("input"), b"a\nb\n").unwrap();
                let output = run(
                    common::sedx_isolated(&dir.join("state"))
                        .args([dialect, mode, "--json"])
                        .args(jobs)
                        .args(["-e", "s/a/A/w alias\nq5", "input", "unreadable"]),
                    dir,
                    "C",
                    b"",
                )
                .unwrap();
                assert_eq!(output.status.code(), Some(1), "{output:?}");
                assert!(
                    String::from_utf8_lossy(&output.stderr)
                        .contains("Script output refers to an input file"),
                    "{output:?}"
                );
                assert_eq!(fs::read(dir.join("input")).unwrap(), b"a\nb\n");
            }
        }
    }
    fs::set_permissions(&unreadable, fs::Permissions::from_mode(0o600)).unwrap();
    assert_eq!(fs::read(unreadable).unwrap(), b"keep\n");
}

#[cfg(unix)]
fn run_with_closing_stdout(
    mut command: std::process::Command,
    dir: &Path,
    input: &[u8],
    prefix_len: usize,
) -> Output {
    use std::io::{Read, Seek, Write, pipe};
    use std::process::Stdio;
    use std::time::Instant;

    let mut stdin = tempfile::tempfile_in(dir).unwrap();
    stdin.write_all(input).unwrap();
    stdin.rewind().unwrap();
    let (mut reader, writer) = pipe().unwrap();
    let consumer = if prefix_len == 0 {
        drop(reader);
        None
    } else {
        Some(std::thread::spawn(move || {
            let mut prefix = vec![0; prefix_len];
            reader.read_exact(&mut prefix)?;
            Ok::<_, std::io::Error>(prefix)
        }))
    };
    let child = command
        .current_dir(dir)
        .env("LC_ALL", "C")
        .env("SEDX_HOME", dir.join("state"))
        .env_remove("POSIXLY_CORRECT")
        .stdin(stdin)
        .stdout(writer)
        .stderr(Stdio::piped())
        .spawn();
    drop(command);
    let mut child = child.unwrap();
    let deadline = Instant::now() + Duration::from_secs(10);
    let finished = loop {
        match child.try_wait() {
            Ok(Some(_)) => break true,
            Ok(None) if Instant::now() < deadline => std::thread::sleep(Duration::from_millis(5)),
            _ => break false,
        }
    };
    if !finished {
        let _ = child.kill();
    }
    let output = child.wait_with_output();
    let consumed = consumer.map(|reader| reader.join().unwrap());
    let mut output = output.unwrap();
    assert!(finished, "producer did not finish in time: {output:?}");
    if let Some(prefix) = consumed {
        output.stdout = prefix.unwrap();
    }
    output
}

#[cfg(unix)]
#[test]
fn stdin_filter_exits_by_sigpipe_when_the_reader_closes() {
    use std::os::unix::process::ExitStatusExt;
    use std::process::Command;

    let dir = tempdir().unwrap();
    let lines = b"a\n".repeat(500_000);
    let mut unterminated = lines.clone();
    unterminated.push(b'a');
    type PipeCase<'a> = (&'static [&'static str], &'a [u8], &'static [u8]);
    let cases: &[PipeCase<'_>] = &[
        (&["p"], &lines, b"a\n"),
        (&["-n", "p"], &lines, b"a\n"),
        (&[""], &unterminated, b"a\n"),
        (&[""], b"a", b""),
    ];
    for dialect in [Dialect::Bre, Dialect::Ere] {
        for &(args, input, prefix) in cases {
            let check = |command| {
                let output = run_with_closing_stdout(command, dir.path(), input, prefix.len());
                assert_eq!(
                    output.status.signal(),
                    Some(libc::SIGPIPE),
                    "{dialect:?} {args:?}: {output:?}"
                );
                assert_eq!(output.stdout, prefix);
                assert!(output.stderr.is_empty(), "{output:?}");
            };
            if std::env::var_os("SEDX_REQUIRE_GNU_SED").is_some() {
                let mut gnu =
                    Command::new(std::env::var_os("SEDX_GNU_SED").unwrap_or_else(|| "sed".into()));
                gnu.args(dialect.gnu_flag()).args(args);
                check(gnu);
            }
            let mut sedx = Command::new(env!("CARGO_BIN_EXE_sedx"));
            sedx.arg(dialect.sedx_flag()).args(args);
            check(sedx);
        }
    }
}

#[cfg(unix)]
#[test]
fn closed_file_report_pipe_keeps_write_failure_and_backup_contract() {
    use std::process::Command;

    for mode in ["--streaming", "--no-streaming"] {
        for json in [false, true] {
            for preview in [false, true] {
                let dir = tempdir().unwrap();
                let input = dir.path().join("input");
                fs::write(&input, b"a\nb\n").unwrap();
                let mut sedx = Command::new(env!("CARGO_BIN_EXE_sedx"));
                sedx.args([mode, "-B", "s/a/A/", "input"])
                    .args(json.then_some("--json"))
                    .args(preview.then_some("--dry-run"));
                let output = run_with_closing_stdout(sedx, dir.path(), b"", 0);
                assert_eq!(output.status.code(), Some(1), "{output:?}");
                assert!(
                    String::from_utf8_lossy(&output.stderr).contains("Broken pipe"),
                    "{output:?}"
                );
                assert_eq!(
                    fs::read(&input).unwrap(),
                    if preview { b"a\nb\n" } else { b"A\nb\n" }
                );
                let backups = dir.path().join("state/.sedx/backups");
                assert_eq!(backups.exists(), !preview);
            }
        }
    }
}

#[cfg(target_os = "linux")]
#[test]
fn quit_reports_a_stdout_write_failure() {
    use std::process::{Command, Stdio};

    let dir = tempdir().unwrap();
    let dir = dir.path();
    let input = dir.join("input");
    fs::write(&input, b"a\nb\n").unwrap();
    for (file_mode, preview) in [(false, false), (true, true), (true, false)] {
        let full = OpenOptions::new().write(true).open("/dev/full").unwrap();
        let output = Command::new(env!("CARGO_BIN_EXE_sedx"))
            .current_dir(dir)
            .env("LC_ALL", "C")
            .env("SEDX_HOME", dir.join("state"))
            .args(["-B", "-e", "q5"])
            .args(preview.then_some("--dry-run"))
            .args(file_mode.then_some("input"))
            .stdin(File::open(&input).unwrap())
            .stdout(Stdio::from(full))
            .stderr(Stdio::piped())
            .output()
            .unwrap();
        assert_eq!(output.status.code(), Some(1), "{output:?}");
        assert!(!output.stderr.is_empty(), "{output:?}");
        assert_eq!(
            fs::read(&input).unwrap(),
            if file_mode && !preview {
                &b"a\n"[..]
            } else {
                &b"a\nb\n"[..]
            }
        );
    }
}

#[test]
fn branch_labels_keep_their_full_names() {
    check_inline_comment_sources(
        &["-e", ":abcdefghi;p"],
        "a\n",
        "a\na\n",
        "a\n",
        &["a"],
        true,
    );
    for (locale, name) in [
        ("C", "abcdefgh".to_owned()),
        ("C", "abcdefghi".to_owned()),
        ("C", "a".repeat(64)),
        ("C", "a".repeat(256)),
        ("en_US.utf8", "метка".to_owned()),
        ("en_US.utf8", "длиннаяметка🦀".to_owned()),
        ("en_US.utf8", "abcde{fghi\\\u{a0}".to_owned()),
    ] {
        let branch = format!("b {name};d;:{name};s/a/A/");
        for (input, expected) in [("a\n", "A\n"), ("a", "A")] {
            check_script_sources(
                locale,
                &["-e", &branch],
                input,
                expected,
                expected,
                &[],
                true,
            );
        }
    }

    // Jump to the second of two labels sharing the same eight-character prefix.
    // The branch ends at a comment, the definition at the group's closing brace.
    check_inline_comment_sources(
        &[
            "-e",
            "1{b\tabcdefghj#;}",
            "-e",
            ":abcdefghi;d;:abcdefghj}",
            "-e",
            "s/a/A/",
        ],
        "a\n",
        "A\n",
        "A\n",
        &[],
        true,
    );
    check_inline_comment_sources(
        &["-e", ":abcdefghi p#;d"],
        "a\n",
        "a\na\n",
        "a\n",
        &["a"],
        true,
    );
}

#[test]
fn conditional_branches_use_long_labels() {
    for (command, stdout, printed) in [('t', "A\nx\nx\n", "x"), ('T', "A\nA\nx\n", "A")] {
        let script = format!("s/a/A/;{command} abcdefghi#;d\np;:abcdefghi\t#;d");
        check_inline_comment_sources(
            &["-e", &script],
            "a\nx\n",
            stdout,
            "A\nx\n",
            &[printed],
            true,
        );
    }
    for script in ["b;d", "s/a/A/;t;d", "T;d"] {
        let expected = if script.starts_with('s') {
            "A\n"
        } else {
            "a\n"
        };
        check_inline_comment_sources(&["-e", script], "a\n", expected, expected, &[], true);
    }
}

#[test]
fn invalid_branch_labels_fail_before_processing() {
    for script in [
        "s/a/A/;b abcdefghi;:abcdefghj",
        "s/x/X/;t abcdefghi;:abcdefghj",
        "s/a/A/;T abcdefghi;:abcdefghj",
    ] {
        check_rejected_script(script, 4, "abcdefghi", "Undefined label: abcdefghi");
    }
    check_rejected_script(":", 1, "lacks a label", "label name cannot be empty");
}

#[test]
fn inline_comments_match_gnu_command_boundaries() {
    for (script, input, stdout, edited, printed, fallback) in [
        ("d \t#c", "a\n", "", "", &[][..], false),
        ("p#c", "a\n", "a\na\n", "a\n", &["a"][..], false),
        ("s/a/b/#c", "a\n", "b\n", "b\n", &[], false),
        ("s/a/b/ \t#c", "a\n", "b\n", "b\n", &[], false),
        ("s/a/b/g \t p#c", "a\n", "b\nb\n", "b\n", &["b"], false),
        ("s/a/b/\r\ns/b/c/\t#c", "a\n", "c\n", "c\n", &[], false),
        ("b foo;:foo#c", "a\n", "a\n", "a\n", &[], true),
        ("/#/p #;d\ns/#/b/", "#\n", "#\nb\n", "b\n", &["#"], false),
        (
            "1{s#a#b# gp # };d\n}#end",
            "a\n",
            "b\nb\n",
            "b\n",
            &["b"],
            false,
        ),
        ("s/a/#/#c", "a\n", "#\n", "#\n", &[], false),
        (r"s/\#/a/#c", "#\n", "a\n", "a\n", &[], false),
        ("y/a/#/#c", "a\n", "#\n", "#\n", &[], false),
        ("b f\\#c\n:f\\#c", "a\n", "a\n", "a\n", &[], true),
        ("b {x\\#one\nd\n:{x\\#two", "a\n", "a\n", "a\n", &[], true),
        ("s/a/b/;t end #;d\nd;:end#c", "a\n", "b\n", "b\n", &[], true),
        ("T end#;d\nd;:end #c", "a\n", "a\n", "a\n", &[], true),
        ("a#c", "a\n", "a\n#c\n", "a\n#c\n", &[], false),
        ("i#c", "a\n", "#c\na\n", "#c\na\n", &[], false),
        ("c#c;d", "a\n", "#c;d\n", "#c;d\n", &[], false),
    ] {
        check_inline_comment_sources(&["-e", script], input, stdout, edited, printed, fallback);
    }
    for script in ["pX#c", "p\\#c", "s/a/b/X#c", "s/a/b#c", "{p#}"] {
        check_rejected_inline_comment(script, 1);
    }
    for invalid in ['\r', '\u{b}', '\u{c}', '\u{a0}'] {
        check_rejected_inline_comment(&format!("d{invalid}#c"), 1);
    }
    for flag in ["", "g", "p"] {
        for invalid in ['\r', '\u{b}', '\u{c}', '\u{a0}'] {
            check_rejected_inline_comment(&format!("s/a/b/{flag}{invalid}#c"), 1);
        }
    }
}

#[test]
fn inline_comments_preserve_literal_label_bytes() {
    for (prefix, branch, expected) in [("", "b", "a\n"), ("s/a/b/;", "t", "b\n"), ("", "T", "a\n")]
    {
        let script = |target, label| format!("{prefix}{branch} {target}#c\nd\n:{label}#c");
        let check = |script: &str| {
            check_inline_comment_sources(&["-e", script], "a\n", expected, expected, &[], true);
        };
        check(&script("x \t", "\t x"));
        for name in ["x\r", "\rx", "x\u{b}", "x\u{c}", "x\u{a0}", "x\\"] {
            check(&script(name, name));
            check_rejected_inline_comment(&script(name, "x"), 4);
            check_rejected_inline_comment(&script("x", name), 4);
        }
    }
}

#[test]
fn inline_comments_reject_non_gnu_space_after_label_operands() {
    for (branch, prefix, expected) in [
        ("b", "s/a/b/;", "b\n"),
        ("t", "s/a/b/;", "b\n"),
        ("T", "", "a\n"),
    ] {
        for separator in [' ', '\t'] {
            for space in ['\u{a0}', '\u{2003}'] {
                for script in [
                    format!("{prefix}{branch} x{separator}{space}#c\nd;:x"),
                    format!("{prefix}{branch} x;:x{separator}{space}#c"),
                    format!("{prefix}1{{{branch} x;:x{separator}{space}#c\n}}"),
                ] {
                    check_rejected_inline_comment(&script, 1);
                }
            }
        }

        for space in ['\r', '\u{b}', '\u{c}'] {
            let script = format!("{prefix}{branch} x {space}#c\nd;:x\t{space}#c");
            check_inline_comment_sources(&["-e", &script], "a\n", expected, expected, &[], true);
        }
    }
}

#[test]
fn inline_comments_respect_label_and_branch_boundaries() {
    for (branch, prefix, expected) in [("b", "", "a\n"), ("t", "s/a/b/;", "b\n"), ("T", "", "a\n")]
    {
        for separator in ["}", " y", "\ty"] {
            let script = format!("{prefix}{branch} x{separator};:x{separator}#c\ns/a/b/");
            check_rejected_inline_comment(&script, 1);
        }

        for (target, definition) in [("x", "x"), ("x p", "x"), ("x{", "x{"), ("x\\", "x\\")] {
            let script = format!("{prefix}1{{{branch} {target};d;:{definition}}}#c");
            check_inline_comment_sources(&["-e", &script], "a\n", expected, expected, &[], true);
        }
    }

    check_inline_comment_sources(&["-e", ":x p#c"], "a\n", "a\na\n", "a\n", &["a"], true);
    check_rejected_inline_comment(":x}#c", 1);
    check_rejected_inline_comment("b {x};:{x}#c", 1);
    check_rejected_inline_comment(":x y#c", 1);
}

fn check_rejected_inline_comment(script: &str, gnu_status: i32) {
    check_rejected_script(script, gnu_status, "", "");
}

fn check_rejected_script(script: &str, gnu_status: i32, gnu_error: &str, sedx_error: &str) {
    let scratch = tempdir().unwrap();
    let dir = scratch.path();
    for dialect in [Some("-B"), Some("-E"), None] {
        let gnu_dialect = dialect.unwrap_or("-B");
        if let Some(gnu) = gnu_text_output(dir, "C", gnu_dialect, &["-e", script], b"a\n", None) {
            assert_eq!(gnu.status.code(), Some(gnu_status), "{script:?}: {gnu:?}");
            assert!(gnu.stdout.is_empty() && !gnu.stderr.is_empty(), "{gnu:?}");
            assert!(
                String::from_utf8_lossy(&gnu.stderr).contains(gnu_error),
                "{gnu:?}"
            );
        }
        let path = dir.join("input");
        fs::write(&path, "a\n").unwrap();
        if let Some(gnu) = gnu_text_output(
            dir,
            "C",
            gnu_dialect,
            &["-i", "-e", script],
            b"",
            Some("input"),
        ) {
            assert_eq!(gnu.status.code(), Some(gnu_status), "{script:?}: {gnu:?}");
            assert!(gnu.stdout.is_empty() && !gnu.stderr.is_empty(), "{gnu:?}");
            assert!(
                String::from_utf8_lossy(&gnu.stderr).contains(gnu_error),
                "{gnu:?}"
            );
            assert_eq!(fs::read(&path).unwrap(), b"a\n", "{script:?}");
        }
        for mode in MODES {
            for preview in [false, true] {
                if preview && mode.flag().is_none() {
                    continue;
                }
                fs::write(&path, "a\n").unwrap();
                let mut command = common::sedx_isolated(&dir.join("state"));
                command.args(dialect).args(["-e", script]);
                if let Some(flag) = mode.flag() {
                    command.args([flag, "--no-backup", "--force", "input"]);
                    command.args(preview.then_some("--dry-run"));
                }
                let output = run(&mut command, dir, "C", b"a\n").unwrap();
                assert_eq!(
                    output.status.code(),
                    Some(1),
                    "{script:?} {dialect:?} {mode:?}: {output:?}"
                );
                assert!(
                    output.stdout.is_empty() && !output.stderr.is_empty(),
                    "{output:?}"
                );
                let diagnostic = String::from_utf8_lossy(&output.stderr);
                assert!(diagnostic.contains(sedx_error), "{output:?}");
                assert!(!diagnostic.contains("8 characters"), "{output:?}");
                assert_eq!(fs::read(&path).unwrap(), b"a\n");
            }
        }
    }
}

#[test]
fn inline_comments_end_at_physical_lines_and_script_source_eof() {
    let scratch = tempdir().unwrap();
    let dir = scratch.path();
    let first = dir.join("first.sed");
    let last = dir.join("last.sed");
    let empty = dir.join("empty.sed");
    fs::write(&last, "s/a/b/").unwrap();
    fs::write(&empty, "").unwrap();
    let (first_path, last, empty) = (
        first.to_str().unwrap(),
        last.to_str().unwrap(),
        empty.to_str().unwrap(),
    );
    check_inline_comment_sources(
        &["-e", "p#;d\\\ns/a/b/"],
        "a\n",
        "a\nb\n",
        "b\n",
        &["a"],
        false,
    );
    for content in ["p#;d\\", "p#;d\\\n"] {
        fs::write(&first, content).unwrap();
        for args in [
            ["-e", content, "-e", "s/a/b/"],
            ["-e", content, "-f", last],
            ["-f", first_path, "-e", "s/a/b/"],
            ["-f", first_path, "-f", last],
        ] {
            check_inline_comment_sources(&args, "a\n", "a\nb\n", "b\n", &["a"], false);
            let mut args_with_empty = args[..2].to_vec();
            args_with_empty.extend(["-f", empty]);
            args_with_empty.extend(&args[2..]);
            check_inline_comment_sources(&args_with_empty, "a\n", "a\nb\n", "b\n", &["a"], false);
        }
    }
}

fn check_inline_comment_sources(
    sources: &[&str],
    input: &str,
    stdout: &str,
    edited: &str,
    printed: &[&str],
    fallback: bool,
) {
    check_script_sources("C", sources, input, stdout, edited, printed, fallback);
}

fn check_script_sources(
    locale: &str,
    sources: &[&str],
    input: &str,
    stdout: &str,
    edited: &str,
    printed: &[&str],
    fallback: bool,
) {
    for dialect in [Some("-B"), Some("-E"), None] {
        let scratch = tempdir().unwrap();
        let dir = scratch.path();
        let path = dir.join("input");
        let execute = |args: &[&str], input| {
            let output = run(
                common::sedx_isolated(&dir.join("state")).args(args),
                dir,
                locale,
                input,
            )
            .unwrap_or_else(|e| panic!("{args:?}: {e}"));
            assert!(
                output.status.success() && output.stderr.is_empty(),
                "{args:?}: {output:?}"
            );
            output
        };
        let args: Vec<_> = dialect.into_iter().chain(sources.iter().copied()).collect();
        for mode in MODES {
            fs::write(&path, input).unwrap();
            if let Some(gnu) = gnu_text_output(
                dir,
                locale,
                dialect.unwrap_or("-B"),
                sources,
                input.as_bytes(),
                mode.flag().map(|_| "input"),
            ) {
                assert!(
                    gnu.status.success() && gnu.stderr.is_empty(),
                    "{sources:?}: {gnu:?}"
                );
                assert_eq!(gnu.stdout, stdout.as_bytes(), "{sources:?}");
            }
            let Some(flag) = mode.flag() else {
                let output = execute(&args, input.as_bytes());
                assert_eq!(output.stdout, stdout.as_bytes(), "{sources:?}");
                continue;
            };
            let args = [&args[..], &[flag, "--json", "input"]].concat();
            let preview = execute(&[&["--dry-run"][..], &args].concat(), b"");
            assert!(!dir.join("state/.sedx/backups").exists(), "{args:?}");
            assert_eq!(fs::read(&path).unwrap(), input.as_bytes(), "{args:?}");
            let apply = execute(&[&["--no-backup", "--force"][..], &args].concat(), b"");
            assert_eq!(fs::read(&path).unwrap(), edited.as_bytes(), "{args:?}");
            let preview: Value = serde_json::from_slice(&preview.stdout).unwrap();
            let apply: Value = serde_json::from_slice(&apply.stdout).unwrap();
            assert_eq!(preview["files"], apply["files"], "{args:?}");
            assert_eq!(
                apply["files"][0]["is_streaming"],
                flag == "--streaming" && !fallback,
                "{args:?}"
            );
            assert_eq!(
                apply["files"][0]["printed_lines"],
                json!(printed),
                "{args:?}"
            );
        }
    }
}

#[test]
fn inline_comments_preserve_hashes_in_filenames() {
    for dialect in ["-B", "-E"] {
        for mode in MODES {
            let scratch = tempdir().unwrap();
            let dir = scratch.path();
            let input = b"a\n";
            let script = "{r in#r;}\nR in#R \n}\nw out#w\nW out#W\ns/a/b/w out#s\ns/b/c/#w ghost";
            let args = ["-e", script];
            fs::write(dir.join("in#r;}"), "read\n").unwrap();
            fs::write(dir.join("in#R "), "line\n").unwrap();
            let outputs = [("out#w", b"a\n"), ("out#W", b"a\n"), ("out#s", b"b\n")];
            let expected = b"c\nread\nline\n";
            check_gnu_side_effect_script(dir, dialect, &args, input, expected);
            if std::env::var_os("SEDX_REQUIRE_GNU_SED").is_some() {
                for (file, bytes) in outputs {
                    assert_eq!(fs::read(dir.join(file)).unwrap(), bytes);
                    fs::remove_file(dir.join(file)).unwrap();
                }
            }

            let args = [&[dialect], &args[..]].concat();
            let path = dir.join("input");
            if let Some(flag) = mode.flag() {
                fs::write(&path, input).unwrap();
                let args = [
                    &args[..],
                    &[flag, "--force", "--no-backup", "--json", "input"],
                ]
                .concat();
                contract_command(dir, &[&["--dry-run"][..], &args].concat());
                assert_eq!(fs::read(&path).unwrap(), input);
                assert!(outputs.iter().all(|(file, _)| !dir.join(file).exists()));
                contract_command(dir, &args);
                assert_eq!(fs::read(&path).unwrap(), expected);
            } else {
                assert_eq!(
                    contract_command_with_input(dir, &args, input).stdout,
                    expected
                );
            }
            for (file, bytes) in outputs {
                assert_eq!(fs::read(dir.join(file)).unwrap(), bytes);
            }
            for unexpected in ["out", "ghost"] {
                assert!(!dir.join(unexpected).exists());
            }
        }
    }
}

#[test]
#[cfg(unix)]
fn read_filenames_preserve_literal_suffixes_and_script_boundaries() {
    // All expected bytes are from GNU sed 4.10 under LC_ALL=C.
    let scratch = tempdir().unwrap();
    let dir = scratch.path();
    let input = "a\nb\nc\n";
    let side_files = [
        ("side", "plain\n"),
        ("side ", "space\n"),
        ("side;p", "semi\n"),
        ("side\t", "tab\n"),
        ("side\r", "cr\n"),
        ("\u{b}side", "vertical\n"),
        ("with space;#}", "one\ntwo\n"),
        ("side\\", "backslash\n"),
        ("side;w existing", "safe\n"),
        ("side;W absent", "safe\n"),
        ("existing", "untouched\n"),
    ];
    for (name, bytes) in side_files {
        fs::write(dir.join(name), bytes).unwrap();
    }
    fs::write(dir.join("last.sed"), "}\n3d").unwrap();

    for command in ['r', 'R'] {
        for (address, operand, expected) in [
            ("1", "side", "a\nplain\nb\nc\n"),
            ("1", "side;p", "a\nsemi\nb\nc\n"),
            ("1", "side ", "a\nspace\nb\nc\n"),
            ("1", "side\t", "a\ntab\nb\nc\n"),
            ("1", "side\r", "a\ncr\nb\nc\n"),
            ("1", "\u{b}side", "a\nvertical\nb\nc\n"),
            ("/b/", "side;w existing", "a\nb\nsafe\nc\n"),
            ("1,2!", "side;W absent", "a\nb\nc\nsafe\n"),
            ("", "missing", input),
        ] {
            let script = format!("{address}{command} \t {operand}");
            check_read_filename(dir, &["-e", &script], input, expected);
        }
        let script = format!("{{{{2,3{command} with space;#}}\n}}}}");
        let expected = if command == 'r' {
            "a\nb\none\ntwo\nc\none\ntwo\n"
        } else {
            "a\nb\none\nc\ntwo\n"
        };
        check_read_filename(dir, &["-e", &script], input, expected);

        let script = format!("{{1{command} side\\");
        fs::write(dir.join("first.sed"), &script).unwrap();
        for args in [
            ["-e", script.as_str(), "-e", "}\n3d"],
            ["-e", script.as_str(), "-f", "last.sed"],
            ["-f", "first.sed", "-e", "}\n3d"],
            ["-f", "first.sed", "-f", "last.sed"],
        ] {
            check_read_filename(dir, &args, input, "a\nbackslash\nb\n");
        }
        let script = format!("{script}\n}}\n3d");
        check_read_filename(dir, &["-e", &script], input, "a\nbackslash\nb\n");

        let expected = if command == 'r' {
            "a\none\ntwo\nb\none\ntwo\nc\none\ntwo\n"
        } else {
            "a\none\nb\ntwo\nc\n"
        };
        let script = format!("{command} with space;#}}");
        check_read_filename(dir, &["-e", &script], input, expected);
    }
    for (name, bytes) in side_files {
        assert_eq!(fs::read(dir.join(name)).unwrap(), bytes.as_bytes());
    }
    assert!(!dir.join("absent").exists());
}

#[cfg(unix)]
fn check_read_filename(dir: &Path, sources: &[&str], input: &str, expected: &str) {
    let path = dir.join("input");
    for dialect in [None, Some("-B"), Some("-E")] {
        let args: Vec<_> = dialect.into_iter().chain(sources.iter().copied()).collect();
        if let Some(gnu_dialect) = dialect
            && std::env::var_os("SEDX_REQUIRE_GNU_SED").is_some()
        {
            check_gnu_side_effect_script(
                dir,
                gnu_dialect,
                sources,
                input.as_bytes(),
                expected.as_bytes(),
            );
            fs::write(&path, input).unwrap();
            let gnu_args = [&["-i"][..], sources, &["input"]].concat();
            check_gnu_side_effect_script(dir, gnu_dialect, &gnu_args, b"", b"");
            assert_eq!(
                fs::read(&path).unwrap(),
                expected.as_bytes(),
                "{gnu_args:?}"
            );
        }
        assert_eq!(
            contract_command_with_input(dir, &args, input.as_bytes()).stdout,
            expected.as_bytes(),
            "{args:?}",
        );
        for mode in ["--streaming", "--no-streaming"] {
            fs::write(&path, input).unwrap();
            let file_args = [
                &args[..],
                &[mode, "--force", "--no-backup", "--json", "input"],
            ]
            .concat();
            let preview = contract_command(dir, &[&["--dry-run"][..], &file_args].concat());
            assert_eq!(fs::read(&path).unwrap(), input.as_bytes(), "{file_args:?}");
            let apply = contract_command(dir, &file_args);
            assert_eq!(
                fs::read(&path).unwrap(),
                expected.as_bytes(),
                "{file_args:?}"
            );
            let preview: Value = serde_json::from_slice(&preview.stdout).unwrap();
            let apply: Value = serde_json::from_slice(&apply.stdout).unwrap();
            assert_eq!(preview["files"], apply["files"], "{file_args:?}");
            assert_eq!(apply["files"][0]["is_streaming"], false, "{file_args:?}");
            assert_eq!(
                apply["files"][0]["printed_lines"],
                json!([]),
                "{file_args:?}"
            );
        }
    }
}

#[test]
fn deferred_reads_flush_only_pending_record_endings() {
    let scratch = tempdir().unwrap();
    let dir = scratch.path();
    for (name, data) in [
        ("empty", ""),
        ("data", "X"),
        ("full", "X\n"),
        ("multi", "X\r\nY"),
    ] {
        fs::write(dir.join(name), data).unwrap();
    }

    for (input, sources, expected) in [
        ("a\nb", &["-e", "2r empty"][..], "a\nb\n"),
        ("a\nb", &["-e", "2r missing"][..], "a\nb\n"),
        ("a\nb", &["-e", "2r data"][..], "a\nb\nX"),
        ("a\nb", &["-e", "2r full"][..], "a\nb\nX\n"),
        ("a\nb", &["-e", "2r multi"][..], "a\nb\nX\r\nY"),
        ("a\nb", &["-e", "1r empty"][..], "a\nb"),
        ("a\nb", &["-e", "3r empty"][..], "a\nb"),
        ("a\nb", &["-e", "2R empty"][..], "a\nb"),
        ("a\nb", &["-e", "2R missing"][..], "a\nb"),
        ("a\nb", &["-e", "2R data"][..], "a\nb\nX"),
        ("a\nb", &["-e", "R data"][..], "a\nXb"),
        ("a\nb", &["-n", "-e", "2r empty"][..], ""),
        ("a\nb", &["-n", "-e", "2r missing"][..], ""),
        ("a\nb", &["-n", "-e", "2r data"][..], "X"),
        ("a\nb", &["-n", "-e", "2p", "-e", "2r empty"][..], "b\n"),
        ("a\nb", &["-e", "2r data", "-e", "2r empty"][..], "a\nb\nX"),
        ("a\nb", &["-e", "2r empty", "-e", "2r data"][..], "a\nb\nX"),
        (
            "a\nb",
            &["-e", "2r empty", "-e", "2r missing"][..],
            "a\nb\n",
        ),
        (
            "a\nb",
            &["-e", "1r data", "-e", "1n", "-e", "2r empty"][..],
            "a\nXb\n",
        ),
        (
            "a\nb",
            &["-e", "1r data", "-e", "1N", "-e", "2r empty"][..],
            "Xa\nb\n",
        ),
        ("a\nb", &["-e", "0r empty", "-e", "2r empty"][..], "a\nb\n"),
        ("a\nb", &["-e", "0r empty"][..], "a\nb"),
        ("a\nb\n", &["-e", "2r empty"][..], "a\nb\n"),
        ("b", &["-e", "1r empty"][..], "b\n"),
        ("", &["-e", "1r empty"][..], ""),
    ] {
        for dialect in ["-B", "-E"] {
            let args = [&[dialect], sources].concat();
            let label = format!("{args:?} {input:?}");
            check_gnu_side_effect_script(
                dir,
                dialect,
                sources,
                input.as_bytes(),
                expected.as_bytes(),
            );
            assert_eq!(
                contract_command_with_input(dir, &args, input.as_bytes()).stdout,
                expected.as_bytes(),
                "{label}"
            );
            for mode in ["--streaming", "--no-streaming"] {
                let path = dir.join("input");
                fs::write(&path, input).unwrap();
                let expected_file = if sources.contains(&"-n") && expected.is_empty() {
                    input
                } else {
                    expected
                };
                let args = [
                    &args[..],
                    &[mode, "--force", "--no-backup", "--json", "input"],
                ]
                .concat();
                let preview = contract_command(dir, &[&["--dry-run"][..], &args].concat());
                assert_eq!(fs::read(&path).unwrap(), input.as_bytes(), "{label}");
                let applied = contract_command(dir, &args);
                assert_eq!(
                    fs::read(&path).unwrap(),
                    expected_file.as_bytes(),
                    "{label} {mode}"
                );
                assert_eq!(preview.stdout, applied.stdout, "{label} {mode}");
                let report: Value = serde_json::from_slice(&applied.stdout).unwrap();
                assert_eq!(report["files"][0]["is_streaming"], false, "{label} {mode}");
            }
        }
    }
}

#[test]
fn quiet_auxiliary_reads_only_rewrite_when_output_is_selected() {
    let input = b"a\nb";
    for (sources, stdout, expected_file) in [
        (&["-e", "2r empty"][..], &b""[..], &input[..]),
        (&["-e", "2r missing"][..], &b""[..], &input[..]),
        (&["-e", "2R empty"][..], &b""[..], &input[..]),
        (&["-e", "2R missing"][..], &b""[..], &input[..]),
        (&["-e", "3r data"][..], &b""[..], &input[..]),
        (
            &["-e", "2{", "-e", "r empty", "-e", "}"][..],
            &b""[..],
            &input[..],
        ),
        (&["-e", "2r data"][..], &b"X"[..], &b"X"[..]),
        (
            &["-e", "2p", "-e", "2r empty"][..],
            &b"b\n"[..],
            &b"b\n"[..],
        ),
        (&["-e", "3p", "-e", "2r empty"][..], &b""[..], &b""[..]),
        (&["-e", "2d", "-e", "1r empty"][..], &b""[..], &b""[..]),
    ] {
        for dialect in ["-B", "-E"] {
            for mode in ["--streaming", "--no-streaming"] {
                let scratch = tempdir().unwrap();
                let dir = scratch.path();
                let path = dir.join("input");
                fs::write(dir.join("empty"), b"").unwrap();
                fs::write(dir.join("data"), b"X").unwrap();
                fs::write(&path, input).unwrap();
                OpenOptions::new()
                    .write(true)
                    .open(&path)
                    .unwrap()
                    .set_times(
                        FileTimes::new()
                            .set_modified(UNIX_EPOCH + Duration::from_secs(946_684_800)),
                    )
                    .unwrap();
                let original = path.metadata().unwrap();

                let script = [&["-n"][..], sources].concat();
                check_gnu_side_effect_script(dir, dialect, &script, input, stdout);
                let stdin_args = [&[dialect][..], &script].concat();
                assert_eq!(
                    contract_command_with_input(dir, &stdin_args, input).stdout,
                    stdout
                );

                let args = [&[dialect, mode, "--json"][..], &script, &["input"]].concat();
                let preview = contract_command(dir, &[&["--dry-run"][..], &args].concat());
                assert_eq!(fs::read(&path).unwrap(), input);
                assert!(contract_command(dir, &["backup", "list"]).stdout.is_empty());
                let applied = contract_command(dir, &args);
                assert_eq!(preview.stdout, applied.stdout, "{args:?}");
                assert_eq!(fs::read(&path).unwrap(), expected_file, "{args:?}");
                let report: Value = serde_json::from_slice(&applied.stdout).unwrap();
                let file = &report["files"][0];
                assert_eq!(file["is_streaming"], false, "{args:?}");
                let backups = contract_command(dir, &["backup", "list"]).stdout;
                if expected_file == input {
                    assert_eq!(file["changes"], json!([]), "{args:?}");
                    assert_eq!(file["summary"]["total"], 0, "{args:?}");
                    let current = path.metadata().unwrap();
                    assert_eq!(current.modified().unwrap(), original.modified().unwrap());
                    #[cfg(unix)]
                    {
                        use std::os::unix::fs::MetadataExt;
                        assert_eq!(current.ino(), original.ino());
                    }
                    assert!(backups.is_empty(), "{args:?}");
                } else {
                    assert!(!backups.is_empty(), "{args:?}");
                }
            }
        }
    }
}

#[test]
fn deferred_empty_read_reports_and_backs_up_a_final_lf_change() {
    for dialect in ["-B", "-E"] {
        for mode in ["--streaming", "--no-streaming"] {
            let scratch = tempdir().unwrap();
            let dir = scratch.path();
            let path = dir.join("input");
            let backups = dir.join("state/.sedx/backups");
            fs::write(dir.join("empty"), b"").unwrap();
            for script in ["2r empty", "2r missing", "3r empty", "2R empty"] {
                fs::write(&path, b"a\nb").unwrap();
                let changes_lf = matches!(script, "2r empty" | "2r missing");
                let args = [dialect, mode, "-e", script, "input"];
                let json_args = [&["--json"][..], &args].concat();
                let timestamp = UNIX_EPOCH + Duration::from_secs(946_684_800);
                OpenOptions::new()
                    .write(true)
                    .open(&path)
                    .unwrap()
                    .set_times(FileTimes::new().set_modified(timestamp))
                    .unwrap();
                let original_mtime = path.metadata().unwrap().modified().unwrap();
                let preview = contract_command(dir, &[&["--dry-run"][..], &json_args].concat());
                assert_eq!(fs::read(&path).unwrap(), b"a\nb");
                assert_eq!(path.metadata().unwrap().modified().unwrap(), original_mtime);
                assert!(contract_command(dir, &["backup", "list"]).stdout.is_empty());
                let text =
                    contract_command(dir, &[&["--dry-run", "--no-context"][..], &args].concat());
                let text = String::from_utf8(text.stdout).unwrap();
                assert_eq!(
                    text.lines()
                        .filter(|line| line.starts_with("L"))
                        .collect::<Vec<_>>(),
                    if changes_lf { vec!["L2: ~ b"] } else { vec![] },
                    "{text:?}"
                );
                let applied = contract_command(dir, &json_args);
                assert_eq!(preview.stdout, applied.stdout);
                let report: Value = serde_json::from_slice(&applied.stdout).unwrap();
                let file = &report["files"][0];
                let changed = usize::from(changes_lf);
                assert_eq!(
                    file["summary"],
                    json!({"total": changed, "modified": changed, "added": 0, "deleted": 0})
                );
                let expected_changes = if changes_lf {
                    json!([{"line_number": 2, "change_type": "modified", "content": "b", "old_content": "b"}])
                } else {
                    json!([])
                };
                assert_eq!(file["changes"], expected_changes);
                if changes_lf {
                    assert_eq!(fs::read(&path).unwrap(), b"a\nb\n");
                    let list = contract_command(dir, &["backup", "list"]).stdout;
                    let repeated = contract_command(dir, &json_args);
                    let repeated: Value = serde_json::from_slice(&repeated.stdout).unwrap();
                    assert_eq!(repeated["files"][0]["changes"], json!([]));
                    assert_eq!(fs::read(&path).unwrap(), b"a\nb\n");
                    assert_eq!(contract_command(dir, &["backup", "list"]).stdout, list);
                    let operations: Vec<_> = fs::read_dir(&backups)
                        .unwrap()
                        .map(Result::unwrap)
                        .filter(|entry| entry.path().is_dir())
                        .collect();
                    assert_eq!(operations.len(), 1);
                    let metadata: Value = serde_json::from_slice(
                        &fs::read(operations[0].path().join("operation.json")).unwrap(),
                    )
                    .unwrap();
                    contract_command(dir, &["rollback", metadata["id"].as_str().unwrap()]);
                } else {
                    assert_eq!(path.metadata().unwrap().modified().unwrap(), original_mtime);
                }
                assert_eq!(fs::read(&path).unwrap(), b"a\nb");
                assert!(contract_command(dir, &["backup", "list"]).stdout.is_empty());
                assert_eq!(fs::read(dir.join("empty")).unwrap(), b"");
                assert!(!dir.join("missing").exists());
            }
        }
    }
}

#[test]
fn cli_filename_print_matches_gnu_sed_on_stdin() {
    let dir = tempdir().unwrap();
    let dir = dir.path();
    // GNU sed prints the stdin operand "-" and terminates each F record.
    for (input, quiet, script, expected) in [
        ("a\n", false, "F", "-\na\n"),
        ("a", false, "F", "-\na"),
        ("a\nb\n", true, "F", "-\n-\n"),
        ("a\nb", true, "2{F;=;p}", "-\n2\nb"),
        ("", true, "F", ""),
    ] {
        let mut args = Vec::new();
        args.extend(quiet.then_some("-n"));
        args.extend(["-e", script]);
        for dialect in ["-B", "-E"] {
            if let Some(gnu) = gnu_text_output(dir, "C", dialect, &args, input.as_bytes(), None) {
                assert_eq!(gnu.status.code(), Some(0), "{args:?}");
                assert!(gnu.stderr.is_empty(), "{gnu:?}");
                assert_eq!(gnu.stdout, expected.as_bytes(), "{args:?}");
            }
            let mut sedx_args = vec![dialect];
            sedx_args.extend(&args);
            let output = contract_command_with_input(dir, &sedx_args, input.as_bytes());
            assert_eq!(output.stdout, expected.as_bytes(), "{sedx_args:?}");
        }
    }
}

#[test]
fn cli_filename_print_keeps_operand_spelling_and_canonical_metadata() {
    let scratch = tempdir().unwrap();
    let dir = scratch.path();
    fs::create_dir(dir.join("sub")).unwrap();
    let file = dir.join("f é.txt");
    let absolute = file.to_str().unwrap();
    let canonical = file
        .parent()
        .unwrap()
        .canonicalize()
        .unwrap()
        .join("f é.txt");

    for dialect in ["-B", "-E"] {
        for operand in [
            "f é.txt",
            "./f é.txt",
            "sub/../f é.txt",
            ".//f é.txt",
            absolute,
        ] {
            for (script, input, edited, explicit, fallback, quiet) in [
                ("F", "a\nb\n", "a\nb\n", 2, false, false),
                ("F", "a", "a", 1, false, true),
                ("F", "", "", 0, false, true),
                ("2F", "a\nb", "a\nb", 1, false, true),
                ("b end\n:end\nF", "a\n", "a\n", 1, true, true),
                ("F;q", "a\n", "a\n", 1, false, false),
                ("s/a/z/;F;q", "a\n", "z\n", 1, false, false),
            ] {
                let printed = vec![operand; explicit];
                fs::write(&file, input).unwrap();
                // Quiet GNU stdout isolates the explicit prints from the file payload.
                if let Some(gnu) =
                    gnu_text_output(dir, "C", dialect, &["-n", "-e", script], b"", Some(operand))
                {
                    assert_eq!(gnu.status.code(), Some(0), "{script:?} {operand:?}");
                    assert!(gnu.stderr.is_empty(), "{gnu:?}");
                    assert_eq!(
                        gnu.stdout,
                        format!("{operand}\n").repeat(explicit).into_bytes()
                    );
                }
                for mode in ["--streaming", "--no-streaming"] {
                    for preview in [true, false] {
                        fs::write(&file, input).unwrap();
                        let mut args = vec![dialect, mode, "--json"];
                        if preview {
                            args.push("--dry-run");
                        } else {
                            args.extend(["--force", "--no-backup"]);
                        }
                        args.extend(quiet.then_some("-n"));
                        args.extend(["-e", script, operand]);
                        let output: Value =
                            serde_json::from_slice(&contract_command(dir, &args).stdout).unwrap();
                        assert_eq!(
                            output["files"][0]["printed_lines"],
                            json!(printed),
                            "{args:?}"
                        );
                        assert_eq!(output["files"][0]["path"], canonical.to_str().unwrap());
                        assert_eq!(
                            output["files"][0]["is_streaming"],
                            mode == "--streaming" && !fallback
                        );
                        assert_eq!(
                            fs::read(&file).unwrap(),
                            if preview { input } else { edited }.as_bytes()
                        );
                    }
                }
            }
        }
    }
}

#[test]
fn cli_filename_print_uses_first_operand_for_each_canonical_input() {
    for dialect in ["-B", "-E"] {
        for mode in ["--streaming", "--no-streaming"] {
            for (operands, names, targets) in [
                (["./f", "g", "f", "./g", "./f"], ["./f", "g"], ["f", "g"]),
                (["./g", "f", "g", "./f", "f"], ["./g", "f"], ["g", "f"]),
            ] {
                let scratch = tempdir().unwrap();
                let dir = scratch.path();
                for target in targets {
                    fs::write(dir.join(target), "a\n").unwrap();
                }
                if std::env::var_os("SEDX_REQUIRE_GNU_SED").is_some() {
                    let program = std::env::var_os("SEDX_GNU_SED").unwrap_or_else(|| "sed".into());
                    let mut gnu = Command::new(program);
                    gnu.args((dialect == "-E").then_some("-E"))
                        .args(["--sandbox", "-n", "-e", "F"])
                        .args(operands);
                    let gnu = run(&mut gnu, dir, "C", b"").unwrap();
                    assert_eq!(gnu.status.code(), Some(0));
                    assert!(gnu.stderr.is_empty(), "{gnu:?}");
                    assert_eq!(
                        gnu.stdout,
                        format!("{}\n", operands.join("\n")).into_bytes()
                    );
                }

                let backups = dir.join("state/.sedx/backups");
                let mut args = vec![dialect, mode, "--jobs", "2"];
                args.extend(["-n", "-e", "F"]);
                args.extend(operands);
                let text = contract_command_with_input(dir, &args, b"");
                let expected = targets
                    .iter()
                    .zip(names)
                    .map(|(target, name)| {
                        format!(
                            "{}\n{name}\n",
                            dir.join(target).canonicalize().unwrap().display()
                        )
                    })
                    .collect::<String>();
                assert_eq!(
                    text.stdout,
                    format!("{expected}\nNo changes to apply.\n").into_bytes()
                );
                assert!(!backups.exists());

                for preview in [true, false] {
                    let mut args = vec![dialect, mode, "--json", "--jobs", "2", "-e", "s/a/aa/;F"];
                    args.extend(preview.then_some("--dry-run"));
                    args.extend(operands);
                    let output: Value =
                        serde_json::from_slice(&contract_command(dir, &args).stdout).unwrap();
                    let reports = output["files"].as_array().unwrap();
                    assert_eq!(reports.len(), 2);
                    for ((report, target), name) in reports.iter().zip(targets).zip(names) {
                        let path = dir.join(target);
                        assert_eq!(
                            report["path"],
                            path.canonicalize().unwrap().to_str().unwrap()
                        );
                        assert_eq!(report["printed_lines"], json!([name]));
                        assert_eq!(
                            fs::read(&path).unwrap(),
                            if preview { b"a\n".as_slice() } else { b"aa\n" }
                        );
                    }
                    if preview {
                        assert!(!backups.exists());
                    }
                }
                let operations = fs::read_dir(backups)
                    .unwrap()
                    .map(Result::unwrap)
                    .filter(|entry| entry.path().is_dir())
                    .collect::<Vec<_>>();
                assert_eq!(operations.len(), 1);
                let metadata: Value = serde_json::from_slice(
                    &fs::read(operations[0].path().join("operation.json")).unwrap(),
                )
                .unwrap();
                assert_eq!(metadata["files"].as_array().unwrap().len(), 2);
                contract_command(dir, &["rollback", metadata["id"].as_str().unwrap()]);
                for target in targets {
                    assert_eq!(fs::read(dir.join(target)).unwrap(), b"a\n");
                }
            }
        }
    }
}
