use std::env;
use std::ffi::OsString;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{ExitCode, Output};
use std::time::Duration;

use assert_cmd::Command;
use sedx::{Command as SedCommand, RegexFlavor};
use sedx_fuzz::ExecutionCase;
use serde_json::Value;

const TIMEOUT: Duration = Duration::from_secs(5);

fn main() -> ExitCode {
    match run() {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("error: {error}");
            ExitCode::FAILURE
        }
    }
}

fn run() -> Result<(), String> {
    let args: Vec<OsString> = env::args_os().collect();
    if args.len() < 3 {
        return Err(
            "usage: gnu_sed_diff SEDX_BINARY CORPUS_FILE_OR_DIRECTORY [CORPUS...]".to_string(),
        );
    }
    let sedx = fs::canonicalize(&args[1])
        .map_err(|error| format!("cannot locate {}: {error}", args[1].to_string_lossy()))?;
    let gnu = env::var_os("SEDX_GNU_SED").unwrap_or_else(|| OsString::from("sed"));
    let locale = env::var("SEDX_FUZZ_LOCALE").unwrap_or_else(|_| "C".to_string());
    check_gnu_version(&gnu)?;

    let mut inputs = Vec::new();
    for path in &args[2..] {
        collect_inputs(Path::new(path), &mut inputs)?;
    }
    inputs.sort();
    inputs.dedup();

    let scratch = tempfile::tempdir().map_err(|error| error.to_string())?;
    let home = scratch.path().join("home");
    fs::create_dir(&home).map_err(|error| error.to_string())?;
    let mut checked = 0usize;
    let mut skipped = 0usize;
    let mut failures = 0usize;

    for (index, path) in inputs.iter().enumerate() {
        let data =
            fs::read(path).map_err(|error| format!("cannot read {}: {error}", path.display()))?;
        let Some(case) = ExecutionCase::decode(&data) else {
            skipped += 1;
            continue;
        };
        if case.flavor == RegexFlavor::PCRE {
            skipped += 1;
            continue;
        }
        let case_dir = scratch.path().join(index.to_string());
        fs::create_dir(&case_dir).map_err(|error| error.to_string())?;
        match compare_case(&gnu, &sedx, &case, &case_dir, &home, &locale, path) {
            Ok(Some(report)) => {
                failures += 1;
                eprintln!("FAIL {report}");
            }
            Ok(None) => println!("PASS {} ({locale})", path.display()),
            Err(error) => return Err(format!("{}: {error}", path.display())),
        }
        checked += 1;
    }

    println!("GNU sed differential: {checked} checked, {skipped} skipped, {failures} failed");
    if failures == 0 {
        Ok(())
    } else {
        Err(format!("{failures} corpus case(s) differ from GNU sed"))
    }
}

fn check_gnu_version(gnu: &OsString) -> Result<(), String> {
    let output = Command::new(gnu)
        .arg("--version")
        .env("LC_ALL", "C")
        .output()
        .map_err(|error| format!("cannot run {}: {error}", gnu.to_string_lossy()))?;
    let stdout = String::from_utf8_lossy(&output.stdout);
    if !output.status.success() || !stdout.contains("GNU sed) 4.10") {
        return Err(format!(
            "SEDX_GNU_SED must select GNU sed 4.10; got status {:?} and {:?}",
            output.status.code(),
            stdout.lines().next().unwrap_or("")
        ));
    }
    Ok(())
}

fn collect_inputs(path: &Path, inputs: &mut Vec<PathBuf>) -> Result<(), String> {
    if path.is_file() {
        inputs.push(path.to_path_buf());
        return Ok(());
    }
    if !path.is_dir() {
        return Err(format!("corpus input does not exist: {}", path.display()));
    }
    let entries = path
        .read_dir()
        .map_err(|error| format!("cannot read {}: {error}", path.display()))?;
    for entry in entries {
        let entry = entry.map_err(|error| error.to_string())?;
        if entry
            .file_type()
            .map_err(|error| error.to_string())?
            .is_file()
        {
            inputs.push(entry.path());
        }
    }
    Ok(())
}

fn compare_case(
    gnu: &OsString,
    sedx: &Path,
    case: &ExecutionCase<'_>,
    dir: &Path,
    home: &Path,
    locale: &str,
    source: &Path,
) -> Result<Option<String>, String> {
    let context = format!(
        "{} locale={} dialect={:?} script={:?} input=b\"{}\"",
        source.display(),
        locale,
        case.flavor,
        case.script,
        case.input.escape_ascii()
    );
    let mut differences = Vec::new();

    let mut gnu_command = make_gnu_command(gnu, case);
    let gnu_stdin = capture(&mut gnu_command, dir, home, locale, case.input)?;
    let mut sedx_command = make_sedx_command(sedx, case);
    let sedx_stdin = capture(&mut sedx_command, dir, home, locale, case.input)?;
    compare_observations(
        "stdin",
        &gnu_stdin,
        &sedx_stdin,
        true,
        None,
        None,
        &mut differences,
    );

    if file_channels_match_gnu(case) {
        for (mode, flag) in [("memory", "--no-streaming"), ("streaming", "--streaming")] {
            let gnu_file = dir.join(format!("gnu-{mode}"));
            let sedx_file = dir.join(format!("sedx-{mode}"));
            fs::write(&gnu_file, case.input).map_err(|error| error.to_string())?;
            fs::write(&sedx_file, case.input).map_err(|error| error.to_string())?;

            let mut gnu_command = make_gnu_command(gnu, case);
            gnu_command.arg("-i").arg(&gnu_file);
            let gnu_output = capture(&mut gnu_command, dir, home, locale, b"")?;
            let mut sedx_command = make_sedx_command(sedx, case);
            sedx_command
                .arg(flag)
                .arg("--force")
                .arg("--no-backup")
                .arg("--json")
                .arg(&sedx_file);
            let sedx_output = capture(&mut sedx_command, dir, home, locale, b"")?;
            if gnu_output.status.success() && sedx_output.status.success() {
                let expected_printed = output_lines(&gnu_output.stdout);
                let actual_printed = file_printed_lines(&sedx_output)?;
                if expected_printed != actual_printed {
                    differences.push(format!(
                    "{mode} printed lines: GNU sed {expected_printed:?}, SedX {actual_printed:?}"
                ));
                }
            }
            let gnu_bytes = fs::read(&gnu_file).map_err(|error| error.to_string())?;
            let sedx_bytes = fs::read(&sedx_file).map_err(|error| error.to_string())?;
            compare_observations(
                mode,
                &gnu_output,
                &sedx_output,
                false,
                Some(&gnu_bytes),
                Some(&sedx_bytes),
                &mut differences,
            );
        }
    }

    if differences.is_empty() {
        Ok(None)
    } else {
        Ok(Some(format!("{context}\n  {}", differences.join("\n  "))))
    }
}

fn file_channels_match_gnu(case: &ExecutionCase<'_>) -> bool {
    fn visit(commands: &[SedCommand]) -> bool {
        commands.iter().all(|command| match command {
            SedCommand::Group { commands, .. } => visit(commands),
            SedCommand::Print { .. }
            | SedCommand::PrintFirstLine { .. }
            | SedCommand::PrintLineNumber { .. }
            | SedCommand::List { .. }
            | SedCommand::Quit { .. }
            | SedCommand::QuitWithoutPrint { .. } => false,
            SedCommand::Substitution { flags, .. } => !flags.print,
            _ => true,
        })
    }
    visit(&case.commands)
}

fn make_gnu_command(gnu: &OsString, case: &ExecutionCase<'_>) -> Command {
    let mut command = Command::new(gnu);
    if case.flavor == RegexFlavor::ERE {
        command.arg("-E");
    }
    command.arg("--sandbox").arg("-e").arg(case.script);
    command
}

fn make_sedx_command(sedx: &Path, case: &ExecutionCase<'_>) -> Command {
    let mut command = Command::new(sedx);
    command
        .arg(if case.flavor == RegexFlavor::BRE {
            "-B"
        } else {
            "-E"
        })
        .arg("-e")
        .arg(case.script);
    command
}

fn capture(
    command: &mut Command,
    dir: &Path,
    home: &Path,
    locale: &str,
    input: &[u8],
) -> Result<Output, String> {
    command
        .current_dir(dir)
        .env("LC_ALL", locale)
        .env("SEDX_HOME", home)
        .env_remove("POSIXLY_CORRECT")
        .env_remove("LANGUAGE")
        .write_stdin(input.to_vec())
        .timeout(TIMEOUT)
        .output()
        .map_err(|error| format!("process failed or exceeded {:?}: {error}", TIMEOUT))
}

fn compare_observations(
    route: &str,
    expected: &Output,
    actual: &Output,
    compare_stdout: bool,
    expected_file: Option<&[u8]>,
    actual_file: Option<&[u8]>,
    differences: &mut Vec<String>,
) {
    if expected.status.code() != actual.status.code() {
        differences.push(format!(
            "{route} status: GNU sed {:?}, SedX {:?}",
            expected.status.code(),
            actual.status.code()
        ));
    }
    if compare_stdout && expected.stdout != actual.stdout {
        differences.push(format!(
            "{route} stdout: GNU sed {}, SedX {}",
            display_bytes(&expected.stdout),
            display_bytes(&actual.stdout)
        ));
    }
    if let (Some(expected), Some(actual)) = (expected_file, actual_file)
        && expected != actual
    {
        differences.push(format!(
            "{route} file: GNU sed {}, SedX {}",
            display_bytes(expected),
            display_bytes(actual)
        ));
    }
    if expected.status.success() && actual.status.success() && expected.stderr != actual.stderr {
        differences.push(format!(
            "{route} successful stderr: GNU sed {}, SedX {}",
            display_bytes(&expected.stderr),
            display_bytes(&actual.stderr)
        ));
    }
    if matches!(expected.status.code(), Some(1 | 2)) && expected.stderr.is_empty() {
        differences.push(format!("{route}: GNU sed failed without a diagnostic"));
    }
    if matches!(actual.status.code(), Some(1 | 2)) && actual.stderr.is_empty() {
        differences.push(format!("{route}: SedX failed without a diagnostic"));
    }
}

fn output_lines(mut bytes: &[u8]) -> Vec<Vec<u8>> {
    let mut lines = Vec::new();
    while !bytes.is_empty() {
        let end = bytes
            .iter()
            .position(|byte| *byte == b'\n')
            .map_or(bytes.len(), |position| position + 1);
        let line = &bytes[..end];
        lines.push(line.strip_suffix(b"\n").unwrap_or(line).to_vec());
        bytes = &bytes[end..];
    }
    lines
}

fn file_printed_lines(output: &Output) -> Result<Vec<Vec<u8>>, String> {
    let document: Value = serde_json::from_slice(&output.stdout)
        .map_err(|error| format!("invalid SedX JSON: {error}"))?;
    let files = document["files"]
        .as_array()
        .ok_or("missing SedX JSON files array")?;
    if files.len() != 1 {
        return Err(format!(
            "expected one SedX file report, got {}",
            files.len()
        ));
    }
    let printed = files[0]["printed_lines"]
        .as_array()
        .ok_or("missing SedX printed_lines array")?;
    let mut lines = Vec::new();
    for line in printed {
        let text = line.as_str().ok_or("non-string SedX printed line")?;
        let mut bytes = Vec::new();
        for ch in text.chars() {
            let byte = u8::try_from(ch as u32)
                .map_err(|_| "SedX printed line is not in the byte representation")?;
            bytes.push(byte);
        }
        if bytes.is_empty() {
            lines.push(bytes);
        } else {
            lines.extend(output_lines(&bytes));
        }
    }
    Ok(lines)
}

fn display_bytes(bytes: &[u8]) -> String {
    format!("b\"{}\"", bytes.escape_ascii())
}
